use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, StatusCode, Uri,
    client::conn::http1,
    header::{AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST},
};
use hyper_util::rt::TokioIo;
use remoters_core::account::IceServerConfig;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::Deserialize;
use tokio::{net::TcpStream, sync::Mutex, time::timeout};
use tokio_rustls::TlsConnector;

use crate::config::ServerConfig;

pub const CF_TURN_API_BASE: &str = "https://rtc.live.cloudflare.com";
pub const CF_TURN_DEFAULT_TTL_SECS: u64 = 3600;
const CF_TURN_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const CF_TURN_MAX_RESPONSE_BYTES: usize = 64 * 1024;
const CF_TURN_MAX_CACHE_TTL: Duration = Duration::from_secs(1800);
const CF_TURN_FAILURE_BACKOFF: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
struct CloudflareTurnConfig {
    token_id: String,
    api_token: String,
    api_base_url: String,
    ttl_secs: u64,
}

#[derive(Clone, Debug)]
enum CachedTurnEntry {
    Ready {
        servers: Vec<IceServerConfig>,
        expires_at: Instant,
    },
    FailedUntil(Instant),
}

/// Manages WebRTC ICE servers: configured STUN servers, Cloudflare Realtime TURN
/// short-lived credential issuance + caching, and optional static TURN fallback.
pub struct TurnManager {
    stun_urls: Vec<String>,
    static_turn: Option<IceServerConfig>,
    cf_turn: Option<CloudflareTurnConfig>,
    tls_config: Arc<ClientConfig>,
    cache: Mutex<Option<CachedTurnEntry>>,
}

impl TurnManager {
    pub fn from_config(config: &ServerConfig) -> Self {
        let cf_turn = match (&config.cf_turn_token_id, &config.cf_turn_api_token) {
            (Some(token_id), Some(api_token))
                if !token_id.trim().is_empty() && !api_token.trim().is_empty() =>
            {
                Some(CloudflareTurnConfig {
                    token_id: token_id.trim().to_owned(),
                    api_token: api_token.trim().to_owned(),
                    api_base_url: CF_TURN_API_BASE.to_owned(),
                    ttl_secs: CF_TURN_DEFAULT_TTL_SECS,
                })
            }
            _ => None,
        };
        let static_turn = config
            .ice_turn_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|url| IceServerConfig {
                urls: url
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
                username: config.ice_turn_username.clone(),
                credential: config.ice_turn_credential.clone(),
            })
            .filter(|cfg| !cfg.urls.is_empty());

