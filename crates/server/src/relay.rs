//! Embedded UDP reflexive probe (STUN-like), simultaneous hole-punch rendezvous,
//! and end-to-end encrypted opaque UDP datagram relay for `remoters-server`.
//!
//! Security & DoS properties:
//! - `ProbeResp` (25B IPv4 / 37B IPv6) is strictly smaller than `ProbeReq` (>= 42B) -> zero
//!   amplification vector.
//! - Every `Register` packet is verified against HMAC-SHA256 `SignedRelayTicket`, expiry,
//!   and session capacity. Invalid/expired packets are silently dropped with no reply.
//! - Every `RelayData` / `Keepalive` packet validates session existence, role pairing
//!   (`Host` <-> `Viewer`), source `SocketAddr`, expiry, and constant-time 16-byte ticket
//!   auth tag. The relay rewrites `auth_tag` to the recipient's tag before forwarding so
//!   neither endpoint learns the other's ticket HMAC, and NEVER inspects or decrypts the
//!   opaque QUIC TLS 1.3 payload.
//! - Active session table is strictly bounded and idle/expired sessions are evicted
//!   automatically.

#[cfg(test)]
use std::sync::Mutex as StdMutex;
use std::{
    collections::HashMap,
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use remoters_core::network::nat_relay::{
    RELAY_AUTH_TAG_LEN, RELAY_MAX_PACKET_LEN, RELAY_SESSION_ID_LEN, RelayInfo, RelayPacket,
    RelayRole, RelayTicket, RelayTicketPair, SignedRelayTicket, bind_tuned_udp_socket,
    decode_relay_packet, encode_peer_punch_info, encode_probe_resp, encode_register_ack,
    encode_relay_data_into, generate_relay_nonce, generate_relay_session_id, now_unix_ms,
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::{
    net::UdpSocket,
    sync::{Mutex as TokioMutex, watch},
    task::JoinHandle,
};

pub use remoters_core::network::nat_relay::DEFAULT_RELAY_PORT;

/// Default maximum concurrent active relay sessions held in memory.
pub const DEFAULT_MAX_RELAY_SESSIONS: usize = 2048;
/// Default inactivity eviction timeout for idle relay sessions.
pub const DEFAULT_RELAY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Default validity window for newly issued Host/Viewer relay ticket pairs.
pub const DEFAULT_RELAY_TICKET_TTL: Duration = Duration::from_secs(300);

const EVICTION_SWEEP_INTERVAL: Duration = Duration::from_secs(5);

/// Runtime counters for `RelayServer`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayStats {
    pub active_sessions: usize,
    pub total_sessions_created: u64,
    pub total_sessions_evicted: u64,
    pub total_packets_relayed: u64,
    pub total_bytes_relayed: u64,
    pub rejected_packets: u64,
    pub probes_handled: u64,
}

#[derive(Clone, Debug)]
struct RegisteredPeer {
    addr: SocketAddr,
    auth_tag: [u8; RELAY_AUTH_TAG_LEN],
    expires_at_unix_ms: u64,
}

#[derive(Debug)]
struct RelaySessionSlot {
    device_id: String,
    host: Option<RegisteredPeer>,
    viewer: Option<RegisteredPeer>,
    last_activity: Instant,
    packets_relayed: u64,
    bytes_relayed: u64,
}

impl RelaySessionSlot {
    fn new(device_id: String, now: Instant) -> Self {
        Self {
            device_id,
            host: None,
            viewer: None,
            last_activity: now,
            packets_relayed: 0,
            bytes_relayed: 0,
        }
    }

    fn is_expired(&self, now_ms: u64) -> bool {
        let host_expired = self
            .host
            .as_ref()
            .is_some_and(|peer| now_ms > peer.expires_at_unix_ms);
        let viewer_expired = self
            .viewer
            .as_ref()
            .is_some_and(|peer| now_ms > peer.expires_at_unix_ms);
        match (&self.host, &self.viewer) {
            (Some(_), Some(_)) => host_expired && viewer_expired,
            (Some(_), None) => host_expired,
            (None, Some(_)) => viewer_expired,
            (None, None) => true,
        }
    }
}

struct RelayMetrics {
    active_sessions: AtomicUsize,
    total_sessions_created: AtomicU64,
    total_sessions_evicted: AtomicU64,
    total_packets_relayed: AtomicU64,
    total_bytes_relayed: AtomicU64,
    rejected_packets: AtomicU64,
    probes_handled: AtomicU64,
}

impl Default for RelayMetrics {
    fn default() -> Self {
        Self {
            active_sessions: AtomicUsize::new(0),
            total_sessions_created: AtomicU64::new(0),
            total_sessions_evicted: AtomicU64::new(0),
            total_packets_relayed: AtomicU64::new(0),
            total_bytes_relayed: AtomicU64::new(0),
            rejected_packets: AtomicU64::new(0),
            probes_handled: AtomicU64::new(0),
        }
    }
}

#[cfg(test)]
type ForwardedPayloadTap = Arc<StdMutex<Vec<Vec<u8>>>>;

struct RelayServerInner {
    local_addr: SocketAddr,
    public_host: Option<String>,
    secret: Vec<u8>,
    metrics: Arc<RelayMetrics>,
    shutdown_tx: watch::Sender<bool>,
    task: TokioMutex<Option<JoinHandle<()>>>,
    #[cfg(test)]
    forwarded_payloads: ForwardedPayloadTap,
}

/// Embedded UDP reflexive probe, hole-punch rendezvous, and E2EE UDP relay server.
#[derive(Clone)]
pub struct RelayServer {
    inner: Arc<RelayServerInner>,
}

impl RelayServer {
    /// Starts a `RelayServer` with default capacity and idle eviction limits.
    pub async fn bind(
        bind_addr: SocketAddr,
        public_host: Option<String>,
        secret: impl AsRef<[u8]>,
    ) -> Result<Self> {
        Self::bind_with_limits(
            bind_addr,
            public_host,
            secret,
            DEFAULT_MAX_RELAY_SESSIONS,
            DEFAULT_RELAY_IDLE_TIMEOUT,
        )
        .await
    }

    /// Starts a `RelayServer` with explicit session table capacity and idle eviction timeout.
    pub async fn bind_with_limits(
        bind_addr: SocketAddr,
        public_host: Option<String>,
        secret: impl AsRef<[u8]>,
        max_sessions: usize,
        idle_timeout: Duration,
    ) -> Result<Self> {
        let secret = secret.as_ref().to_vec();
        ensure!(!secret.is_empty(), "Relay server secret cannot be empty.");
        ensure!(max_sessions > 0, "max_sessions must be greater than zero.");

        let std_socket = bind_tuned_udp_socket(bind_addr)?;
        let socket = UdpSocket::from_std(std_socket)?;
        let local_addr = socket.local_addr()?;
        let clean_public_host = public_host
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty());

        let metrics = Arc::new(RelayMetrics::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        #[cfg(test)]
        let forwarded_payloads: ForwardedPayloadTap = Arc::new(StdMutex::new(Vec::new()));

        let loop_secret = secret.clone();
        let loop_metrics = metrics.clone();
        #[cfg(test)]
        let loop_tap = forwarded_payloads.clone();

        let task = tokio::spawn(async move {
            run_relay_loop(
                socket,
                loop_secret,
                max_sessions,
                idle_timeout,
                loop_metrics,
                shutdown_rx,
                #[cfg(test)]
                loop_tap,
            )
            .await;
        });

        Ok(Self {
            inner: Arc::new(RelayServerInner {
                local_addr,
                public_host: clean_public_host,
                secret,
                metrics,
                shutdown_tx,
                task: TokioMutex::new(Some(task)),
                #[cfg(test)]
                forwarded_payloads,
            }),
        })
    }

    /// Returns the actual bound UDP socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local_addr
    }

    /// Returns relay advertisement metadata for `/api/v1/relay/info`.
    pub fn info(&self) -> RelayInfo {
        let udp_port = self.inner.local_addr.port();
        let public_addr = self
            .inner
            .public_host
            .as_ref()
            .map(|host| format_host_port(host, udp_port))
            .or_else(|| Some(self.inner.local_addr.to_string()));
        RelayInfo {
            enabled: true,
            bind_addr: self.inner.local_addr.to_string(),
            public_host: self.inner.public_host.clone(),
            udp_port,
            public_addr,
        }
    }

    /// Returns live relay packet, byte, rejection, and session counters.
    pub fn stats(&self) -> RelayStats {
        let m = &self.inner.metrics;
        RelayStats {
            active_sessions: m.active_sessions.load(Ordering::Relaxed),
            total_sessions_created: m.total_sessions_created.load(Ordering::Relaxed),
            total_sessions_evicted: m.total_sessions_evicted.load(Ordering::Relaxed),
            total_packets_relayed: m.total_packets_relayed.load(Ordering::Relaxed),
            total_bytes_relayed: m.total_bytes_relayed.load(Ordering::Relaxed),
            rejected_packets: m.rejected_packets.load(Ordering::Relaxed),
            probes_handled: m.probes_handled.load(Ordering::Relaxed),
        }
    }

    /// Issues a single HMAC-SHA256 signed relay ticket for a specific session and role.
    pub fn issue_ticket(
        &self,
        session_id: &str,
        device_id: &str,
        role: RelayRole,
        ttl: Duration,
    ) -> Result<SignedRelayTicket> {
        let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX).max(1);
        let expires_at_unix_ms = now_unix_ms().saturating_add(ttl_ms);
        let ticket = RelayTicket {
            session_id: session_id.to_owned(),
            device_id: device_id.to_owned(),
            role,
            expires_at_unix_ms,
            nonce: generate_relay_nonce()?,
        };
        ticket.sign(&self.inner.secret)
    }

    /// Issues a matched `(Host, Viewer)` pair of HMAC-SHA256 signed tickets for a fresh session.
    pub fn issue_ticket_pair(&self, device_id: &str, ttl: Duration) -> Result<RelayTicketPair> {
        let session_id = generate_relay_session_id()?;
        let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX).max(1);
        let expires_at_unix_ms = now_unix_ms().saturating_add(ttl_ms);

        let host_ticket = RelayTicket {
            session_id: session_id.clone(),
            device_id: device_id.to_owned(),
            role: RelayRole::Host,
            expires_at_unix_ms,
            nonce: generate_relay_nonce()?,
        }
        .sign(&self.inner.secret)?;

        let viewer_ticket = RelayTicket {
            session_id: session_id.clone(),
            device_id: device_id.to_owned(),
            role: RelayRole::Viewer,
            expires_at_unix_ms,
            nonce: generate_relay_nonce()?,
        }
        .sign(&self.inner.secret)?;

        let relay_addr = self
            .info()
            .public_addr
            .unwrap_or_else(|| self.inner.local_addr.to_string());
        Ok(RelayTicketPair {
            session_id,
            relay_addr,
            host_ticket,
            viewer_ticket,
            expires_at_unix_ms,
        })
    }

    /// Signals shutdown and awaits clean termination of the UDP relay loop (idempotent).
    pub async fn shutdown(&self) {
        let _ = self.inner.shutdown_tx.send(true);
        let handle = self.inner.task.lock().await.take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    #[cfg(test)]
    fn captured_forwarded_payloads(&self) -> Vec<Vec<u8>> {
        self.inner
            .forwarded_payloads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn run_relay_loop(
    socket: UdpSocket,
    secret: Vec<u8>,
    max_sessions: usize,
    idle_timeout: Duration,
    metrics: Arc<RelayMetrics>,
    mut shutdown_rx: watch::Receiver<bool>,
    #[cfg(test)] forwarded_payloads: ForwardedPayloadTap,
) {
    let mut sessions: HashMap<[u8; RELAY_SESSION_ID_LEN], RelaySessionSlot> = HashMap::new();
    let mut recv_buf = [0u8; RELAY_MAX_PACKET_LEN + 64];
    let mut ctrl_out = [0u8; 64];
    let mut data_out = [0u8; RELAY_MAX_PACKET_LEN];
    let sweep_period = EVICTION_SWEEP_INTERVAL.min(idle_timeout.max(Duration::from_millis(25)));
    let mut sweep = tokio::time::interval(sweep_period);
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = sweep.tick() => {
                evict_stale_sessions(&mut sessions, idle_timeout, &metrics);
            }
            recv = socket.recv_from(&mut recv_buf) => {
                let (n, src) = match recv {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == io::ErrorKind::ConnectionReset => continue,
                    Err(_) => continue,
                };
                let Some(packet) = decode_relay_packet(&recv_buf[..n]) else {
                    metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                match packet {
                    RelayPacket::ProbeReq { tx_id } => {
                        let resp_len = encode_probe_resp(tx_id, src, &mut ctrl_out);
                        debug_assert!(resp_len <= n);
                        let _ = socket.send_to(&ctrl_out[..resp_len], src).await;
                        metrics.probes_handled.fetch_add(1, Ordering::Relaxed);
                    }
                    RelayPacket::Register { ticket_json } => {
                        handle_register(
                            &socket,
                            src,
                            ticket_json,
                            &secret,
                            max_sessions,
                            idle_timeout,
                            &mut sessions,
                            &metrics,
                            &mut ctrl_out,
                        )
                        .await;
                    }
                    RelayPacket::RelayData {
                        session_id,
                        sender_role,
                        auth_tag,
                        payload,
                    } => {
                        handle_relay_data(
                            &socket,
                            src,
                            session_id,
                            sender_role,
                            auth_tag,
                            payload,
                            &mut sessions,
                            &metrics,
                            &mut data_out,
                            #[cfg(test)]
                            &forwarded_payloads,
                        )
                        .await;
                    }
                    RelayPacket::Keepalive {
                        session_id,
                        sender_role,
                        auth_tag,
                    } => {
                        handle_keepalive(src, session_id, sender_role, auth_tag, &mut sessions, &metrics);
                    }
                    _ => {
                        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    sessions.clear();
    metrics.active_sessions.store(0, Ordering::Relaxed);
}

#[allow(clippy::too_many_arguments)]
async fn handle_register(
    socket: &UdpSocket,
    src: SocketAddr,
    ticket_json: &[u8],
    secret: &[u8],
    max_sessions: usize,
    idle_timeout: Duration,
    sessions: &mut HashMap<[u8; RELAY_SESSION_ID_LEN], RelaySessionSlot>,
    metrics: &RelayMetrics,
    ctrl_out: &mut [u8; 64],
) {
    let Ok(ticket) = serde_json::from_slice::<SignedRelayTicket>(ticket_json) else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let now_ms = now_unix_ms();
    let Ok(sig) = ticket.verify(secret, now_ms) else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let Ok(session_id) = ticket.session_id_bytes() else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let mut auth_tag = [0u8; RELAY_AUTH_TAG_LEN];
    auth_tag.copy_from_slice(&sig[..RELAY_AUTH_TAG_LEN]);

    let now = Instant::now();
    if !sessions.contains_key(&session_id) {
        if sessions.len() >= max_sessions {
            evict_stale_sessions(sessions, idle_timeout, metrics);
        }
        if sessions.len() >= max_sessions {
            metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
            return;
        }
        sessions.insert(session_id, RelaySessionSlot::new(ticket.device_id.clone(), now));
        metrics
            .total_sessions_created
            .fetch_add(1, Ordering::Relaxed);
        metrics
            .active_sessions
            .store(sessions.len(), Ordering::Relaxed);
    }

    let Some(slot) = sessions.get_mut(&session_id) else {
        return;
    };
    // Enforce both sides of a session belong to the same device_id.
    if slot.device_id != ticket.device_id {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let peer_entry = RegisteredPeer {
        addr: src,
        auth_tag,
        expires_at_unix_ms: ticket.expires_at_unix_ms,
    };
    match ticket.role {
        RelayRole::Host => slot.host = Some(peer_entry),
        RelayRole::Viewer => slot.viewer = Some(peer_entry),
    }
    slot.last_activity = now;

    // Send RegisterAck to registering endpoint.
    let ack_len = encode_register_ack(session_id, ticket.role, src, ctrl_out);
    let _ = socket.send_to(&ctrl_out[..ack_len], src).await;

    // Once both Host and Viewer are registered for this session, send PeerPunchInfo to both.
    if let (Some(host), Some(viewer)) = (&slot.host, &slot.viewer)
        && now_ms <= host.expires_at_unix_ms
        && now_ms <= viewer.expires_at_unix_ms
    {
        let to_host_len = encode_peer_punch_info(session_id, RelayRole::Viewer, viewer.addr, ctrl_out);
        let _ = socket.send_to(&ctrl_out[..to_host_len], host.addr).await;

        let to_viewer_len = encode_peer_punch_info(session_id, RelayRole::Host, host.addr, ctrl_out);
        let _ = socket.send_to(&ctrl_out[..to_viewer_len], viewer.addr).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_relay_data(
    socket: &UdpSocket,
    src: SocketAddr,
    session_id: [u8; RELAY_SESSION_ID_LEN],
    sender_role: RelayRole,
    auth_tag: [u8; RELAY_AUTH_TAG_LEN],
    payload: &[u8],
    sessions: &mut HashMap<[u8; RELAY_SESSION_ID_LEN], RelaySessionSlot>,
    metrics: &RelayMetrics,
    data_out: &mut [u8; RELAY_MAX_PACKET_LEN],
    #[cfg(test)] forwarded_payloads: &ForwardedPayloadTap,
) {
    let now_ms = now_unix_ms();
    let Some(slot) = sessions.get_mut(&session_id) else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };

    let (sender_opt, recipient_opt) = match sender_role {
        RelayRole::Host => (&slot.host, &slot.viewer),
        RelayRole::Viewer => (&slot.viewer, &slot.host),
    };
    let Some(sender) = sender_opt else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };
    if sender.addr != src
        || now_ms > sender.expires_at_unix_ms
        || !bool::from(auth_tag.ct_eq(&sender.auth_tag))
    {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    }

    slot.last_activity = Instant::now();

    let Some(recipient) = recipient_opt else {
        // Peer has not registered yet; silently drop without amplification.
        return;
    };
    if now_ms > recipient.expires_at_unix_ms {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    }

    // Rewrite auth_tag to the recipient's expected tag so neither peer learns the other's
    // ticket HMAC, while leaving the end-to-end encrypted payload completely untouched.
    let Ok(out_len) = encode_relay_data_into(
        data_out,
        &session_id,
        sender_role,
        &recipient.auth_tag,
        payload,
    ) else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };

    #[cfg(test)]
    {
        forwarded_payloads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(payload.to_vec());
    }

    let _ = socket.send_to(&data_out[..out_len], recipient.addr).await;
    slot.packets_relayed = slot.packets_relayed.saturating_add(1);
    slot.bytes_relayed = slot.bytes_relayed.saturating_add(payload.len() as u64);
    metrics.total_packets_relayed.fetch_add(1, Ordering::Relaxed);
    metrics
        .total_bytes_relayed
        .fetch_add(payload.len() as u64, Ordering::Relaxed);
}

fn handle_keepalive(
    src: SocketAddr,
    session_id: [u8; RELAY_SESSION_ID_LEN],
    sender_role: RelayRole,
    auth_tag: [u8; RELAY_AUTH_TAG_LEN],
    sessions: &mut HashMap<[u8; RELAY_SESSION_ID_LEN], RelaySessionSlot>,
    metrics: &RelayMetrics,
) {
    let now_ms = now_unix_ms();
    let Some(slot) = sessions.get_mut(&session_id) else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let sender_opt = match sender_role {
        RelayRole::Host => &slot.host,
        RelayRole::Viewer => &slot.viewer,
    };
    let Some(sender) = sender_opt else {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    };
    if sender.addr != src
        || now_ms > sender.expires_at_unix_ms
        || !bool::from(auth_tag.ct_eq(&sender.auth_tag))
    {
        metrics.rejected_packets.fetch_add(1, Ordering::Relaxed);
        return;
    }
    slot.last_activity = Instant::now();
}

fn evict_stale_sessions(
    sessions: &mut HashMap<[u8; RELAY_SESSION_ID_LEN], RelaySessionSlot>,
    idle_timeout: Duration,
    metrics: &RelayMetrics,
) {
    let now = Instant::now();
    let now_ms = now_unix_ms();
    let before = sessions.len();
    sessions.retain(|_, slot| {
        now.duration_since(slot.last_activity) < idle_timeout && !slot.is_expired(now_ms)
    });
    let removed = before.saturating_sub(sessions.len());
    if removed > 0 {
        metrics
            .total_sessions_evicted
            .fetch_add(removed as u64, Ordering::Relaxed);
        metrics
            .active_sessions
            .store(sessions.len(), Ordering::Relaxed);
    }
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
            nat_relay::{
                PROBE_REQ_MIN_LEN, RelayConnectionConfig, RelayPacket, RelayRole, RelayTicket,
                TransportPath, decode_relay_packet, discover_reflexive_addr, encode_probe_req,
                encode_register, encode_relay_data_into, generate_relay_nonce,
                generate_relay_session_id, now_unix_ms, register_with_relay,
            },
        },
        session::{
            ClipboardData, HostInput, SessionAuxiliary, SessionHost, StreamPreference,
            ViewerSession,
        },
        video::{AccessUnit, Codec, Format},
    };
    use tokio::{net::UdpSocket, time::timeout};

    use super::RelayServer;

    #[tokio::test]
    async fn test_1_reflexive_probe_returns_real_bound_addr_without_amplification() {
        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            Some("relay.example.test".to_owned()),
            b"relay-test-secret-0123456789abcd",
        )
        .await
        .unwrap();

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let expected_addr = client.local_addr().unwrap();

        // Short/unpadded probe must be silently dropped (zero amplification).
        let req = encode_probe_req([0x11u8; 12]);
        client
            .send_to(&req[..PROBE_REQ_MIN_LEN - 4], relay.local_addr())
            .await
            .unwrap();
        let mut buf = [0u8; 128];
        assert!(
            timeout(Duration::from_millis(120), client.recv_from(&mut buf))
                .await
                .is_err(),
            "Truncated ProbeReq must not elicit any UDP reply"
        );

        // Properly padded ProbeReq returns exact bound SocketAddr in a smaller packet.
        client.send_to(&req, relay.local_addr()).await.unwrap();
        let (n, src) = timeout(Duration::from_secs(1), client.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(src, relay.local_addr());
        assert!(n <= req.len(), "ProbeResp must never be larger than ProbeReq");
        assert_eq!(
            decode_relay_packet(&buf[..n]),
            Some(RelayPacket::ProbeResp {
                tx_id: [0x11u8; 12],
                observed_addr: expected_addr,
            })
        );

        // Also test high-level helper
        let observed = discover_reflexive_addr(&client, relay.local_addr(), Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(observed, expected_addr);
        assert!(relay.stats().probes_handled >= 2);
        assert!(relay.stats().rejected_packets >= 1);

        relay.shutdown().await;
    }

    #[tokio::test]
    async fn test_2_invalid_expired_and_tampered_tickets_are_silently_rejected() {
        let secret = b"relay-secret-for-ticket-auth-32b";
        let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap(), None, secret)
            .await
            .unwrap();
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut buf = [0u8; 256];

        // 1. Expired ticket
        let expired = RelayTicket {
            session_id: generate_relay_session_id().unwrap(),
            device_id: "dev-1".to_owned(),
            role: RelayRole::Host,
            expires_at_unix_ms: now_unix_ms().saturating_sub(1000),
            nonce: generate_relay_nonce().unwrap(),
        }
        .sign(secret)
        .unwrap();
        sock.send_to(&encode_register(&expired).unwrap(), relay.local_addr())
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_millis(120), sock.recv_from(&mut buf))
                .await
                .is_err()
        );

        // 2. Wrong secret signature
        let wrong_secret = RelayTicket {
            session_id: generate_relay_session_id().unwrap(),
            device_id: "dev-1".to_owned(),
            role: RelayRole::Viewer,
            expires_at_unix_ms: now_unix_ms() + 60_000,
            nonce: generate_relay_nonce().unwrap(),
        }
        .sign(b"different-secret")
        .unwrap();
        sock.send_to(&encode_register(&wrong_secret).unwrap(), relay.local_addr())
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_millis(120), sock.recv_from(&mut buf))
                .await
                .is_err()
        );

        // 3. Tampered role on otherwise valid ticket
        let pair = relay
            .issue_ticket_pair("dev-1", Duration::from_secs(60))
            .unwrap();
        let mut tampered = pair.host_ticket.clone();
        tampered.role = RelayRole::Viewer;
        sock.send_to(&encode_register(&tampered).unwrap(), relay.local_addr())
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_millis(120), sock.recv_from(&mut buf))
                .await
                .is_err()
        );

        // 4. Unauthenticated RelayData with forged tag must not be forwarded
        let host_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let viewer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        register_with_relay(
            &host_sock,
            relay.local_addr(),
            &pair.host_ticket,
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        register_with_relay(
            &viewer_sock,
            relay.local_addr(),
            &pair.viewer_ticket,
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        // Drain PeerPunchInfo notifications
        let _ = timeout(Duration::from_millis(80), host_sock.recv_from(&mut buf)).await;
        let _ = timeout(Duration::from_millis(80), viewer_sock.recv_from(&mut buf)).await;

        let sid = pair.host_ticket.session_id_bytes().unwrap();
        let mut forged = [0u8; 128];
        let forged_len = encode_relay_data_into(
            &mut forged,
            &sid,
            RelayRole::Host,
            &[0xFFu8; 16],
            b"spoofed",
        )
        .unwrap();
        host_sock
            .send_to(&forged[..forged_len], relay.local_addr())
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_millis(120), viewer_sock.recv_from(&mut buf))
                .await
                .is_err(),
            "RelayData with invalid auth_tag must be silently dropped"
        );

        let stats = relay.stats();
        assert!(stats.rejected_packets >= 4);
        assert_eq!(stats.total_packets_relayed, 0);

        relay.shutdown().await;
    }

    #[tokio::test]
    async fn test_3_idle_session_eviction_and_session_limit_enforced() {
        let relay = RelayServer::bind_with_limits(
            "127.0.0.1:0".parse().unwrap(),
            None,
            b"eviction-test-secret-key-32bytes",
            1,
            Duration::from_millis(120),
        )
        .await
        .unwrap();

        let pair1 = relay
            .issue_ticket_pair("dev-limit-1", Duration::from_secs(60))
            .unwrap();
        let pair2 = relay
            .issue_ticket_pair("dev-limit-2", Duration::from_secs(60))
            .unwrap();

        let s1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let s2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        register_with_relay(&s1, relay.local_addr(), &pair1.host_ticket, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(relay.stats().active_sessions, 1);

        // Second session exceeds max_sessions=1 while first is active -> rejected silently.
        assert!(
            register_with_relay(
                &s2,
                relay.local_addr(),
                &pair2.host_ticket,
                Duration::from_millis(100),
            )
            .await
            .is_err()
        );

        // Wait for idle eviction (> 120ms).
        tokio::time::sleep(Duration::from_millis(260)).await;
        let stats = relay.stats();
        assert_eq!(stats.active_sessions, 0);
        assert!(stats.total_sessions_evicted >= 1);

        // Now second session can register cleanly.
        register_with_relay(&s2, relay.local_addr(), &pair2.host_ticket, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(relay.stats().active_sessions, 1);

        relay.shutdown().await;
        assert_eq!(relay.stats().active_sessions, 0);
    }

    #[tokio::test]
    async fn test_4_full_quic_tls13_session_over_udp_relay_is_end_to_end_encrypted() {
        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            None,
            b"full-quic-e2ee-relay-secret-key!",
        )
        .await
        .unwrap();
        let relay_addr = relay.local_addr();
        let pair = relay
            .issue_ticket_pair("dev-e2e-quic", Duration::from_secs(60))
            .unwrap();

        let format = Format {
            width: 1280,
            height: 720,
            frames_per_second: 60,
            codec: Codec::H264,
            hdr: false,
        };

        // Force relay fallback (simulate symmetric NAT / blocked direct path: punch_timeout = 0
        // and unreachable direct candidate).
        let host_cfg = RelayConnectionConfig::new(relay_addr, pair.host_ticket)
            .with_punch_timeout(Duration::ZERO);
        let viewer_cfg = RelayConnectionConfig::new(relay_addr, pair.viewer_ticket)
            .with_punch_timeout(Duration::ZERO);

        let host = SessionHost::bind_with_relay(format, false, host_cfg)
            .await
            .unwrap();
        assert!(matches!(host.transport_path(), TransportPath::Relayed { .. }));
        let pairing = Pairing::parse(&host.pairing_code()).unwrap();

        // Bind and immediately drop a socket to obtain a guaranteed unreachable local port
        // so direct connect fails and ViewerSession falls back to the UDP relay.
        let blocked_direct = {
            let tmp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            match tmp.local_addr().unwrap() {
                SocketAddr::V4(v4) => v4,
                SocketAddr::V6(_) => SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1),
            }
        };

        let host_task = tokio::spawn(async move { host.accept().await.unwrap() });
        let mut viewer = ViewerSession::connect_with_relay_fallback(
            &[blocked_direct],
            pairing,
            StreamPreference::default(),
            Some(viewer_cfg),
        )
        .await
        .unwrap();
        let mut host_session = host_task.await.unwrap();

        assert!(matches!(
            viewer.transport_path(),
            TransportPath::Relayed { .. }
        ));
        assert_eq!(viewer.format(), format);
        assert!(viewer.can_control());

        // 1. Exchange distinctive plaintext over QUIC auxiliary clipboard stream.
        let secret_clipboard = "REMOTERS-E2EE-SECRET-CLIPBOARD-MARKER-9f3a7b";
        host_session
            .aux_sender()
            .send_clipboard(&ClipboardData::Text(secret_clipboard.to_owned()))
            .await
            .unwrap();
        let received_aux = timeout(Duration::from_secs(3), viewer.recv_aux())
            .await
            .unwrap()
            .unwrap();
        match received_aux {
            SessionAuxiliary::Clipboard(ClipboardData::Text(text)) => {
                assert_eq!(text, secret_clipboard);
            }
            other => panic!("Expected clipboard text, got {other:?}"),
        }

        // 2. Exchange distinctive video access unit payload over relayed QUIC video transport.
        let secret_video_marker = b"REMOTERS-E2EE-SECRET-VIDEO-PAYLOAD-8e2c4d";
        let mut h264_au = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1e];
        h264_au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x3c, 0x80]);
        h264_au.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65]);
        h264_au.extend_from_slice(secret_video_marker);
        let au = AccessUnit::from_annex_b(Codec::H264, 1, Bytes::from(h264_au)).unwrap();
        host_session.send(&au).await.unwrap();
        let received_frame = timeout(Duration::from_secs(3), viewer.recv())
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

        // 3. Exchange viewer -> host input event over relayed QUIC control stream.
        let click = Input::Button {
            at: Point { x: 100, y: 200 },
            button: Button::Left,
            down: true,
        };
        viewer.input(click).await.unwrap();
        let host_input = timeout(Duration::from_secs(3), host_session.next_input())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(host_input, HostInput::Remote(received) if received == click));

        // 4. CRITICAL SECURITY CHECK: verify RelayServer ONLY saw opaque TLS 1.3 ciphertext
        // and NEVER saw any plaintext sentinel bytes!
        let stats = relay.stats();
        assert!(stats.total_packets_relayed > 0);
        assert!(stats.total_bytes_relayed > 0);
        let forwarded = relay.captured_forwarded_payloads();
        assert!(!forwarded.is_empty());
        for raw_datagram in &forwarded {
            assert!(
                !raw_datagram
                    .windows(secret_clipboard.len())
                    .any(|w| w == secret_clipboard.as_bytes()),
                "Relay server MUST NOT observe plaintext clipboard data!"
            );
            assert!(
                !raw_datagram
                    .windows(secret_video_marker.len())
                    .any(|w| w == secret_video_marker),
                "Relay server MUST NOT observe plaintext video payload!"
            );
        }

        // 5. Clean shutdown of sessions and relay server.
        viewer.disconnect().await;
        drop(host_session);
        relay.shutdown().await;
        assert_eq!(relay.stats().active_sessions, 0);
    }

    #[tokio::test]
    async fn test_5_rendezvous_p2p_hole_punch_upgrades_to_direct_quic_with_zero_relay_data() {
        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            None,
            b"p2p-rendezvous-hole-punch-secret",
        )
        .await
        .unwrap();
        let relay_addr = relay.local_addr();
        let pair = relay
            .issue_ticket_pair("dev-p2p-direct", Duration::from_secs(60))
            .unwrap();

        let format = Format {
            width: 1280,
            height: 720,
            frames_per_second: 60,
            codec: Codec::H264,
            hdr: false,
        };
        let lan_host =
            SessionHost::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), format, false).unwrap();
        let pairing = Pairing::parse(&lan_host.pairing_code()).unwrap();

        // Both sides register with relay, receive PeerPunchInfo, punch directly to each other,
        // and establish QUIC over the punched UDP socket with zero relayed data packets!
        let host_cfg = RelayConnectionConfig::new(relay_addr, pair.host_ticket)
            .with_punch_timeout(Duration::from_secs(2));
        let viewer_cfg = RelayConnectionConfig::new(relay_addr, pair.viewer_ticket)
            .with_punch_timeout(Duration::from_secs(2));

        let host_fut = async {
            let relayed_host = lan_host.bind_relay_peer(host_cfg).await.unwrap();
            assert!(matches!(
                relayed_host.transport_path(),
                TransportPath::Direct(_)
            ));
            relayed_host.accept().await.unwrap()
        };
        let viewer_fut = ViewerSession::connect_with_relay_fallback(
            &[],
            pairing,
            StreamPreference::default(),
            Some(viewer_cfg),
        );

        let (host_session, viewer) = tokio::join!(host_fut, viewer_fut);
        let viewer = viewer.unwrap();
        assert!(matches!(viewer.transport_path(), TransportPath::Direct(_)));
        assert_eq!(
            relay.stats().total_packets_relayed,
            0,
            "Direct P2P hole-punch must not send any QUIC data through the relay!"
        );

        viewer.disconnect().await;
        drop(host_session);
        relay.shutdown().await;
    }
}
