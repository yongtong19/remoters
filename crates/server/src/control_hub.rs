use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::{
    HeaderMap,
    header::{CONNECTION, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE},
    upgrade::Upgraded,
};
use hyper_util::rt::TokioIo;
use remoters_core::{
    account::{
        DeviceCommandResponse, HostApprovalResponse, HostControlSnapshot, HostToServerEvent,
        HostWebRtcAnswer, ServerControlEnvelope, ServerToHostCommand,
    },
    network::is_allowed_ip,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::UdpSocket,
    sync::{mpsc, oneshot, watch},
    time::{MissedTickBehavior, interval, timeout},
};

use crate::store::totp::sha1_digest;

const WS_ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_WS_MESSAGE_BYTES: usize = 256 * 1024;
const HOST_OUTBOUND_QUEUE_CAPACITY: usize = 64;
const WS_PING_INTERVAL: Duration = Duration::from_secs(25);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(75);
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_WOL_PORT: u16 = 9;

pub const OPCODE_CONTINUATION: u8 = 0x0;
pub const OPCODE_TEXT: u8 = 0x1;
pub const OPCODE_BINARY: u8 = 0x2;
pub const OPCODE_CLOSE: u8 = 0x8;
pub const OPCODE_PING: u8 = 0x9;
pub const OPCODE_PONG: u8 = 0xA;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct HostKey {
    pub owner_user_id: String,
    pub device_id: String,
}

impl HostKey {
    pub fn new(owner_user_id: impl Into<String>, device_id: impl Into<String>) -> Self {
        Self {
            owner_user_id: owner_user_id.into(),
            device_id: device_id.into(),
        }
    }
}

#[derive(Debug)]
pub enum ControlHubError {
    HostOffline,
    Timeout,
    Disconnected,
    QueueFull,
    Protocol(String),
}