        Self {
            stun_urls: config.ice_stun_urls.clone(),
            static_turn,
            cf_turn,
            tls_config: build_tls_client_config(),
            cache: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn with_cf_base_url(mut self, api_base_url: impl Into<String>) -> Self {
        if let Some(cf) = self.cf_turn.as_mut() {
            cf.api_base_url = api_base_url.into().trim_end_matches('/').to_owned();
        }
        self
    }

    pub fn has_turn_configured(&self) -> bool {
        self.cf_turn.is_some() || self.static_turn.is_some()
    }

    /// Returns the active list of WebRTC ICE servers (STUN + cached/fresh CF TURN or static TURN).
    /// Always degrades gracefully to STUN (or static TURN) if the Cloudflare API is unreachable.
    pub async fn get_ice_servers(&self) -> Vec<IceServerConfig> {
        let cf_servers = self.fetch_or_cached_cf_turn().await;
        self.assemble_ice_servers(cf_servers)
    }

    fn assemble_ice_servers(
        &self,
        cf_servers: Option<Vec<IceServerConfig>>,
    ) -> Vec<IceServerConfig> {
        let mut out = Vec::new();
        let mut seen_stun: Vec<String> = Vec::new();

        if let Some(servers) = cf_servers {
            for s in &servers {
                for url in &s.urls {
                    if url.to_ascii_lowercase().starts_with("stun:") {
                        seen_stun.push(url.clone());
                    }
                }
            }
            let extra_stun: Vec<String> = self
                .stun_urls
                .iter()
                .filter(|u| !seen_stun.iter().any(|s| s.eq_ignore_ascii_case(u)))
                .cloned()
                .collect();
            if !extra_stun.is_empty() {
                out.push(IceServerConfig {
                    urls: extra_stun,
                    username: None,
                    credential: None,
                });
            }
            out.extend(servers);
            return out;
        }

        if !self.stun_urls.is_empty() {
            out.push(IceServerConfig {
                urls: self.stun_urls.clone(),
                username: None,
                credential: None,
            });
        }
        if let Some(static_turn) = self.static_turn.as_ref() {
            out.push(static_turn.clone());
        }
        out
    }

    async fn fetch_or_cached_cf_turn(&self) -> Option<Vec<IceServerConfig>> {
        let cf = self.cf_turn.as_ref()?;
        let now = Instant::now();
        {
            let guard = self.cache.lock().await;
            match guard.as_ref() {
                Some(CachedTurnEntry::Ready {
                    servers,
                    expires_at,
                }) if *expires_at > now => {
                    return Some(servers.clone());
                }
                Some(CachedTurnEntry::FailedUntil(until)) if *until > now => {
                    return None;
                }
                _ => {}
            }
        }

        match fetch_cloudflare_turn_credentials(cf, &self.tls_config).await {
            Ok(servers) if !servers.is_empty() => {
                let cache_ttl = Duration::from_secs(cf.ttl_secs / 2).min(CF_TURN_MAX_CACHE_TTL);
                let mut guard = self.cache.lock().await;
                *guard = Some(CachedTurnEntry::Ready {
                    servers: servers.clone(),
                    expires_at: Instant::now() + cache_ttl,
                });
                Some(servers)
            }
            Ok(_) => {
                let mut guard = self.cache.lock().await;
                *guard = Some(CachedTurnEntry::FailedUntil(
                    Instant::now() + CF_TURN_FAILURE_BACKOFF,
                ));
                None
            }
            Err(err) => {
                eprintln!(
                    "Cloudflare Realtime TURN credential fetch failed (degrading to STUN/fallback): {err:#}"
                );
                let mut guard = self.cache.lock().await;
                *guard = Some(CachedTurnEntry::FailedUntil(
                    Instant::now() + CF_TURN_FAILURE_BACKOFF,
                ));
                None
            }
        }
    }
}

fn build_tls_client_config() -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("ring TLS protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
    Arc::new(config)
}

async fn fetch_cloudflare_turn_credentials(
    cf: &CloudflareTurnConfig,
    tls_config: &Arc<ClientConfig>,
) -> Result<Vec<IceServerConfig>> {
    let url = format!(
        "{}/v1/turn/keys/{}/credentials/generate-ice-servers",
        cf.api_base_url.trim_end_matches('/'),
        cf.token_id
    );
    let uri: Uri = url
        .parse()
        .with_context(|| format!("Invalid Cloudflare TURN API URL `{url}`."))?;
    let scheme = uri
        .scheme_str()
        .ok_or_else(|| anyhow!("Cloudflare TURN URL missing scheme."))?;
    let is_https = match scheme {
        "https" => true,
        "http" => false,
        other => bail!("Unsupported Cloudflare TURN URL scheme `{other}`."),
    };
    let host = uri
        .host()
        .ok_or_else(|| anyhow!("Cloudflare TURN URL missing host."))?
        .to_owned();
    let port = uri.port_u16().unwrap_or(if is_https { 443 } else { 80 });
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| "/".to_owned());
    let host_header = if (is_https && port == 443) || (!is_https && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };

    let body_bytes = serde_json::to_vec(&serde_json::json!({ "ttl": cf.ttl_secs }))?;
    let request = Request::builder()
        .method(Method::POST)
        .uri(path_and_query)
        .header(HOST, host_header)
        .header(AUTHORIZATION, format!("Bearer {}", cf.api_token))
        .header(CONTENT_TYPE, "application/json")
        .header(CONNECTION, "close")
        .body(Full::new(Bytes::from(body_bytes)))
        .context("Could not build Cloudflare TURN request.")?;

