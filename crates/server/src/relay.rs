//! Embedded self-hosted `iroh-relay` server for `remoters-server`.
//!
//! Provides an optional local/self-hosted HTTP/WebSocket `iroh-relay` server so
//! Remote.rs deployments can run completely self-hosted NAT traversal and encrypted
//! relay fallback without depending on external third-party relay infrastructure.
//! All user traffic forwarded through `iroh-relay` is strictly end-to-end encrypted
//! with `iroh` Ed25519 TLS 1.3 + Remote.rs pairing authentication.

use std::{net::SocketAddr, sync::Arc};

use anyhow::{Context, Result};
use iroh_relay::server::{RelayConfig as IrohRelayConfig, Server as IrohRelayServer, ServerConfig};
use remoters_core::network::nat_relay::RelayInfo;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as TokioMutex;

pub use remoters_core::network::nat_relay::DEFAULT_RELAY_PORT;

/// Runtime metrics snapshot for the embedded `iroh-relay` server.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayStats {
    pub bytes_sent: u64,
    pub bytes_recv: u64,
    pub packets_sent: u64,
    pub packets_recv: u64,
    pub accepts: u64,
    pub disconnects: u64,
}

struct RelayServerInner {
    local_addr: SocketAddr,
    public_host: Option<String>,
    relay_url: String,
    server: TokioMutex<Option<IrohRelayServer>>,
}

/// Embedded `iroh-relay` server managed by `remoters-server`.
#[derive(Clone)]
pub struct RelayServer {
    inner: Arc<RelayServerInner>,
}

impl RelayServer {
    /// Starts an embedded `iroh-relay` server listening on `bind_addr`.
    pub async fn bind(bind_addr: SocketAddr, public_host: Option<String>) -> Result<Self> {
        let mut config = ServerConfig::default();
        config.relay = Some(IrohRelayConfig::new(bind_addr));
        let server = IrohRelayServer::spawn(config)
            .await
            .context("Failed to spawn embedded iroh-relay server.")?;
        let local_addr = server
            .http_addr()
            .context("Embedded iroh-relay server did not bind an HTTP address.")?;
        let clean_public_host = public_host
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty());
        let relay_url = derive_relay_url(local_addr, clean_public_host.as_deref());

        Ok(Self {
            inner: Arc::new(RelayServerInner {
                local_addr,
                public_host: clean_public_host,
                relay_url,
                server: TokioMutex::new(Some(server)),
            }),
        })
    }

    /// Returns the actual bound HTTP socket address of the embedded `iroh-relay`.
    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local_addr
    }

    /// Returns the advertised `iroh-relay` URL (`http://...` or `https://...`).
    pub fn relay_url(&self) -> String {
        self.inner.relay_url.clone()
    }

    /// Returns relay advertisement metadata for `GET /api/v1/relay/info`.
    pub fn info(&self) -> RelayInfo {
        RelayInfo {
            enabled: true,
            mode: "iroh".to_owned(),
            iroh_relay_url: Some(self.inner.relay_url.clone()),
            bind_addr: Some(self.inner.local_addr.to_string()),
            public_host: self.inner.public_host.clone(),
            udp_port: self.inner.local_addr.port(),
        }
    }

    /// Returns live counters from the embedded `iroh-relay` metrics registry.
    pub async fn stats(&self) -> RelayStats {
        let guard = self.inner.server.lock().await;
        let Some(server) = guard.as_ref() else {
            return RelayStats::default();
        };
        let m = &server.metrics().server;
        RelayStats {
            bytes_sent: m.bytes_sent.get(),
            bytes_recv: m.bytes_recv.get(),
            packets_sent: m.send_packets_sent.get(),
            packets_recv: m.send_packets_recv.get(),
            accepts: m.accepts.get(),
            disconnects: m.disconnects.get(),
        }
    }

    /// Gracefully shuts down the embedded `iroh-relay` server (idempotent).
    pub async fn shutdown(&self) {
        let server = self.inner.server.lock().await.take();
        if let Some(server) = server {
            let _ = server.shutdown().await;
        }
    }
}