impl std::fmt::Display for ControlHubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HostOffline => f.write_str("Host control channel is offline."),
            Self::Timeout => f.write_str("Host did not respond before the timeout."),
            Self::Disconnected => f.write_str("Host disconnected before replying."),
            Self::QueueFull => f.write_str("Host control channel queue is full."),
            Self::Protocol(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ControlHubError {}

#[derive(Debug)]
pub enum WsOutgoing {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(u16, String),
}

struct ConnectedHost {
    conn_id: u64,
    owner_username: String,
    tx: mpsc::Sender<WsOutgoing>,
    latest_snapshot: Option<HostControlSnapshot>,
}

enum PendingReply {
    Command(oneshot::Sender<DeviceCommandResponse>),
    Approval(oneshot::Sender<HostApprovalResponse>),
    WebRtcAnswer(oneshot::Sender<HostWebRtcAnswer>),
}

struct PendingRpc {
    host: HostKey,
    reply: PendingReply,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct ApprovalGrantKey {
    owner_user_id: String,
    device_id: String,
    actor_key: String,
}

#[derive(Default)]
struct HubState {
    hosts: HashMap<HostKey, ConnectedHost>,
    pending: HashMap<String, PendingRpc>,
    approvals: HashMap<ApprovalGrantKey, Instant>,
}

/// Manages live Server <-> Host persistent WebSocket control channels, RPC replies,
/// snapshots, Wake-on-LAN peer delegation, and host-side approval requests.
#[derive(Default)]
pub struct ControlHub {
    next_conn_id: AtomicU64,
    state: Mutex<HubState>,
}

impl ControlHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_connected(&self, owner_user_id: &str, device_id: &str) -> bool {
        let key = HostKey::new(owner_user_id, device_id);
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.hosts.contains_key(&key)
    }

    pub fn is_connected_by_owner_username(&self, owner_username: &str, device_id: &str) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .hosts
            .iter()
            .any(|(k, v)| k.device_id == device_id && v.owner_username == owner_username)
    }

    pub fn record_approval_grant(
        &self,
        owner_user_id: &str,
        device_id: &str,
        actor_key: &str,
        ttl: Duration,
    ) {
        let now = Instant::now();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.approvals.retain(|_, exp| *exp > now);
        guard.approvals.insert(
            ApprovalGrantKey {
                owner_user_id: owner_user_id.to_owned(),
                device_id: device_id.to_owned(),
                actor_key: actor_key.to_owned(),
            },
            now + ttl,
        );
    }

    pub fn has_valid_approval_grant(
        &self,
        owner_user_id: &str,
        device_id: &str,
        actor_key: &str,
    ) -> bool {
        let now = Instant::now();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.approvals.retain(|_, exp| *exp > now);
        let key = ApprovalGrantKey {
            owner_user_id: owner_user_id.to_owned(),
            device_id: device_id.to_owned(),
            actor_key: actor_key.to_owned(),
        };
        guard.approvals.get(&key).is_some_and(|exp| *exp > now)
    }

    pub fn connected_device_ids_for_user(&self, owner_user_id: &str) -> Vec<String> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .hosts
            .keys()
            .filter(|k| k.owner_user_id == owner_user_id)
            .map(|k| k.device_id.clone())
            .collect()
    }

    pub fn latest_snapshot(
        &self,
        owner_user_id: &str,
        device_id: &str,
    ) -> Option<HostControlSnapshot> {
        let key = HostKey::new(owner_user_id, device_id);
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .hosts
            .get(&key)
            .and_then(|h| h.latest_snapshot.clone())
    }

    pub fn register_host(
        &self,
        owner_user_id: String,
        owner_username: String,
        device_id: String,
    ) -> (u64, mpsc::Receiver<WsOutgoing>) {
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel(HOST_OUTBOUND_QUEUE_CAPACITY);
        let key = HostKey::new(owner_user_id, device_id);

        let replaced = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev_snapshot = guard
                .hosts
                .get(&key)
                .and_then(|h| h.latest_snapshot.clone());
            guard.hosts.insert(
                key,
                ConnectedHost {
                    conn_id,
                    owner_username,
                    tx,
                    latest_snapshot: prev_snapshot,
                },
            )
        };
        if let Some(old) = replaced {
            let _ = old.tx.try_send(WsOutgoing::Close(
                1000,
                "Replaced by newer connection".into(),
            ));
        }

        (conn_id, rx)
    }

    pub fn unregister_host(&self, owner_user_id: &str, device_id: &str, conn_id: u64) {
        let key = HostKey::new(owner_user_id, device_id);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let should_remove = guard
            .hosts
            .get(&key)
            .is_some_and(|entry| entry.conn_id == conn_id);
        if should_remove {
            guard.hosts.remove(&key);
            // Drop any in-flight RPC senders waiting on this disconnected host so callers fail fast.
            guard.pending.retain(|_, rpc| rpc.host != key);
        }
    }

    pub fn update_snapshot(
        &self,
        owner_user_id: &str,
        device_id: &str,
        snapshot: HostControlSnapshot,
    ) {
        if snapshot.device_id != device_id {
            return;
        }
        let key = HostKey::new(owner_user_id, device_id);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.hosts.get_mut(&key) {
            entry.latest_snapshot = Some(snapshot);
        }
    }

    pub fn handle_host_event(
        &self,
        owner_user_id: &str,
        device_id: &str,
        event: HostToServerEvent,
    ) {
        let key = HostKey::new(owner_user_id, device_id);
        match event {
            HostToServerEvent::Hello {
                device_id: hello_device_id,
                snapshot,
            } => {
                if hello_device_id == device_id {
                    if let Some(snap) = snapshot {
                        self.update_snapshot(owner_user_id, device_id, snap);
                    }
                }
            }
            HostToServerEvent::SnapshotUpdate { snapshot } => {
                self.update_snapshot(owner_user_id, device_id, snapshot);
            }
            HostToServerEvent::CommandResult {
                request_id,
                ok,
                message,
                snapshot,
            } => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(ref snap) = snapshot {
                    if snap.device_id == device_id {
                        if let Some(entry) = guard.hosts.get_mut(&key) {
                            entry.latest_snapshot = Some(snap.clone());
                        }
                    }
                }
                let matches_host = guard
                    .pending
                    .get(&request_id)
                    .is_some_and(|rpc| rpc.host == key);
                if matches_host {
                    if let Some(rpc) = guard.pending.remove(&request_id) {
                        drop(guard);
                        match rpc.reply {
                            PendingReply::Command(tx) => {
                                let _ = tx.send(DeviceCommandResponse {
                                    ok,
                                    message,
                                    snapshot,
                                });
                            }
                            PendingReply::Approval(tx) => {
                                let _ = tx.send(HostApprovalResponse {
                                    approved: ok,
                                    reason: message,
                                });
                            }
                            PendingReply::WebRtcAnswer(tx) => {
                                let _ = tx.send(HostWebRtcAnswer {
                                    ok: false,
                                    error: Some(message.unwrap_or_else(|| {
                                        "Host returned a generic command result instead of a WebRTC answer."
                                            .to_owned()
                                    })),
                                    ..Default::default()
                                });
                            }
                        }
                    }
                }
            }
            HostToServerEvent::ApprovalDecision {
                request_id,
                approved,
                reason,
            } => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let matches_host = guard
                    .pending
                    .get(&request_id)
                    .is_some_and(|rpc| rpc.host == key);
                if matches_host {
                    if let Some(rpc) = guard.pending.remove(&request_id) {
                        drop(guard);
                        match rpc.reply {
                            PendingReply::Approval(tx) => {
                                let _ = tx.send(HostApprovalResponse { approved, reason });
                            }
                            PendingReply::Command(tx) => {
                                let _ = tx.send(DeviceCommandResponse {
                                    ok: approved,
                                    message: reason,
                                    snapshot: None,
                                });
                            }
                            PendingReply::WebRtcAnswer(tx) => {
                                let _ = tx.send(HostWebRtcAnswer {
                                    ok: false,
                                    error: reason.or_else(|| {
                                        Some(
                                            "Unexpected approval decision for WebRTC offer."
                                                .to_owned(),
                                        )
                                    }),
                                    ..Default::default()
                                });
                            }
                        }
                    }
                }
            }
            HostToServerEvent::WebRtcAnswer {
                request_id,
                ok,
                answer_sdp,
                width,
                height,
                fps,
                codec,
                hdr,
                can_control,
                status_code,
                error,
            } => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let matches_host = guard
                    .pending
                    .get(&request_id)
                    .is_some_and(|rpc| rpc.host == key);
                if matches_host {
                    if let Some(rpc) = guard.pending.remove(&request_id) {
                        drop(guard);
                        match rpc.reply {
                            PendingReply::WebRtcAnswer(tx) => {
                                let _ = tx.send(HostWebRtcAnswer {
                                    ok,
                                    answer_sdp,
                                    width,
                                    height,
                                    fps,
                                    codec,
                                    hdr,
                                    can_control,
                                    status_code,
                                    error,
                                });
                            }
                            PendingReply::Command(tx) => {
                                let _ = tx.send(DeviceCommandResponse {
                                    ok,
                                    message: error,
                                    snapshot: None,
                                });
                            }
                            PendingReply::Approval(tx) => {
                                let _ = tx.send(HostApprovalResponse {
                                    approved: ok,
                                    reason: error,
                                });
                            }
                        }
                    }
                }
            }
            HostToServerEvent::Pong { .. } => {}
        }
    }

    pub async fn send_command(
        &self,
        owner_user_id: &str,
        device_id: &str,
        command: ServerToHostCommand,
        rpc_timeout: Duration,
    ) -> Result<DeviceCommandResponse, ControlHubError> {
        let request_id = generate_request_id();
        let envelope = ServerControlEnvelope {
            request_id: request_id.clone(),
            command,
        };
        let payload = serde_json::to_string(&envelope)
            .map_err(|err| ControlHubError::Protocol(format!("Could not encode command: {err}")))?;

        let key = HostKey::new(owner_user_id, device_id);
        let (reply_tx, reply_rx) = oneshot::channel();
        let host_tx = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(host) = guard.hosts.get(&key) else {
                return Err(ControlHubError::HostOffline);
            };
            let tx = host.tx.clone();
            guard.pending.insert(
                request_id.clone(),
                PendingRpc {
                    host: key,
                    reply: PendingReply::Command(reply_tx),
                },
            );
            tx
        };

        if let Err(err) = host_tx.try_send(WsOutgoing::Text(payload)) {
            self.remove_pending(&request_id);
            return Err(match err {
                mpsc::error::TrySendError::Full(_) => ControlHubError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => ControlHubError::HostOffline,
            });
        }

        match timeout(rpc_timeout, reply_rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => {
                self.remove_pending(&request_id);
                Err(ControlHubError::Disconnected)
            }
            Err(_) => {
                self.remove_pending(&request_id);
                Err(ControlHubError::Timeout)
            }
        }
    }

    /// Sends a one-way notification envelope to an online host without waiting for a reply.
    /// Returns `true` if the host was connected and the message was enqueued.
    pub fn notify_host(
        &self,
        owner_user_id: &str,
        device_id: &str,
        command: ServerToHostCommand,
    ) -> bool {
        let request_id = generate_request_id();
        let envelope = ServerControlEnvelope {
            request_id,
            command,
        };
        let Ok(payload) = serde_json::to_string(&envelope) else {
            return false;
        };
        let key = HostKey::new(owner_user_id, device_id);
        let tx = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.hosts.get(&key).map(|h| h.tx.clone())
        };
        let Some(tx) = tx else {
            return false;
        };
        tx.try_send(WsOutgoing::Text(payload)).is_ok()
    }

    pub async fn request_approval(
        &self,
        owner_user_id: &str,
        device_id: &str,
        viewer_label: String,
        permission: String,
        source_ip: Option<String>,
        rpc_timeout: Duration,
    ) -> Result<HostApprovalResponse, ControlHubError> {
        let request_id = generate_request_id();
        let envelope = ServerControlEnvelope {
            request_id: request_id.clone(),
            command: ServerToHostCommand::RequestApproval {
                request_id: request_id.clone(),
                viewer_label,
                permission,
                source_ip,
            },
        };
        let payload = serde_json::to_string(&envelope).map_err(|err| {
            ControlHubError::Protocol(format!("Could not encode approval request: {err}"))
        })?;

        let key = HostKey::new(owner_user_id, device_id);
        let (reply_tx, reply_rx) = oneshot::channel();
        let host_tx = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(host) = guard.hosts.get(&key) else {
                return Err(ControlHubError::HostOffline);
            };
            let tx = host.tx.clone();
            guard.pending.insert(
                request_id.clone(),
                PendingRpc {
                    host: key,
                    reply: PendingReply::Approval(reply_tx),
                },
            );
            tx
        };

        if let Err(err) = host_tx.try_send(WsOutgoing::Text(payload)) {
            self.remove_pending(&request_id);
            return Err(match err {
                mpsc::error::TrySendError::Full(_) => ControlHubError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => ControlHubError::HostOffline,
            });
        }

        match timeout(rpc_timeout, reply_rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => {
                self.remove_pending(&request_id);
                Err(ControlHubError::Disconnected)
            }
            Err(_) => {
                self.remove_pending(&request_id);
                Err(ControlHubError::Timeout)
            }
        }
    }

    pub async fn send_webrtc_offer(
        &self,
        owner_user_id: &str,
        device_id: &str,
        command: ServerToHostCommand,
        rpc_timeout: Duration,
    ) -> Result<HostWebRtcAnswer, ControlHubError> {
        let request_id = generate_request_id();
        let envelope = ServerControlEnvelope {
            request_id: request_id.clone(),
            command,
        };
        let payload = serde_json::to_string(&envelope).map_err(|err| {
            ControlHubError::Protocol(format!("Could not encode WebRTC offer: {err}"))
        })?;

        let key = HostKey::new(owner_user_id, device_id);
        let (reply_tx, reply_rx) = oneshot::channel();
        let host_tx = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(host) = guard.hosts.get(&key) else {
                return Err(ControlHubError::HostOffline);
            };
            let tx = host.tx.clone();
            guard.pending.insert(
                request_id.clone(),
                PendingRpc {
                    host: key,
                    reply: PendingReply::WebRtcAnswer(reply_tx),
                },
            );
            tx
        };

        if let Err(err) = host_tx.try_send(WsOutgoing::Text(payload)) {
            self.remove_pending(&request_id);
            return Err(match err {
                mpsc::error::TrySendError::Full(_) => ControlHubError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => ControlHubError::HostOffline,
            });
        }

        match timeout(rpc_timeout, reply_rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => {
                self.remove_pending(&request_id);
                Err(ControlHubError::Disconnected)
            }
            Err(_) => {
                self.remove_pending(&request_id);
                Err(ControlHubError::Timeout)
            }
        }
    }

    /// Finds an online peer host owned by the same user that can send a LAN Wake-on-LAN packet.
    pub fn find_wol_delegate(
        &self,
        owner_user_id: &str,
        exclude_device_id: &str,
        preferred_device_id: Option<&str>,
    ) -> Option<String> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(preferred) = preferred_device_id {
            if preferred == exclude_device_id {
                return None;
            }
            let key = HostKey::new(owner_user_id, preferred);
            return guard.hosts.contains_key(&key).then(|| preferred.to_owned());
        }
        guard
            .hosts
            .keys()
            .filter(|k| k.owner_user_id == owner_user_id && k.device_id != exclude_device_id)
            .map(|k| k.device_id.clone())
            .min()
    }

    fn remove_pending(&self, request_id: &str) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending.remove(request_id);
    }
}

