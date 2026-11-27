use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::Incoming,
    client::conn::http1,
    header::{
        ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
        AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_TYPE, HOST, HeaderValue,
    },
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use remoters_core::{
    DEFAULT_PORT,
    account::{
        ApiErrorResponse, DeviceHeartbeat, DeviceResponse, DevicesResponse, HealthResponse,
        LoginRequest, MeResponse, RegisterRequest, decode_path_segment,
    },
    network::is_allowed_ip,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinHandle,
    time::timeout,
};

use crate::{
    config::ServerConfig,
    store::{AccountStore, StoreError},
};

const MAX_BODY_BYTES: usize = 128 * 1024;
const MAX_PROXY_RESPONSE_BYTES: usize = 512 * 1024;
const PROXY_TIMEOUT: Duration = Duration::from_secs(10);
const JSON_CONTENT_TYPE: &str = "application/json";

const WEB_INDEX_HTML: &str = include_str!("../../../web/dist/index.html");
const WEB_APP_CSS: &str = include_str!("../../../web/dist/app.css");
const WEB_APP_JS: &str = include_str!("../../../web/dist/app.js");
const WEB_MANIFEST: &str = include_str!("../../../web/dist/manifest.webmanifest");
const WEB_ICON_SVG: &str = include_str!("../../../web/dist/icon.svg");

#[derive(Deserialize)]
struct WebRtcProxyOfferRequest {
    address: String,
    #[serde(default)]
    signaling_port: Option<u16>,
    code: String,
    sdp: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    max_fps: Option<u16>,
    #[serde(default)]
    codec: Option<String>,
    #[serde(default)]
    bitrate_mbps: Option<u16>,
}

#[derive(Serialize)]
struct HostWebRtcOfferRequest {
    code: String,
    sdp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_fps: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bitrate_mbps: Option<u16>,
}

/// Running HTTP/1.1 account, device directory, Web/PWA, and WebRTC signaling proxy server.
pub struct AccountServer {
    local_addr: SocketAddr,
    store: Arc<AccountStore>,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl AccountServer {
    pub async fn bind(config: ServerConfig) -> Result<Self> {
        let store = Arc::new(AccountStore::open(&config.database).await?);
        let listener = TcpListener::bind(config.bind)
            .await
            .with_context(|| format!("Could not bind account server on {}.", config.bind))?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let task_store = store.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            break;
                        };
                        let conn_store = task_store.clone();
                        let mut conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            let service = service_fn(move |req| {
                                let store = conn_store.clone();
                                async move {
                                    Ok::<_, Infallible>(handle_request(req, &store).await)
                                }
                            });
                            let conn = hyper::server::conn::http1::Builder::new()
                                .keep_alive(false)
                                .serve_connection(TokioIo::new(stream), service);
                            tokio::pin!(conn);
                            tokio::select! {
                                _ = &mut conn => {}
                                _ = conn_shutdown.changed() => {
                                    conn.as_mut().graceful_shutdown();
                                    let _ = conn.await;
                                }
                            }
                        });
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            store,
            shutdown_tx,
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn store(&self) -> &Arc<AccountStore> {
        &self.store
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.task.await;
    }
}

