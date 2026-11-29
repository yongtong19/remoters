//! NAT traversal and relay transport powered by `iroh` (MagicSock STUN + UPnP/NAT-PMP +
//! simultaneous hole-punching + HTTPS 443 `iroh-relay` fallback + seamless mid-session
//! direct P2P upgrade).
//!
//! Security model:
//! - Every `iroh` connection uses Ed25519 TLS 1.3 mutual authentication (`EndpointId`)
//!   end-to-end between Host and Viewer; the relay server only sees opaque encrypted
//!   packets and cannot inspect or forge application traffic.
//! - On top of `iroh`'s Ed25519 transport authentication, Remote.rs still enforces the
//!   existing 24-byte `Pairing::secret()` handshake and per-session `view_only` policy so
//!   knowing an `EndpointId` alone is never sufficient to connect.
//! - Direct LAN/VPN `quinn` + raw UDP GSO/FEC sessions remain a completely separate
//!   zero-overhead fast path.

use std::{
    future::Future,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    str::FromStr,
    sync::OnceLock,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayConfig, RelayMap, RelayMode, RelayUrl, SecretKey,
    dns::{BoxIter, DNS_TIMEOUT, DnsError, DnsResolver, Resolver, TxtRecordData},
    endpoint::{QuicTransportConfig, presets},
};
use serde::{Deserialize, Serialize};

/// ALPN negotiated by Remote.rs over `iroh` QUIC connections.
pub const IROH_ALPN: &[u8] = b"remoters/1";
/// Default port when embedding a local/self-hosted `iroh-relay` in `remoters-server`.
pub const DEFAULT_RELAY_PORT: u16 = 47822;
/// Default connection timeout when dialing an `iroh` peer.
pub const DEFAULT_IROH_CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

/// Relay advertisement returned by `RelayServer::info()` and `GET /api/v1/relay/info`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayInfo {
    pub enabled: bool,
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_host: Option<String>,
    #[serde(default)]
    pub udp_port: u16,
}

impl Default for RelayInfo {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "disabled".to_owned(),
            iroh_relay_url: None,
            bind_addr: None,
            public_host: None,
            udp_port: 0,
        }
    }
}

/// Configuration for hosting an `iroh` listener alongside or instead of a LAN QUIC listener.
#[derive(Clone, Debug)]
pub struct IrohHostConfig {
    /// Custom/self-hosted `iroh-relay` URL (e.g. `https://relay.example.com` or
    /// `http://127.0.0.1:47822`). When `Some`, the endpoint connects exclusively to this
    /// relay (no external n0 phone-home). When `None`, uses n0 global default relays if
    /// `use_n0_defaults` is true, or disables relays if `use_n0_defaults` is false.
    pub relay_url: Option<String>,
    /// Whether to use `iroh`'s default n0 global relays + DNS lookup when `relay_url` is `None`.
    pub use_n0_defaults: bool,
    /// Optional persistent 32-byte Ed25519 secret key for stable `EndpointId` across restarts.
    pub secret_key_bytes: Option<[u8; 32]>,
    /// Disables direct IP transports on this endpoint (forcing traffic through the relay).
    /// Useful for testing strict firewall / symmetric NAT fallback behavior.
    pub force_relay_only: bool,
}

impl Default for IrohHostConfig {
    fn default() -> Self {
        Self {
            relay_url: None,
            use_n0_defaults: true,
            secret_key_bytes: None,
            force_relay_only: false,
        }
    }
}

impl IrohHostConfig {
    /// Configures a host endpoint pinned to a self-hosted or custom `iroh-relay` URL.
    pub fn with_relay_url(relay_url: impl Into<String>) -> Self {
        let trimmed = relay_url.into().trim().to_owned();
        if trimmed.is_empty() {
            Self::default()
        } else {
            Self {
                relay_url: Some(trimmed),
                use_n0_defaults: false,
                secret_key_bytes: None,
                force_relay_only: false,
            }
        }
    }

    /// Configures a direct-P2P-only `iroh` host with relays disabled (no external network).
    pub fn direct_only() -> Self {
        Self {
            relay_url: None,
            use_n0_defaults: false,
            secret_key_bytes: None,
            force_relay_only: false,
        }
    }