fn generate_request_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Validates RFC 6455 WebSocket upgrade request headers and returns the computed `Sec-WebSocket-Accept` value.
pub fn validate_websocket_upgrade_headers(headers: &HeaderMap) -> Result<String, &'static str> {
    let upgrade_ok = headers
        .get_all(UPGRADE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("websocket"))
        });
    if !upgrade_ok {
        return Err("Missing or invalid Upgrade: websocket header.");
    }

    let connection_ok = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        });
    if !connection_ok {
        return Err("Missing or invalid Connection: Upgrade header.");
    }

    let version_ok = headers
        .get(SEC_WEBSOCKET_VERSION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "13");
    if !version_ok {
        return Err("Unsupported or missing Sec-WebSocket-Version (expected 13).");
    }

    let Some(key) = headers
        .get(SEC_WEBSOCKET_KEY)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 64)
    else {
        return Err("Missing Sec-WebSocket-Key header.");
    };

    Ok(compute_websocket_accept(key))
}

pub fn compute_websocket_accept(sec_websocket_key: &str) -> String {
    let mut input = Vec::with_capacity(sec_websocket_key.len() + WS_ACCEPT_GUID.len());
    input.extend_from_slice(sec_websocket_key.trim().as_bytes());
    input.extend_from_slice(WS_ACCEPT_GUID.as_bytes());
    let digest = sha1_digest(&input);
    STANDARD.encode(digest)
}