async fn handle_request(request: Request<Incoming>, store: &AccountStore) -> Response<Full<Bytes>> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let method = parts.method;

    match (method.clone(), path) {
        // Static PWA assets (built from web/ into web/dist/)
        (Method::GET, "/") | (Method::GET, "/index.html") => {
            static_response(WEB_INDEX_HTML, "text/html; charset=utf-8")
        }
        (Method::GET, "/app.css") => static_response(WEB_APP_CSS, "text/css; charset=utf-8"),
        (Method::GET, "/app.js") => {
            static_response(WEB_APP_JS, "application/javascript; charset=utf-8")
        }
        (Method::GET, "/manifest.webmanifest") => {
            static_response(WEB_MANIFEST, "application/manifest+json; charset=utf-8")
        }
        (Method::GET, "/icon.svg") => static_response(WEB_ICON_SVG, "image/svg+xml"),
        (Method::HEAD, "/")
        | (Method::HEAD, "/index.html")
        | (Method::HEAD, "/app.css")
        | (Method::HEAD, "/app.js")
        | (Method::HEAD, "/manifest.webmanifest")
        | (Method::HEAD, "/icon.svg") => {
            let content_type = match path {
                "/" | "/index.html" => "text/html; charset=utf-8",
                "/app.css" => "text/css; charset=utf-8",
                "/app.js" => "application/javascript; charset=utf-8",
                "/manifest.webmanifest" => "application/manifest+json; charset=utf-8",
                "/icon.svg" => "image/svg+xml",
                _ => "application/octet-stream",
            };
            let mut resp = empty_response(StatusCode::OK);
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }

        // Health & Account API
        (Method::GET, "/health") => json_response(
            StatusCode::OK,
            &HealthResponse {
                status: "ok".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        ),
        (Method::POST, "/api/v1/auth/register") => {
            let payload: RegisterRequest = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store
                .register(
                    &payload.username,
                    &payload.password,
                    payload.display_name.as_deref(),
                )
                .await
            {
                Ok(session) => json_response(StatusCode::CREATED, &session),
                Err(err) => store_error_response(err),
            }
        }
        (Method::POST, "/api/v1/auth/login") => {
            let payload: LoginRequest = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store.login(&payload.username, &payload.password).await {
                Ok(session) => json_response(StatusCode::OK, &session),
                Err(err) => store_error_response(err),
            }
        }
        (Method::POST, "/api/v1/auth/logout") => {
            let token = match bearer_token(&parts.headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.logout(token).await {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }
        (Method::GET, "/api/v1/auth/me") => {
            let token = match bearer_token(&parts.headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.authenticate(token).await {
                Ok(user) => json_response(StatusCode::OK, &MeResponse { user }),
                Err(err) => store_error_response(err),
            }
        }
        (Method::POST, "/api/v1/devices/heartbeat") => {
            let token = match bearer_token(&parts.headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let payload: DeviceHeartbeat = match read_json(body).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match store.heartbeat(token, payload).await {
                Ok(device) => json_response(StatusCode::OK, &DeviceResponse { device }),
                Err(err) => store_error_response(err),
            }
        }
        (Method::GET, "/api/v1/devices") => {
            let token = match bearer_token(&parts.headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.list_devices(token).await {
                Ok(devices) => json_response(StatusCode::OK, &DevicesResponse { devices }),
                Err(err) => store_error_response(err),
            }
        }
        (Method::DELETE, path) if path.starts_with("/api/v1/devices/") => {
            let encoded_id = &path["/api/v1/devices/".len()..];
            if encoded_id.is_empty() || encoded_id.contains('/') {
                return error_response(StatusCode::NOT_FOUND, "Device endpoint not found.");
            }
            let Some(device_id) = decode_path_segment(encoded_id) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid device ID encoding.");
            };
            let token = match bearer_token(&parts.headers) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match store.delete_device(token, &device_id).await {
                Ok(()) => empty_response(StatusCode::NO_CONTENT),
                Err(err) => store_error_response(err),
            }
        }

        // SSRF-protected WebRTC signaling proxy to LAN/VPN host
        (Method::OPTIONS, "/api/v1/webrtc/offer") => {
            let mut resp = empty_response(StatusCode::NO_CONTENT);
            let headers = resp.headers_mut();
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
            headers.insert(
                ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("POST, OPTIONS"),
            );
            headers.insert(
                ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("Content-Type, Authorization"),
            );
            resp
        }
        (Method::POST, "/api/v1/webrtc/offer") => handle_webrtc_offer_proxy(body).await,

        (_, "/")
        | (_, "/index.html")
        | (_, "/app.css")
        | (_, "/app.js")
        | (_, "/manifest.webmanifest")
        | (_, "/icon.svg")
        | (_, "/health")
        | (_, "/api/v1/auth/register")
        | (_, "/api/v1/auth/login")
        | (_, "/api/v1/auth/logout")
        | (_, "/api/v1/auth/me")
        | (_, "/api/v1/devices/heartbeat")
        | (_, "/api/v1/devices")
        | (_, "/api/v1/webrtc/offer") => {
            error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.")
        }
        (_, p) if p.starts_with("/api/v1/devices/") => {
            error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.")
        }
        _ => error_response(StatusCode::NOT_FOUND, "Not found."),
    }
}

async fn handle_webrtc_offer_proxy(body: Incoming) -> Response<Full<Bytes>> {
    let payload: WebRtcProxyOfferRequest = match read_json(body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let target_addr = match resolve_allowed_host_addr(&payload.address, payload.signaling_port) {
        Ok(addr) => addr,
        Err(resp) => return resp,
    };

    let forward_payload = HostWebRtcOfferRequest {
        code: payload.code,
        sdp: payload.sdp,
        width: payload.width,
        height: payload.height,
        max_fps: payload.max_fps,
        codec: payload.codec,
        bitrate_mbps: payload.bitrate_mbps,
    };
    let forward_bytes = match serde_json::to_vec(&forward_payload) {
        Ok(bytes) => bytes,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not serialize WebRTC offer payload.",
            );
        }
    };

    let host_header = target_addr.to_string();
    let request = match Request::builder()
        .method(Method::POST)
        .uri("/api/webrtc/offer")
        .header(HOST, &host_header)
        .header(CONNECTION, "close")
        .header(CONTENT_TYPE, JSON_CONTENT_TYPE)
        .body(Full::new(Bytes::from(forward_bytes)))
    {
        Ok(req) => req,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not construct upstream signaling request.",
            );
        }
    };

    let proxy_result = timeout(PROXY_TIMEOUT, async move {
        let stream = TcpStream::connect(target_addr).await.map_err(|err| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Could not reach host signaling at {target_addr}: {err}"),
            )
        })?;
        let (mut sender, connection) =
            http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|err| {
                    (
                        StatusCode::BAD_GATEWAY,
                        format!("Host signaling HTTP handshake failed at {target_addr}: {err}"),
                    )
                })?;

        let send = async move {
            let response = sender.send_request(request).await.map_err(|err| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("Host signaling request failed at {target_addr}: {err}"),
                )
            })?;
            let status = response.status();
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .cloned()
                .unwrap_or_else(|| HeaderValue::from_static(JSON_CONTENT_TYPE));
            let collected = Limited::new(response.into_body(), MAX_PROXY_RESPONSE_BYTES)
                .collect()
                .await
                .map_err(|err| {
                    (
                        StatusCode::BAD_GATEWAY,
                        format!("Could not read host signaling response: {err}"),
                    )
                })?;
            Ok::<_, (StatusCode, String)>((status, content_type, collected.to_bytes()))
        };

        let (resp_res, _conn_res) = tokio::join!(send, connection);
        resp_res
    })
    .await;

    match proxy_result {
        Ok(Ok((status, content_type, bytes))) => {
            let mut response = Response::new(Full::new(bytes));
            *response.status_mut() = status;
            response.headers_mut().insert(CONTENT_TYPE, content_type);
            response
        }
        Ok(Err((status, message))) => error_response(status, message),
        Err(_) => error_response(
            StatusCode::GATEWAY_TIMEOUT,
            format!("Host signaling request to {target_addr} timed out."),
        ),
    }
}