    pub fn with_secret_key(mut self, secret_key_bytes: [u8; 32]) -> Self {
        self.secret_key_bytes = Some(secret_key_bytes);
        self
    }

    pub fn with_use_n0_defaults(mut self, enabled: bool) -> Self {
        self.use_n0_defaults = enabled;
        self
    }

    pub fn with_force_relay_only(mut self, relay_only: bool) -> Self {
        self.force_relay_only = relay_only;
        self
    }
}

/// Configuration for dialing a remote Host over `iroh` (NAT hole-punch + relay fallback).
#[derive(Clone, Debug)]
pub struct IrohConnectConfig {
    /// Target Host's `iroh::EndpointId` string.
    pub endpoint_id: String,
    /// Optional custom/self-hosted `iroh-relay` URL advertised by the server or host.
    pub relay_url: Option<String>,
    /// Optional direct IP socket address hints to accelerate P2P hole-punching.
    pub direct_addrs: Vec<SocketAddr>,
    /// Whether to use `iroh`'s default n0 global relays + DNS lookup when `relay_url` is `None`.
    pub use_n0_defaults: bool,
    /// Timeout for establishing the `iroh` QUIC + Remote.rs pairing handshake.
    pub connect_timeout: Duration,
    /// Disables direct IP transports on the viewer endpoint (forces relay-only path for tests).
    pub force_relay_only: bool,
}

impl IrohConnectConfig {
    pub fn new(endpoint_id: impl Into<String>) -> Self {
        Self {
            endpoint_id: endpoint_id.into().trim().to_owned(),
            relay_url: None,
            direct_addrs: Vec::new(),
            use_n0_defaults: true,
            connect_timeout: DEFAULT_IROH_CONNECT_TIMEOUT,
            force_relay_only: false,
        }
    }

    pub fn with_relay_url(mut self, relay_url: impl Into<String>) -> Self {
        let trimmed = relay_url.into().trim().to_owned();
        if !trimmed.is_empty() {
            self.relay_url = Some(trimmed);
            self.use_n0_defaults = false;
        }
        self
    }

    pub fn with_optional_relay_url(mut self, relay_url: Option<String>) -> Self {
        if let Some(url) = relay_url {
            self = self.with_relay_url(url);
        }
        self
    }

    pub fn with_direct_addrs(mut self, addrs: Vec<SocketAddr>) -> Self {
        self.direct_addrs = addrs;
        self
    }

    pub fn with_use_n0_defaults(mut self, enabled: bool) -> Self {
        self.use_n0_defaults = enabled;
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn with_force_relay_only(mut self, relay_only: bool) -> Self {
        self.force_relay_only = relay_only;
        self
    }

    /// Parses this configuration into an `iroh::EndpointAddr`.
    pub fn to_endpoint_addr(&self) -> Result<EndpointAddr> {
        let id = parse_endpoint_id(&self.endpoint_id)?;
        let mut addr = EndpointAddr::new(id);
        if let Some(ref raw_url) = self.relay_url {
            let trimmed = raw_url.trim();
            if !trimmed.is_empty() {
                addr = addr.with_relay_url(parse_relay_url(trimmed)?);
            }
        }
        if !self.force_relay_only {
            for &ip in &self.direct_addrs {
                if !ip.ip().is_unspecified() && ip.port() != 0 {
                    addr = addr.with_ip_addr(ip);
                }
            }
        }
        Ok(addr)
    }
}

/// Active transport path of a Remote.rs session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransportPath {
    /// Direct LAN/VPN `quinn` + optional raw UDP GSO/FEC fast path.
    Direct(SocketAddr),
    /// `iroh` MagicSock transport (may start relayed and transparently upgrade to direct P2P).
    Iroh {
        endpoint_id: String,
        relay_url: Option<String>,
        is_direct: bool,
    },
}

impl TransportPath {
    pub fn is_direct(&self) -> bool {
        matches!(
            self,
            Self::Direct(_)
                | Self::Iroh {
                    is_direct: true,
                    ..
                }
        )
    }

    pub fn is_iroh(&self) -> bool {
        matches!(self, Self::Iroh { .. })
    }