#[derive(Debug, Eq, PartialEq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

/// Stateful RFC 6455 frame reader supporting fragmentation and interleaved control frames.
pub struct WsReader<R> {
    reader: R,
    require_masked: bool,
    max_message_bytes: usize,
    frag_opcode: Option<u8>,
    frag_buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> WsReader<R> {
    pub fn new(reader: R, require_masked: bool) -> Self {
        Self {
            reader,
            require_masked,
            max_message_bytes: MAX_WS_MESSAGE_BYTES,
            frag_opcode: None,
            frag_buf: Vec::new(),
        }
    }

    pub async fn read_message(&mut self) -> Result<Option<WsMessage>, String> {
        loop {
            let mut head = [0u8; 2];
            match self.reader.read_exact(&mut head).await {
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(err) => return Err(format!("WebSocket read error: {err}")),
            }

            let fin = (head[0] & 0x80) != 0;
            let rsv = head[0] & 0x70;
            if rsv != 0 {
                return Err("Unsupported non-zero WebSocket RSV bits.".into());
            }
            let opcode = head[0] & 0x0F;
            let masked = (head[1] & 0x80) != 0;
            if self.require_masked && !masked {
                return Err("Client WebSocket frames must be masked.".into());
            }

            let len7 = head[1] & 0x7F;
            let payload_len: usize = match len7 {
                0..=125 => len7 as usize,
                126 => {
                    let mut ext = [0u8; 2];
                    self.reader
                        .read_exact(&mut ext)
                        .await
                        .map_err(|err| format!("WebSocket length read error: {err}"))?;
                    u16::from_be_bytes(ext) as usize
                }
                127 => {
                    let mut ext = [0u8; 8];
                    self.reader
                        .read_exact(&mut ext)
                        .await
                        .map_err(|err| format!("WebSocket 64-bit length read error: {err}"))?;
                    let raw = u64::from_be_bytes(ext);
                    if (raw & (1u64 << 63)) != 0 {
                        return Err("Invalid 64-bit WebSocket payload length.".into());
                    }
                    usize::try_from(raw).map_err(|_| {
                        "WebSocket payload length exceeds platform usize.".to_owned()
                    })?
                }
                _ => unreachable!(),
            };

            let is_control = (opcode & 0x08) != 0;
            if is_control {
                if !fin {
                    return Err("Control frames must not be fragmented.".into());
                }
                if payload_len > 125 {
                    return Err("Control frame payload exceeds 125 bytes.".into());
                }
            } else if payload_len > self.max_message_bytes
                || self.frag_buf.len().saturating_add(payload_len) > self.max_message_bytes
            {
                return Err("WebSocket message exceeds maximum allowed size.".into());
            }

            let mask_key = if masked {
                let mut key = [0u8; 4];
                self.reader
                    .read_exact(&mut key)
                    .await
                    .map_err(|err| format!("WebSocket mask read error: {err}"))?;
                Some(key)
            } else {
                None
            };

            let mut payload = vec![0u8; payload_len];
            if payload_len > 0 {
                self.reader
                    .read_exact(&mut payload)
                    .await
                    .map_err(|err| format!("WebSocket payload read error: {err}"))?;
            }
            if let Some(key) = mask_key {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= key[i & 3];
                }
            }

            match opcode {
                OPCODE_PING => return Ok(Some(WsMessage::Ping(payload))),
                OPCODE_PONG => return Ok(Some(WsMessage::Pong(payload))),
                OPCODE_CLOSE => {
                    let close_info = if payload.len() >= 2 {
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
                        Some((code, reason))
                    } else {
                        None
                    };
                    return Ok(Some(WsMessage::Close(close_info)));
                }
                OPCODE_TEXT | OPCODE_BINARY => {
                    if self.frag_opcode.is_some() {
                        return Err(
                            "Received new data frame before previous fragmented message finished."
                                .into(),
                        );
                    }
                    if fin {
                        return decode_data_message(opcode, payload).map(Some);
                    }
                    self.frag_opcode = Some(opcode);
                    self.frag_buf = payload;
                }
                OPCODE_CONTINUATION => {
                    let Some(initial_opcode) = self.frag_opcode else {
                        return Err("Unexpected WebSocket continuation frame.".into());
                    };
                    self.frag_buf.extend_from_slice(&payload);
                    if fin {
                        self.frag_opcode = None;
                        let complete = std::mem::take(&mut self.frag_buf);
                        return decode_data_message(initial_opcode, complete).map(Some);
                    }
                }
                _ => return Err(format!("Unsupported WebSocket opcode 0x{opcode:x}.")),
            }
        }
    }
}