fn resolve_allowed_host_addr(
    raw_address: &str,
    explicit_signaling_port: Option<u16>,
) -> std::result::Result<SocketAddrV4, Response<Full<Bytes>>> {
    let trimmed = raw_address.trim();
    let base_addr = match trimmed.parse::<SocketAddrV4>() {
        Ok(addr) => addr,
        Err(_) => match trimmed.parse::<Ipv4Addr>() {
            Ok(ip) => SocketAddrV4::new(ip, DEFAULT_PORT),
            Err(_) => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "Host address must be a valid IPv4 address or IPv4:port.",
                ));
            }
        },
    };

    if !is_allowed_ip(*base_addr.ip()) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "Target IP address is not a private, shared VPN (100.64.0.0/10), link-local, or loopback IPv4 address.",
        ));
    }

    if base_addr.port() == 0 {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "Host port must be between 1 and 65535.",
        ));
    }

    let signaling_port = match explicit_signaling_port {
        Some(0) => {
            return Err(error_response(
                StatusCode::BAD_REQUEST,
                "Signaling port must be between 1 and 65535.",
            ));
        }
        Some(port) => port,
        None => base_addr.port().checked_add(1).ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                "Host port 65535 cannot derive a port + 1 signaling port.",
            )
        })?,
    };

    Ok(SocketAddrV4::new(*base_addr.ip(), signaling_port))
}

fn static_response(body: &'static str, content_type: &'static str) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn bearer_token(headers: &hyper::HeaderMap) -> std::result::Result<&str, Response<Full<Bytes>>> {
    let Some(header) = headers.get(AUTHORIZATION) else {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Missing Authorization Bearer token.",
        ));
    };
    let Ok(value) = header.to_str() else {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Invalid Authorization header.",
        ));
    };
    let Some(token) = value.strip_prefix("Bearer ") else {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Authorization header must use the Bearer scheme.",
        ));
    };
    if token.trim().is_empty() {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "Bearer token cannot be empty.",
        ));
    }
    Ok(token.trim())
}

async fn read_json<T: DeserializeOwned>(
    body: Incoming,
) -> std::result::Result<T, Response<Full<Bytes>>> {
    let bytes = Limited::new(body, MAX_BODY_BYTES)
        .collect()
        .await
        .map_err(|_| {
            error_response(
                StatusCode::BAD_REQUEST,
                "Request body is too large or unreadable.",
            )
        })?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| {
        error_response(
            StatusCode::BAD_REQUEST,
            format!("Invalid JSON body: {error}"),
        )
    })
}

fn store_error_response(error: StoreError) -> Response<Full<Bytes>> {
    match error {
        StoreError::BadRequest(msg) => error_response(StatusCode::BAD_REQUEST, msg),
        StoreError::Unauthorized(msg) => error_response(StatusCode::UNAUTHORIZED, msg),
        StoreError::Conflict(msg) => error_response(StatusCode::CONFLICT, msg),
        StoreError::NotFound(msg) => error_response(StatusCode::NOT_FOUND, msg),
        StoreError::Internal(_) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error.")
        }
    }
}

fn json_response<T: Serialize>(status: StatusCode, body: &T) -> Response<Full<Bytes>> {
    match serde_json::to_vec(body) {
        Ok(bytes) => {
            let mut response = Response::new(Full::new(Bytes::from(bytes)));
            *response.status_mut() = status;
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(JSON_CONTENT_TYPE));
            response
        }
        Err(_) => empty_response(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(
        status,
        &ApiErrorResponse {
            error: message.into(),
        },
    )
}

fn empty_response(status: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = status;
    response
}