    let tls_config = tls_config.clone();
    let resp_bytes = timeout(CF_TURN_REQUEST_TIMEOUT, async move {
        let tcp = TcpStream::connect((host.as_str(), port))
            .await
            .with_context(|| format!("Could not connect to {host}:{port}."))?;
        if is_https {
            let server_name = ServerName::try_from(host.clone())
                .map_err(|_| anyhow!("Invalid TLS server name `{host}`."))?;
            let connector = TlsConnector::from(tls_config);
            let tls_stream = connector
                .connect(server_name, tcp)
                .await
                .with_context(|| format!("TLS handshake failed with {host}:{port}."))?;
            execute_http1_request(tls_stream, request).await
        } else {
            execute_http1_request(tcp, request).await
        }
    })
    .await
    .context("Timed out fetching Cloudflare Realtime TURN credentials.")??;

    parse_cf_turn_response(&resp_bytes)
}

async fn execute_http1_request<S>(stream: S, request: Request<Full<Bytes>>) -> Result<Bytes>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = http1::handshake(TokioIo::new(stream))
        .await
        .context("HTTP/1.1 handshake failed.")?;
    let send = async move {
        let resp = sender
            .send_request(request)
            .await
            .context("HTTP request failed.")?;
        let status = resp.status();
        let body = Limited::new(resp.into_body(), CF_TURN_MAX_RESPONSE_BYTES)
            .collect()
            .await
            .map_err(|err| anyhow!("Could not read Cloudflare TURN response body: {err}"))?
            .to_bytes();
        ensure!(
            status == StatusCode::OK || status == StatusCode::CREATED,
            "Cloudflare TURN API returned HTTP {status}: {}",
            String::from_utf8_lossy(&body)
        );
        Ok(body)
    };
    let (res, _conn_res) = tokio::join!(send, conn);
    res
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    Vec::new()
                } else {
                    vec![trimmed.to_owned()]
                }
            }
            Self::Many(list) => list
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }
}

#[derive(Deserialize)]
struct RawCfIceServer {
    urls: StringOrVec,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    credential: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawIceServersField {
    One(RawCfIceServer),
    Many(Vec<RawCfIceServer>),
}

#[derive(Deserialize)]
struct RawCfTurnResponse {
    #[serde(rename = "iceServers", alias = "ice_servers")]
    ice_servers: RawIceServersField,
}

/// Parses Cloudflare Realtime TURN `generate-ice-servers` JSON responses.
/// Supports both object and array forms of `iceServers`, and both string and array forms of `urls`.
pub fn parse_cf_turn_response(body: &[u8]) -> Result<Vec<IceServerConfig>> {
    let parsed: RawCfTurnResponse =
        serde_json::from_slice(body).context("Invalid Cloudflare TURN JSON response.")?;
    let raw_list = match parsed.ice_servers {
        RawIceServersField::One(one) => vec![one],
        RawIceServersField::Many(many) => many,
    };
    let mut out = Vec::with_capacity(raw_list.len());
    for entry in raw_list {
        let urls = entry.urls.into_vec();
        if urls.is_empty() {
            continue;
        }
        out.push(IceServerConfig {
            urls,
            username: entry.username.filter(|s| !s.is_empty()),
            credential: entry.credential.filter(|s| !s.is_empty()),
        });
    }
    ensure!(
        !out.is_empty(),
        "Cloudflare TURN response contained no valid ICE server URLs."
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::{TurnManager, parse_cf_turn_response};
    use crate::config::{DEFAULT_ICE_STUN_URL, ServerConfig};

    #[test]
    fn parses_cloudflare_turn_single_object_and_array_responses() {
        let single_obj = br#"{
            "iceServers": {
                "urls": [
                    "stun:stun.cloudflare.com:3478",
                    "turn:turn.cloudflare.com:3478?transport=udp",
                    "turn:turn.cloudflare.com:3478?transport=tcp",
                    "turns:turn.cloudflare.com:5349?transport=tcp"
                ],
                "username": "cf-user-1",
                "credential": "cf-pass-1"
            }
        }"#;
        let parsed = parse_cf_turn_response(single_obj).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].urls.len(), 4);
        assert_eq!(parsed[0].username.as_deref(), Some("cf-user-1"));
        assert_eq!(parsed[0].credential.as_deref(), Some("cf-pass-1"));