fn decode_data_message(opcode: u8, payload: Vec<u8>) -> Result<WsMessage, String> {
    match opcode {
        OPCODE_TEXT => String::from_utf8(payload)
            .map(WsMessage::Text)
            .map_err(|_| "Invalid UTF-8 in WebSocket text frame.".to_owned()),
        OPCODE_BINARY => Ok(WsMessage::Binary(payload)),
        _ => Err(format!("Unexpected data opcode 0x{opcode:x}.")),
    }
}

pub async fn write_ws_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
    masked: bool,
) -> Result<(), String> {
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0F));
    let mask_bit = if masked { 0x80 } else { 0x00 };
    let len = payload.len();
    if len <= 125 {
        header.push(mask_bit | (len as u8));
    } else if len <= u16::MAX as usize {
        header.push(mask_bit | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(mask_bit | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }

    if masked {
        let mut key = [0u8; 4];
        getrandom::fill(&mut key).map_err(|err| format!("RNG error for WS mask: {err}"))?;
        header.extend_from_slice(&key);
        let mut masked_payload = payload.to_vec();
        for (i, byte) in masked_payload.iter_mut().enumerate() {
            *byte ^= key[i & 3];
        }
        writer
            .write_all(&header)
            .await
            .map_err(|err| format!("WebSocket write header error: {err}"))?;
        writer
            .write_all(&masked_payload)
            .await
            .map_err(|err| format!("WebSocket write payload error: {err}"))?;
    } else {
        writer
            .write_all(&header)
            .await
            .map_err(|err| format!("WebSocket write header error: {err}"))?;
        if !payload.is_empty() {
            writer
                .write_all(payload)
                .await
                .map_err(|err| format!("WebSocket write payload error: {err}"))?;
        }
    }
    writer
        .flush()
        .await
        .map_err(|err| format!("WebSocket flush error: {err}"))
}

pub async fn write_ws_text<W: AsyncWrite + Unpin>(
    writer: &mut W,
    text: &str,
    masked: bool,
) -> Result<(), String> {
    write_ws_frame(writer, OPCODE_TEXT, text.as_bytes(), masked).await
}

pub async fn write_ws_close<W: AsyncWrite + Unpin>(
    writer: &mut W,
    code: u16,
    reason: &str,
    masked: bool,
) -> Result<(), String> {
    let mut payload = Vec::with_capacity(2 + reason.len().min(123));
    payload.extend_from_slice(&code.to_be_bytes());
    let truncated = &reason.as_bytes()[..reason.len().min(123)];
    payload.extend_from_slice(truncated);
    write_ws_frame(writer, OPCODE_CLOSE, &payload, masked).await
}

/// Runs a single authenticated Host <-> Server WebSocket control session until closed or shutdown.
pub async fn run_host_ws_connection(
    upgraded: Upgraded,
    hub: Arc<ControlHub>,
    owner_user_id: String,
    owner_username: String,
    device_id: String,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let io = TokioIo::new(upgraded);
    let (read_half, mut write_half) = tokio::io::split(io);

    // Run `WsReader::read_message` (which uses non-cancel-safe `read_exact`) in a dedicated task
    // so `tokio::select!` only polls cancel-safe channel/timer/watch futures.
    let (in_tx, mut in_rx) = mpsc::channel::<Result<Option<WsMessage>, String>>(32);
    let reader_task = tokio::spawn(async move {
        let mut ws_reader = WsReader::new(read_half, true);
        loop {
            let result = ws_reader.read_message().await;
            let stop = matches!(result, Ok(None) | Ok(Some(WsMessage::Close(_))) | Err(_));
            if in_tx.send(result).await.is_err() || stop {
                break;
            }
        }
    });

    let (conn_id, mut out_rx) =
        hub.register_host(owner_user_id.clone(), owner_username, device_id.clone());
    let mut ping_ticker = interval(WS_PING_INTERVAL);
    ping_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Skip the immediate first tick.
    ping_ticker.tick().await;
    let mut last_activity = Instant::now();

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = write_ws_close(&mut write_half, 1001, "Server shutting down", false).await;
                    break;
                }
            }
            _ = ping_ticker.tick() => {
                if last_activity.elapsed() >= WS_IDLE_TIMEOUT {
                    let _ = write_ws_close(&mut write_half, 1001, "Idle timeout", false).await;
                    break;
                }
                if write_ws_frame(&mut write_half, OPCODE_PING, b"keepalive", false).await.is_err() {
                    break;
                }
            }
            outbound = out_rx.recv() => {
                let Some(msg) = outbound else {
                    break;
                };
                let write_res = match msg {
                    WsOutgoing::Text(text) => write_ws_text(&mut write_half, &text, false).await,
                    WsOutgoing::Ping(data) => write_ws_frame(&mut write_half, OPCODE_PING, &data, false).await,
                    WsOutgoing::Pong(data) => write_ws_frame(&mut write_half, OPCODE_PONG, &data, false).await,
                    WsOutgoing::Close(code, reason) => {
                        let _ = write_ws_close(&mut write_half, code, &reason, false).await;
                        break;
                    }
                };
                if write_res.is_err() {
                    break;
                }
            }
            incoming = in_rx.recv() => {
                match incoming {
                    Some(Ok(Some(WsMessage::Text(text)))) => {
                        last_activity = Instant::now();
                        if let Ok(event) = serde_json::from_str::<HostToServerEvent>(&text) {
                            hub.handle_host_event(&owner_user_id, &device_id, event);
                        }
                    }
                    Some(Ok(Some(WsMessage::Ping(payload)))) => {
                        last_activity = Instant::now();
                        if write_ws_frame(&mut write_half, OPCODE_PONG, &payload, false).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Some(WsMessage::Pong(_)))) => {
                        last_activity = Instant::now();
                    }
                    Some(Ok(Some(WsMessage::Binary(_)))) => {
                        last_activity = Instant::now();
                    }
                    Some(Ok(Some(WsMessage::Close(_)))) => {
                        let _ = write_ws_close(&mut write_half, 1000, "bye", false).await;
                        break;
                    }
                    Some(Ok(None)) | Some(Err(_)) | None => {
                        break;
                    }
                }
            }
        }
    }

    reader_task.abort();
    hub.unregister_host(&owner_user_id, &device_id, conn_id);
}