    pub fn is_relayed(&self) -> bool {
        matches!(
            self,
            Self::Iroh {
                is_direct: false,
                ..
            }
        )
    }
}

/// Parses a canonical `iroh::EndpointId` string.
pub fn parse_endpoint_id(raw: &str) -> Result<EndpointId> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "iroh EndpointId cannot be empty.");
    EndpointId::from_str(trimmed).with_context(|| format!("Invalid iroh EndpointId `{trimmed}`."))
}

/// Parses an `iroh::RelayUrl` string (`http://...` or `https://...`).
pub fn parse_relay_url(raw: &str) -> Result<RelayUrl> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "iroh relay URL cannot be empty.");
    RelayUrl::from_str(trimmed).with_context(|| format!("Invalid iroh relay URL `{trimmed}`."))
}

/// OS-backed `iroh` DNS resolver using `tokio::net::lookup_host` (`getaddrinfo`) for
/// `A`/`AAAA` lookups and lazily delegating `TXT` lookups to `iroh`'s default resolver
/// only when `use_n0_txt_fallback` is enabled.
///
/// Using the OS resolver avoids two production failure modes of `iroh`'s default
/// `n0_dns_resolver`:
/// 1. On Android without JNI context (or in regions where public `1.1.1.1`/`8.8.8.8`
///    fallbacks are blocked/throttled on cellular), OS `getaddrinfo` uses the device's
///    active carrier/VPN DNS natively.
/// 2. On hosts with VPN/corporate search domains where a relay hostname has an `A` record
///    but no `AAAA` record, `n0_dns_resolver` appends search domains for `AAAA` and can
///    stall past `net_report`'s 3s HTTPS probe timeout, leaving `ep.online()` stuck with
///    no home relay.
#[derive(Debug)]
struct SystemDnsResolver {
    use_n0_txt_fallback: bool,
    txt_fallback: OnceLock<DnsResolver>,
}

impl SystemDnsResolver {
    fn new(use_n0_txt_fallback: bool) -> Self {
        Self {
            use_n0_txt_fallback,
            txt_fallback: OnceLock::new(),
        }
    }
}