        let array_form = br#"{
            "iceServers": [
                { "urls": "stun:stun.cloudflare.com:3478" },
                {
                    "urls": ["turn:turn.cloudflare.com:3478?transport=udp"],
                    "username": "u2",
                    "credential": "p2"
                }
            ]
        }"#;
        let parsed2 = parse_cf_turn_response(array_form).unwrap();
        assert_eq!(parsed2.len(), 2);
        assert_eq!(parsed2[0].urls, vec!["stun:stun.cloudflare.com:3478"]);
        assert_eq!(parsed2[0].username, None);
        assert_eq!(parsed2[1].username.as_deref(), Some("u2"));

        assert!(parse_cf_turn_response(br#"{"iceServers":[]}"#).is_err());
        assert!(parse_cf_turn_response(br#"not json"#).is_err());
    }

    #[tokio::test]
    async fn turn_manager_fetches_caches_and_degrades_gracefully() {
        // 1. Default config returns STUN only.
        let cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
        let stun_only = TurnManager::from_config(&cfg);
        let servers = stun_only.get_ice_servers().await;
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].urls, vec![DEFAULT_ICE_STUN_URL]);
        assert!(servers[0].username.is_none());

        // 2. Static TURN fallback is included alongside STUN.
        let mut static_cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
        static_cfg.ice_turn_url = Some("turn:turn.example.com:3478".into());
        static_cfg.ice_turn_username = Some("static-user".into());
        static_cfg.ice_turn_credential = Some("static-pass".into());
        let static_mgr = TurnManager::from_config(&static_cfg);
        let servers = static_mgr.get_ice_servers().await;
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1].urls, vec!["turn:turn.example.com:3478"]);
        assert_eq!(servers[1].username.as_deref(), Some("static-user"));

        // 3. Cloudflare Realtime TURN fetches over HTTP/1.1, sends Bearer + ttl, and caches!
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let mock_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req.starts_with(
                    "POST /v1/turn/keys/tok-123/credentials/generate-ice-servers HTTP/1.1"
                ),
                "unexpected request line: {req}"
            );
            assert!(
                req.to_ascii_lowercase()
                    .contains("authorization: bearer cf-secret-api"),
                "missing bearer token in request: {req}"
            );
            assert!(req.contains("\"ttl\":3600"), "missing ttl in body: {req}");

            let body = r#"{"iceServers":{"urls":["stun:stun.cloudflare.com:3478","turn:turn.cloudflare.com:3478?transport=udp"],"username":"cf-u","credential":"cf-c"}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let mut cf_cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
        cf_cfg.cf_turn_token_id = Some("tok-123".into());
        cf_cfg.cf_turn_api_token = Some("cf-secret-api".into());
        let cf_mgr =
            TurnManager::from_config(&cf_cfg).with_cf_base_url(format!("http://{mock_addr}"));

        let first = cf_mgr.get_ice_servers().await;
        let second = cf_mgr.get_ice_servers().await;
        mock_task.await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1, "second call must hit cache");
        assert_eq!(first, second);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].username.as_deref(), Some("cf-u"));
        assert!(
            first[0]
                .urls
                .iter()
                .any(|u| u == "turn:turn.cloudflare.com:3478?transport=udp")
        );

        // 4. Unreachable CF API gracefully degrades to STUN + optional static TURN.
        let mut unreachable_cfg = ServerConfig::in_memory("127.0.0.1:0".parse().unwrap());
        unreachable_cfg.cf_turn_token_id = Some("tok-fail".into());
        unreachable_cfg.cf_turn_api_token = Some("secret".into());
        let degraded_mgr =
            TurnManager::from_config(&unreachable_cfg).with_cf_base_url("http://127.0.0.1:1");
        let degraded = degraded_mgr.get_ice_servers().await;
        assert_eq!(degraded.len(), 1);
        assert_eq!(degraded[0].urls, vec![DEFAULT_ICE_STUN_URL]);
    }
}