/// Parses a MAC address (`AA:BB:CC:DD:EE:FF`, `AA-BB-CC-DD-EE-FF`, or `AABBCCDDEEFF`).
pub fn parse_mac_address(raw: &str) -> Result<[u8; 6], String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("MAC address cannot be empty.".into());
    }

    let hex_only: String = if trimmed.contains(':') || trimmed.contains('-') {
        let sep = if trimmed.contains(':') { ':' } else { '-' };
        let parts: Vec<&str> = trimmed.split(sep).collect();
        if parts.len() != 6 || parts.iter().any(|p| p.len() != 2) {
            return Err("MAC address must have 6 hex octets (e.g. AA:BB:CC:DD:EE:FF).".into());
        }
        parts.concat()
    } else if trimmed.len() == 12 {
        trimmed.to_owned()
    } else {
        return Err("MAC address must have 6 hex octets (e.g. AA:BB:CC:DD:EE:FF).".into());
    };

    let bytes = hex_only.as_bytes();
    let mut mac = [0u8; 6];
    for i in 0..6 {
        let hi = from_hex(bytes[i * 2])
            .ok_or_else(|| "MAC address contains non-hex characters.".to_owned())?;
        let lo = from_hex(bytes[i * 2 + 1])
            .ok_or_else(|| "MAC address contains non-hex characters.".to_owned())?;
        mac[i] = (hi << 4) | lo;
    }

    if mac == [0u8; 6] || mac == [0xFF; 6] {
        return Err("MAC address cannot be all-zeros or broadcast FF:FF:FF:FF:FF:FF.".into());
    }
    Ok(mac)
}