fn derive_relay_url(local_addr: SocketAddr, public_host: Option<&str>) -> String {
    if let Some(host) = public_host {
        if host.starts_with("http://") || host.starts_with("https://") {
            return host.trim_end_matches('/').to_owned();
        }
        let port = local_addr.port();
        if host.contains(':') && !host.starts_with('[') {
            return format!("http://[{host}]:{port}");
        }
        return format!("http://{host}:{port}");
    }
    format!("http://{local_addr}")
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr, SocketAddrV4},
        time::Duration,
    };

    use bytes::Bytes;
    use remoters_core::{
        Button, Input, Point,
        network::{
            Pairing,
            nat_relay::{IrohConnectConfig, IrohHostConfig, TransportPath},
        },
        session::{
            ClipboardData, HostInput, SessionAuxiliary, SessionHost, StreamPreference,
            ViewerSession,
        },
        video::{AccessUnit, Codec, Format},
    };
    use tokio::time::timeout;

    use super::RelayServer;

    #[tokio::test]
    async fn test_1_embedded_iroh_relay_starts_advertises_url_and_shuts_down() {
        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            Some("relay.example.test".to_owned()),
        )
        .await
        .unwrap();
        let addr = relay.local_addr();
        assert_ne!(addr.port(), 0);
        let info = relay.info();
        assert!(info.enabled);
        assert_eq!(info.mode, "iroh");
        assert_eq!(
            info.iroh_relay_url.as_deref(),
            Some(format!("http://relay.example.test:{}", addr.port()).as_str())
        );
        assert_eq!(info.udp_port, addr.port());

        relay.shutdown().await;
        // Idempotent second shutdown
        relay.shutdown().await;
    }

    #[tokio::test]
    async fn test_2_full_iroh_session_over_embedded_local_relay_with_blocked_direct_ip() {
        let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap(), None)
            .await
            .unwrap();
        let relay_url = relay.relay_url();

        let format = Format {
            width: 1280,
            height: 720,
            frames_per_second: 60,
            codec: Codec::H264,
            hdr: false,
        };

        // Disable direct IP transports on both Host and Viewer to simulate strict firewall /
        // symmetric NAT, forcing 100% of QUIC TLS 1.3 video + clipboard + input traffic
        // through our embedded local `iroh-relay`!
        let host_cfg = IrohHostConfig::with_relay_url(&relay_url).with_force_relay_only(true);
        let host = SessionHost::bind_iroh(format, false, host_cfg)
            .await
            .unwrap();
        host.iroh_online().await;
        let endpoint_id = host.iroh_endpoint_id().unwrap();
        let pairing = Pairing::parse(&host.pairing_code()).unwrap();

        let blocked_direct = {
            let tmp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            match tmp.local_addr().unwrap() {
                SocketAddr::V4(v4) => v4,
                SocketAddr::V6(_) => SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1),
            }
        };

        let viewer_cfg = IrohConnectConfig::new(&endpoint_id)
            .with_relay_url(&relay_url)
            .with_force_relay_only(true);

        let host_task = tokio::spawn(async move {
            let pending = host.accept_pending().await.unwrap();
            assert!(pending.peer_iroh_endpoint_id().is_some());
            pending.start(format).await.unwrap()
        });

        let mut viewer = ViewerSession::connect_with_iroh_fallback(
            &[blocked_direct],
            pairing,
            StreamPreference::default(),
            Some(viewer_cfg),
        )
        .await
        .unwrap();
        let mut host_session = host_task.await.unwrap();

        let path = viewer.transport_path();
        assert!(path.is_iroh(), "expected iroh path, got {path:?}");
        assert!(
            path.is_relayed(),
            "expected relayed iroh path, got {path:?}"
        );
        assert_eq!(viewer.format(), format);
        assert!(viewer.can_control());

        // 1. Exchange clipboard text over relayed iroh QUIC aux stream.
        let secret_clipboard = "REMOTERS-IROH-E2EE-CLIPBOARD-MARKER-9f3a7b";
        host_session
            .aux_sender()
            .send_clipboard(&ClipboardData::Text(secret_clipboard.to_owned()))
            .await
            .unwrap();
        let received_aux = timeout(Duration::from_secs(5), viewer.recv_aux())
            .await
            .unwrap()
            .unwrap();
        match received_aux {
            SessionAuxiliary::Clipboard(ClipboardData::Text(text)) => {
                assert_eq!(text, secret_clipboard);
            }
            other => panic!("Expected clipboard text, got {other:?}"),
        }

        // 2. Exchange H.264 keyframe over relayed iroh QUIC video transport.
        let secret_video_marker = b"REMOTERS-IROH-E2EE-VIDEO-MARKER-8e2c4d";
        let mut h264_au = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e];
        h264_au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80]);
        h264_au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65]);
        h264_au.extend_from_slice(secret_video_marker);
        let au = AccessUnit::from_annex_b(Codec::H264, 1, Bytes::from(h264_au)).unwrap();
        host_session.send(&au).await.unwrap();
        let received_frame = timeout(Duration::from_secs(5), viewer.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            received_frame
                .bytes
                .windows(secret_video_marker.len())
                .any(|w| w == secret_video_marker)
        );

        // 3. Exchange viewer -> host input event over relayed iroh QUIC control stream.
        let click = Input::Button {
            at: Point { x: 100, y: 200 },
            button: Button::Left,
            down: true,
        };
        viewer.input(click).await.unwrap();
        let host_input = timeout(Duration::from_secs(5), host_session.next_input())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(host_input, HostInput::Remote(received) if received == click));

        // 4. Verify embedded iroh-relay actively forwarded packets.
        let stats = relay.stats().await;
        assert!(
            stats.accepts >= 2,
            "expected both peers to connect to relay: {stats:?}"
        );
        assert!(stats.bytes_sent > 0 && stats.bytes_recv > 0);

        viewer.disconnect().await;
        drop(host_session);
        relay.shutdown().await;
    }

    #[tokio::test]
    async fn test_3_direct_p2p_iroh_session_connects_directly_without_relay() {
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

        let viewer_cfg = IrohConnectConfig::new(&endpoint_id)
            .with_direct_addrs(direct_addrs)
            .with_use_n0_defaults(false);

        let host_task = tokio::spawn(async move { host.accept().await.unwrap() });
        let mut viewer = ViewerSession::connect_with_iroh_fallback(
            &[],
            pairing,
            StreamPreference::default(),
            Some(viewer_cfg),
        )
        .await
        .unwrap();
        let mut host_session = host_task.await.unwrap();

        assert!(matches!(
            viewer.transport_path(),
            TransportPath::Iroh {
                is_direct: true,
                ..
            }
        ));

        let click = Input::Button {
            at: Point { x: 42, y: 84 },
            button: Button::Right,
            down: true,
        };
        viewer.input(click).await.unwrap();
        let host_input = timeout(Duration::from_secs(3), host_session.next_input())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(host_input, HostInput::Remote(received) if received == click));

        viewer.disconnect().await;
        drop(host_session);
    }

    #[tokio::test]
    async fn test_4_iroh_rejects_wrong_pairing_secret_even_with_valid_endpoint_id() {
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

        // Generate an unrelated pairing code (wrong 24-byte secret)
        let other_host =
            SessionHost::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), format, false).unwrap();
        let wrong_pairing = Pairing::parse(&other_host.pairing_code()).unwrap();

        let viewer_cfg = IrohConnectConfig::new(&endpoint_id)
            .with_direct_addrs(direct_addrs)
            .with_use_n0_defaults(false);

        let host_task = tokio::spawn(async move { host.accept().await });
        let viewer_res = ViewerSession::connect_with_iroh_fallback(
            &[],
            wrong_pairing,
            StreamPreference::default(),
            Some(viewer_cfg),
        )
        .await;
        assert!(viewer_res.is_err(), "wrong pairing secret must be rejected");
        assert!(host_task.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn test_5_bind_iroh_peer_reuses_lan_host_pairing_and_enforces_view_only() {
        let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap(), None)
            .await
            .unwrap();
        let relay_url = relay.relay_url();

        let format = Format {
            width: 1280,
            height: 720,
            frames_per_second: 60,
            codec: Codec::H264,
            hdr: false,
        };
        let lan_host =
            SessionHost::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), format, false).unwrap();
        let lan_pairing_code = lan_host.pairing_code();

        let iroh_host = lan_host
            .bind_iroh_peer(IrohHostConfig::with_relay_url(&relay_url))
            .await
            .unwrap();
        iroh_host.iroh_online().await;
        assert_eq!(iroh_host.pairing_code(), lan_pairing_code);
        let endpoint_id = iroh_host.iroh_endpoint_id().unwrap();

        let viewer_cfg = IrohConnectConfig::new(&endpoint_id)
            .with_relay_url(&relay_url)
            .with_direct_addrs(iroh_host.iroh_direct_addrs());

        let host_task = tokio::spawn(async move {
            let pending = iroh_host.accept_pending().await.unwrap();
            // Enforce per-session view_only override (e.g. for a shared/guest viewer)
            pending
                .start_with_options(format, Some(true), None)
                .await
                .unwrap()
        });

        let viewer = ViewerSession::connect_with_iroh_fallback(
            &[],
            Pairing::parse(&lan_pairing_code).unwrap(),
            StreamPreference::default(),
            Some(viewer_cfg),
        )
        .await
        .unwrap();
        let _host_session = host_task.await.unwrap();
        assert!(
            !viewer.can_control(),
            "per-session view_only override must be enforced"
        );
        assert!(viewer.transport_path().is_iroh());

        viewer.disconnect().await;
        relay.shutdown().await;
    }
}