impl Resolver for SystemDnsResolver {
    fn lookup_ipv4(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<BoxIter<Ipv4Addr>, DnsError>> + Send>>
    {
        Box::pin(async move {
            let trimmed = host.trim().trim_end_matches('.');
            if trimmed.is_empty() {
                return Err(n0_error::e!(DnsError::MissingHost));
            }
            if let Ok(v4) = trimmed.parse::<Ipv4Addr>() {
                return Ok(Box::new(std::iter::once(v4)) as BoxIter<Ipv4Addr>);
            }
            if trimmed.parse::<Ipv6Addr>().is_ok() {
                return Ok(Box::new(std::iter::empty()) as BoxIter<Ipv4Addr>);
            }
            let resolved = tokio::net::lookup_host((trimmed, 0u16))
                .await
                .map_err(|err| {
                    n0_error::e!(DnsError::Resolve, n0_error::AnyError::from_std(err))
                })?;
            let mut addrs: Vec<Ipv4Addr> = Vec::new();
            for sock in resolved {
                if let SocketAddr::V4(v4) = sock
                    && !addrs.contains(v4.ip())
                {
                    addrs.push(*v4.ip());
                }
            }
            Ok(Box::new(addrs.into_iter()) as BoxIter<Ipv4Addr>)
        })
    }

    fn lookup_ipv6(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<BoxIter<Ipv6Addr>, DnsError>> + Send>>
    {
        Box::pin(async move {
            let trimmed = host.trim().trim_end_matches('.');
            if trimmed.is_empty() {
                return Err(n0_error::e!(DnsError::MissingHost));
            }
            if let Ok(v6) = trimmed.parse::<Ipv6Addr>() {
                return Ok(Box::new(std::iter::once(v6)) as BoxIter<Ipv6Addr>);
            }
            if trimmed.parse::<Ipv4Addr>().is_ok() {
                return Ok(Box::new(std::iter::empty()) as BoxIter<Ipv6Addr>);
            }
            let resolved = tokio::net::lookup_host((trimmed, 0u16))
                .await
                .map_err(|err| {
                    n0_error::e!(DnsError::Resolve, n0_error::AnyError::from_std(err))
                })?;
            let mut addrs: Vec<Ipv6Addr> = Vec::new();
            for sock in resolved {
                if let SocketAddr::V6(v6) = sock
                    && !addrs.contains(v6.ip())
                {
                    addrs.push(*v6.ip());
                }
            }
            Ok(Box::new(addrs.into_iter()) as BoxIter<Ipv6Addr>)
        })
    }

    fn lookup_txt(
        &self,
        host: String,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<BoxIter<TxtRecordData>, DnsError>> + Send>>
    {
        if !self.use_n0_txt_fallback {
            return Box::pin(async { Ok(Box::new(std::iter::empty()) as BoxIter<TxtRecordData>) });
        }
        let fallback = self.txt_fallback.get_or_init(DnsResolver::new).clone();
        Box::pin(async move {
            let records: Vec<TxtRecordData> =
                fallback.lookup_txt(host, DNS_TIMEOUT).await?.collect();
            Ok(Box::new(records.into_iter()) as BoxIter<TxtRecordData>)
        })
    }

    fn clear_cache(&self) {
        if let Some(fallback) = self.txt_fallback.get() {
            fallback.clear_cache();
        }
    }

    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(Self::new(self.use_n0_txt_fallback))
    }
}

/// Builds an OS-backed `iroh::dns::DnsResolver` suitable for desktop and mobile networks.
pub fn build_system_iroh_dns_resolver(use_n0_txt_fallback: bool) -> DnsResolver {
    DnsResolver::custom(SystemDnsResolver::new(use_n0_txt_fallback))
}

/// Exposes the Android `JavaVM` and `Application` context to `iroh`'s DNS resolver so
/// optional n0 `TXT` fallback lookups can read Android's configured nameservers.
///
/// # Safety
/// Both `java_vm` and `application_context` pointers must remain valid until the process
/// exits (pass a JNI global reference for `application_context`).
#[cfg(any(target_os = "android", doc))]
pub unsafe fn install_android_jni_context(
    java_vm: *mut std::ffi::c_void,
    application_context: *mut std::ffi::c_void,
) {
    #[cfg(target_os = "android")]
    unsafe {
        iroh::dns::install_android_jni_context(java_vm, application_context);
    }
    #[cfg(not(target_os = "android"))]
    let _ = (java_vm, application_context);
}

/// Builds and binds an `iroh::Endpoint` with the requested relay mode, ALPNs, and QUIC config.
pub async fn build_iroh_endpoint(
    relay_url: Option<&str>,
    use_n0_defaults: bool,
    alpns: Vec<Vec<u8>>,
    secret_key_bytes: Option<[u8; 32]>,
    transport_config: QuicTransportConfig,
    force_relay_only: bool,
) -> Result<Endpoint> {
    let custom_relay = relay_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_relay_url)
        .transpose()?;

    let using_n0_defaults = custom_relay.is_none() && use_n0_defaults;
    let mut builder = if using_n0_defaults {
        Endpoint::builder(presets::N0)
    } else {
        let relay_mode = match custom_relay {
            Some(url) => RelayMode::Custom(RelayMap::from(RelayConfig::new(url, None))),
            None => RelayMode::Disabled,
        };
        Endpoint::builder(presets::Minimal).relay_mode(relay_mode)
    };

    builder = builder.dns_resolver(build_system_iroh_dns_resolver(using_n0_defaults));
    if force_relay_only {
        builder = builder.clear_ip_transports();
    }
    if !alpns.is_empty() {
        builder = builder.alpns(alpns);
    }
    if let Some(bytes) = secret_key_bytes {
        builder = builder.secret_key(SecretKey::from_bytes(&bytes));
    }
    builder = builder.transport_config(transport_config);

    builder
        .bind()
        .await
        .context("Failed to bind iroh Endpoint.")
}

/// Formats an `anyhow::Error` cause chain into a single concise line without repeating
/// identical or already-included error messages (such as nested `iroh`/`noq` wrappers).
pub fn format_error_chain_dedup(error: &anyhow::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cause in error.chain() {
        let segment = cause.to_string();
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        if let Some(last) = parts.last_mut() {
            if *last == segment || last.contains(segment) {
                continue;
            }
            if segment.contains(last.as_str()) {
                *last = segment.to_owned();
                continue;
            }
        }
        parts.push(segment.to_owned());
    }
    parts.join(": ")
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr, SocketAddrV4},
        time::Duration,
    };

    use iroh::SecretKey;

    use super::{
        IROH_ALPN, IrohConnectConfig, IrohHostConfig, RelayInfo, TransportPath,
        build_iroh_endpoint, parse_endpoint_id, parse_relay_url,
    };
    use crate::{
        network::Pairing,
        session::{SessionHost, StreamPreference, ViewerSession},
        video::{Codec, Format},
    };

    #[test]
    fn iroh_config_and_endpoint_addr_parse_cleanly() {
        let key = SecretKey::from_bytes(&[7u8; 32]);
        let id_str = key.public().to_string();
        assert_eq!(parse_endpoint_id(&id_str).unwrap(), key.public());
        assert!(parse_endpoint_id("").is_err());
        assert!(parse_endpoint_id("not-a-valid-endpoint-id").is_err());

        let url = parse_relay_url("https://relay.example.test:443").unwrap();
        assert!(url.to_string().starts_with("https://relay.example.test"));
        assert!(parse_relay_url("   ").is_err());

        let direct: SocketAddr = "192.0.2.10:47821".parse().unwrap();
        let cfg = IrohConnectConfig::new(&id_str)
            .with_relay_url("http://127.0.0.1:47822")
            .with_direct_addrs(vec![direct]);
        let addr = cfg.to_endpoint_addr().unwrap();
        assert_eq!(addr.id, key.public());
        assert!(addr.relay_urls().next().is_some());
        assert!(addr.ip_addrs().any(|&a| a == direct));

        let info = RelayInfo::default();
        assert!(!info.enabled);
        assert_eq!(info.mode, "disabled");
    }

    #[test]
    fn transport_path_helpers_classify_direct_and_relayed() {
        let lan = TransportPath::Direct("127.0.0.1:47821".parse().unwrap());
        assert!(lan.is_direct());
        assert!(!lan.is_iroh());
        assert!(!lan.is_relayed());

        let iroh_relayed = TransportPath::Iroh {
            endpoint_id: "abc".to_owned(),
            relay_url: Some("https://relay.example.test".to_owned()),
            is_direct: false,
        };
        assert!(iroh_relayed.is_iroh());
        assert!(iroh_relayed.is_relayed());
        assert!(!iroh_relayed.is_direct());

        let iroh_p2p = TransportPath::Iroh {
            endpoint_id: "abc".to_owned(),
            relay_url: None,
            is_direct: true,
        };
        assert!(iroh_p2p.is_iroh());
        assert!(iroh_p2p.is_direct());
        assert!(!iroh_p2p.is_relayed());
    }

    #[tokio::test]
    async fn build_iroh_endpoint_direct_only_preserves_secret_key() {
        let key_bytes = [0x42u8; 32];
        let expected_id = SecretKey::from_bytes(&key_bytes).public();
        let ep = build_iroh_endpoint(
            None,
            false,
            vec![IROH_ALPN.to_vec()],
            Some(key_bytes),
            iroh::endpoint::QuicTransportConfig::default(),
            false,
        )
        .await
        .unwrap();
        assert_eq!(ep.id(), expected_id);
        ep.close().await;
    }

    #[tokio::test]
    async fn viewer_connect_with_iroh_fallback_prefers_direct_lan_path_when_reachable() {
        let format = Format {
            width: 1280,
            height: 720,
            frames_per_second: 60,
            codec: Codec::H264,
            hdr: false,
        };
        let host =
            SessionHost::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), format, false).unwrap();
        let addr = host.address().unwrap();
        let pairing = Pairing::parse(&host.pairing_code()).unwrap();
        let host_task = tokio::spawn(async move { host.accept().await.unwrap() });

        let viewer = ViewerSession::connect_with_iroh_fallback(
            &[addr],
            pairing,
            StreamPreference::default(),
            None,
        )
        .await
        .unwrap();
        let _host_session = host_task.await.unwrap();
        assert_eq!(viewer.transport_path(), TransportPath::Direct(addr.into()));
        viewer.disconnect().await;
    }

    #[tokio::test]
    async fn direct_iroh_host_and_viewer_session_round_trip() {
        let format = Format {
            width: 1280,
            height: 720,
            frames_per_second: 60,
            codec: Codec::H264,
            hdr: false,
        };
        let host = SessionHost::bind_iroh(format, false, IrohHostConfig::direct_only())
            .await
            .unwrap();
        let endpoint_id = host.iroh_endpoint_id().unwrap();
        let direct_addrs = host.iroh_direct_addrs();
        assert!(!direct_addrs.is_empty());
        let pairing = Pairing::parse(&host.pairing_code()).unwrap();

        let iroh_cfg = IrohConnectConfig::new(endpoint_id)
            .with_direct_addrs(direct_addrs)
            .with_use_n0_defaults(false)
            .with_connect_timeout(Duration::from_secs(5));

        let host_task = tokio::spawn(async move { host.accept().await.unwrap() });
        let viewer = ViewerSession::connect_with_iroh_fallback(
            &[],
            pairing,
            StreamPreference::default(),
            Some(iroh_cfg),
        )
        .await
        .unwrap();
        let _host_session = host_task.await.unwrap();
        assert!(viewer.transport_path().is_iroh());
        assert!(viewer.transport_path().is_direct());
        viewer.disconnect().await;
    }

    #[test]
    fn format_error_chain_dedup_collapses_repeated_causes_and_keeps_distinct_context() {
        use std::fmt;

        #[derive(Debug)]
        struct RepeatError {
            msg: &'static str,
            source: Option<Box<dyn std::error::Error + Send + Sync>>,
        }
        impl fmt::Display for RepeatError {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.msg)
            }
        }
        impl std::error::Error for RepeatError {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.source
                    .as_deref()
                    .map(|e| e as &(dyn std::error::Error + 'static))
            }
        }

        let repeated = anyhow::Error::new(RepeatError {
            msg: "aborted by peer: the cryptographic handshake failed: error 120: peer doesn't support any known protocol",
            source: Some(Box::new(RepeatError {
                msg: "aborted by peer: the cryptographic handshake failed: error 120: peer doesn't support any known protocol",
                source: Some(Box::new(RepeatError {
                    msg: "the cryptographic handshake failed: error 120: peer doesn't support any known protocol",
                    source: None,
                })),
            })),
        })
        .context("Failed to dial iroh endpoint");

        assert_eq!(
            super::format_error_chain_dedup(&repeated),
            "Failed to dial iroh endpoint: aborted by peer: the cryptographic handshake failed: error 120: peer doesn't support any known protocol"
        );
    }

    #[tokio::test]
    async fn system_dns_resolver_resolves_ip_literals_localhost_and_skips_txt_when_disabled() {
        let resolver = super::build_system_iroh_dns_resolver(false);
        let timeout = Duration::from_secs(2);

        let v4_lit: Vec<_> = resolver
            .lookup_ipv4("127.0.0.1", timeout)
            .await
            .unwrap()
            .collect();
        assert_eq!(v4_lit, vec![std::net::IpAddr::V4(Ipv4Addr::LOCALHOST)]);

        // IPv4 literal queried for IPv6 returns empty immediately (no stall/error).
        let v6_for_v4: Vec<_> = resolver
            .lookup_ipv6("127.0.0.1", timeout)
            .await
            .unwrap()
            .collect();
        assert!(v6_for_v4.is_empty());

        let v6_lit: Vec<_> = resolver
            .lookup_ipv6("::1", timeout)
            .await
            .unwrap()
            .collect();
        assert_eq!(
            v6_lit,
            vec![std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)]
        );

        let both_localhost: Vec<_> = resolver
            .lookup_ipv4_ipv6("localhost", timeout)
            .await
            .unwrap()
            .collect();
        assert!(
            both_localhost.iter().any(|ip| ip.is_loopback()),
            "expected loopback addr for localhost, got {both_localhost:?}"
        );

        let txt: Vec<_> = resolver
            .lookup_txt("_iroh.example.invalid", timeout)
            .await
            .unwrap()
            .collect();
        assert!(txt.is_empty());
    }
}