pub fn format_mac_address(mac: [u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Builds a standard 102-byte Wake-on-LAN UDP Magic Packet (6x 0xFF + 16x MAC).
pub fn build_wol_magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0u8; 102];
    packet[..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        packet[start..start + 6].copy_from_slice(&mac);
    }
    packet
}

/// Validates a Wake-on-LAN target broadcast/LAN IPv4 address (SSRF-protected).
pub fn resolve_wol_broadcast_addr(raw: Option<&str>) -> Result<SocketAddrV4, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(SocketAddrV4::new(Ipv4Addr::BROADCAST, DEFAULT_WOL_PORT));
    };

    let addr = match raw.parse::<SocketAddrV4>() {
        Ok(sa) => sa,
        Err(_) => match raw.parse::<Ipv4Addr>() {
            Ok(ip) => SocketAddrV4::new(ip, DEFAULT_WOL_PORT),
            Err(_) => {
                return Err(
                    "Wake-on-LAN broadcast_addr must be a valid IPv4 address or IPv4:port.".into(),
                );
            }
        },
    };

    if addr.port() == 0 {
        return Err("Wake-on-LAN port must be between 1 and 65535.".into());
    }

    let ip = *addr.ip();
    if ip != Ipv4Addr::BROADCAST && !is_allowed_ip(ip) {
        return Err(
            "Wake-on-LAN target must be 255.255.255.255 or a private/VPN/link-local/loopback IPv4 address."
                .into(),
        );
    }

    Ok(addr)
}

/// Sends a Wake-on-LAN UDP Magic Packet directly from the server.
pub async fn send_wol_udp_packet(mac: [u8; 6], target: SocketAddrV4) -> Result<(), String> {
    let packet = build_wol_magic_packet(mac);
    let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .await
        .map_err(|err| format!("Could not bind UDP socket for WOL: {err}"))?;
    socket
        .set_broadcast(true)
        .map_err(|err| format!("Could not enable UDP broadcast for WOL: {err}"))?;
    socket
        .send_to(&packet, target)
        .await
        .map_err(|err| format!("Could not send WOL UDP packet to {target}: {err}"))?;
    Ok(())
}

fn from_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use hyper::header::{
        CONNECTION, HeaderValue, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE,
    };
    use remoters_core::account::{
        HostControlSnapshot, HostToServerEvent, ServerControlEnvelope, ServerToHostCommand,
    };

    use super::*;

    #[test]
    fn rfc6455_websocket_accept_vector() {
        assert_eq!(
            compute_websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn validates_websocket_upgrade_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, HeaderValue::from_static("WebSocket"));
        headers.insert(CONNECTION, HeaderValue::from_static("keep-alive, Upgrade"));
        headers.insert(SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));
        headers.insert(
            SEC_WEBSOCKET_KEY,
            HeaderValue::from_static("dGhlIHNhbXBsZSBub25jZQ=="),
        );
        assert_eq!(
            validate_websocket_upgrade_headers(&headers).unwrap(),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );

        headers.remove(SEC_WEBSOCKET_KEY);
        assert!(validate_websocket_upgrade_headers(&headers).is_err());
    }

    #[tokio::test]
    async fn ws_codec_handles_masking_large_payloads_and_interleaved_ping() {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let mut reader = WsReader::new(server, true);

        // Write a fragmented masked text message with an interleaved Ping frame.
        let part1 = b"hello ";
        let part2 = b"world!";
        let mask = [0x12, 0x34, 0x56, 0x78];

        // Frame 1: FIN=0, TEXT, masked
        let mut f1 = vec![OPCODE_TEXT, 0x80 | (part1.len() as u8)];
        f1.extend_from_slice(&mask);
        for (i, b) in part1.iter().enumerate() {
            f1.push(b ^ mask[i & 3]);
        }
        client.write_all(&f1).await.unwrap();

        // Interleaved Ping frame: FIN=1, PING, masked
        write_ws_frame(&mut client, OPCODE_PING, b"ping-1", true)
            .await
            .unwrap();

        // Frame 2: FIN=1, CONTINUATION, masked
        let mut f2 = vec![0x80 | OPCODE_CONTINUATION, 0x80 | (part2.len() as u8)];
        f2.extend_from_slice(&mask);
        for (i, b) in part2.iter().enumerate() {
            f2.push(b ^ mask[i & 3]);
        }
        client.write_all(&f2).await.unwrap();

        // Medium (>125 bytes) masked text frame
        let medium = "A".repeat(1024);
        write_ws_text(&mut client, &medium, true).await.unwrap();
        client.flush().await.unwrap();

        assert_eq!(
            reader.read_message().await.unwrap(),
            Some(WsMessage::Ping(b"ping-1".to_vec()))
        );
        assert_eq!(
            reader.read_message().await.unwrap(),
            Some(WsMessage::Text("hello world!".into()))
        );
        assert_eq!(
            reader.read_message().await.unwrap(),
            Some(WsMessage::Text(medium))
        );
    }

    #[tokio::test]
    async fn ws_codec_rejects_unmasked_client_frame() {
        let (mut client, server) = tokio::io::duplex(1024);
        let mut reader = WsReader::new(server, true);
        write_ws_text(&mut client, "unmasked", false).await.unwrap();
        assert!(reader.read_message().await.is_err());
    }

    #[test]
    fn wol_mac_and_magic_packet_and_ssrf_checks() {
        let mac = parse_mac_address("aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(mac, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(parse_mac_address("AA-BB-CC-DD-EE-FF").unwrap(), mac);
        assert_eq!(parse_mac_address("aabbccddeeff").unwrap(), mac);
        assert_eq!(format_mac_address(mac), "AA:BB:CC:DD:EE:FF");

        assert!(parse_mac_address("00:00:00:00:00:00").is_err());
        assert!(parse_mac_address("FF:FF:FF:FF:FF:FF").is_err());
        assert!(parse_mac_address("zz:bb:cc:dd:ee:ff").is_err());

        let packet = build_wol_magic_packet(mac);
        assert_eq!(packet.len(), 102);
        assert_eq!(&packet[..6], &[0xFF; 6]);
        for chunk in packet[6..].chunks_exact(6) {
            assert_eq!(chunk, &mac);
        }

        assert_eq!(
            resolve_wol_broadcast_addr(None).unwrap(),
            SocketAddrV4::new(Ipv4Addr::BROADCAST, 9)
        );
        assert_eq!(
            resolve_wol_broadcast_addr(Some("192.168.1.255")).unwrap(),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 255), 9)
        );
        assert!(resolve_wol_broadcast_addr(Some("8.8.8.8:9")).is_err());
        assert!(resolve_wol_broadcast_addr(Some("192.168.1.255:0")).is_err());
    }

    #[tokio::test]
    async fn control_hub_isolates_users_and_handles_reconnect_race() {
        let hub = Arc::new(ControlHub::new());
        let (conn_a1, mut rx_a1) =
            hub.register_host("user-a".into(), "alice".into(), "shared-id".into());
        let (conn_b1, mut rx_b1) =
            hub.register_host("user-b".into(), "bob".into(), "shared-id".into());

        // Start a command to user-a/shared-id.
        let hub_cmd = hub.clone();
        let cmd_task = tokio::spawn(async move {
            hub_cmd
                .send_command(
                    "user-a",
                    "shared-id",
                    ServerToHostCommand::GetSnapshot,
                    Duration::from_secs(2),
                )
                .await
        });

        let msg = rx_a1.recv().await.unwrap();
        let WsOutgoing::Text(raw) = msg else {
            panic!("expected text frame");
        };
        let env: ServerControlEnvelope = serde_json::from_str(&raw).unwrap();

        // User B must NOT be able to spoof a CommandResult for User A's request_id.
        hub.handle_host_event(
            "user-b",
            "shared-id",
            HostToServerEvent::CommandResult {
                request_id: env.request_id.clone(),
                ok: false,
                message: Some("spoofed".into()),
                snapshot: None,
            },
        );
        assert!(rx_b1.try_recv().is_err());

        // Now User A responds legitimately.
        hub.handle_host_event(
            "user-a",
            "shared-id",
            HostToServerEvent::CommandResult {
                request_id: env.request_id,
                ok: true,
                message: Some("ok".into()),
                snapshot: Some(HostControlSnapshot {
                    device_id: "shared-id".into(),
                    sharing: true,
                    view_only: false,
                    privacy_screen: false,
                    host_address: Some("127.0.0.1:47821".into()),
                    pairing_code: Some("pair-123".into()),
                    display_label: "Main".into(),
                    active_viewers: 1,
                    metrics: None,
                    ..Default::default()
                }),
            },
        );

        let reply = cmd_task.await.unwrap().unwrap();
        assert!(reply.ok);
        assert_eq!(reply.message.as_deref(), Some("ok"));
        assert!(hub.latest_snapshot("user-a", "shared-id").is_some());
        assert!(hub.latest_snapshot("user-b", "shared-id").is_none());

        // Reconnect race: conn_a2 replaces conn_a1, then conn_a1 unregisters — conn_a2 must stay live!
        let (conn_a2, _rx_a2) =
            hub.register_host("user-a".into(), "alice".into(), "shared-id".into());
        hub.unregister_host("user-a", "shared-id", conn_a1);
        assert!(hub.is_connected("user-a", "shared-id"));
        hub.unregister_host("user-a", "shared-id", conn_a2);
        assert!(!hub.is_connected("user-a", "shared-id"));
        assert!(hub.is_connected("user-b", "shared-id"));
        hub.unregister_host("user-b", "shared-id", conn_b1);
    }
}
