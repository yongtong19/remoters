use std::{
    io::{BufRead, BufReader, Write},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use crate::events::{EngineEventKind, EventBus};

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_MACOS_DAEMON_IPC_SOCKET: &str = "/var/run/remoters-host-ipc.sock";
pub const DEFAULT_LINUX_SYSTEM_IPC_SOCKET: &str = "/run/remoters/service.sock";
pub const DEFAULT_WINDOWS_IPC_PIPE: &str = r"\\.\pipe\remoters-service";
pub const IPC_ENDPOINT_ENV: &str = "REMOTERS_IPC_ENDPOINT";
pub const MAX_IPC_LINE_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostControlMode {
    #[default]
    Collaborative,
    SingleController,
}

impl HostControlMode {
    pub const fn from_u32(raw: u32) -> Self {
        match raw {
            1 => Self::SingleController,
            _ => Self::Collaborative,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Collaborative => "collaborative",
            Self::SingleController => "single",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceConfig {
    pub bind: Option<String>,
    pub display: Option<String>,
    pub view_only: bool,
    pub control_mode: Option<String>,
    pub privacy_screen: bool,
    pub account_server: Option<String>,
    pub invite_file: Option<String>,
    pub config_dir: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerSessionInfo {
    pub address: String,
    pub is_controller: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PendingApprovalRequest {
    pub request_id: String,
    pub requester: String,
    pub access_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ip: Option<String>,
    pub requested_view_only: bool,
    pub expires_at_unix_ms: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostServiceSnapshot {
    pub protocol_version: u32,
    pub running: bool,
    pub sharing: bool,
    pub pairing_code: Option<String>,
    pub bind_addr: Option<String>,
    pub lan_addresses: Vec<String>,
    pub display_target: Option<String>,
    pub control_mode: String,
    pub view_only: bool,
    pub privacy_screen: bool,
    pub viewer_count: usize,
    pub peer_addresses: Vec<String>,
    pub peers: Vec<PeerSessionInfo>,
    pub active_format: Option<(u16, u16, u16)>,
    pub account_logged_in: bool,
    pub account_user: Option<String>,
    pub account_server: Option<String>,
    pub account_error: Option<String>,
    pub last_error: Option<String>,
    pub service_pid: u32,
    pub ipc_endpoint: String,
    pub config: ServiceConfig,
    pub pending_approvals: Vec<PendingApprovalRequest>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServiceRequest {
    #[default]
    GetSnapshot,
    StartShare {
        #[serde(default)]
        config: Option<ServiceConfig>,
    },
    StopShare,
    RotatePairingCode,
    SetControlMode {
        mode: String,
    },
    SetPrivacyScreen {
        enabled: bool,
    },
    DisconnectPeer {
        #[serde(default)]
        address: Option<String>,
    },
    UpdateConfig {
        config: ServiceConfig,
        #[serde(default)]
        restart_if_sharing: bool,
    },
    ReloadAccount,
    RespondApproval {
        request_id: String,
        approved: bool,
        #[serde(default)]
        view_only: bool,
    },
    Shutdown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceRequestEnvelope {
    pub version: u32,
    pub request: ServiceRequest,
}

impl Default for ServiceRequestEnvelope {
    fn default() -> Self {
        Self {
            version: PROTOCOL_VERSION,
            request: ServiceRequest::GetSnapshot,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceResponse {
    pub version: u32,
    pub ok: bool,
    pub error: Option<String>,
    pub snapshot: Option<HostServiceSnapshot>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HostStateDto {
    pub sharing: bool,
    pub managed_by_service: bool,
    pub service_installed: bool,
    pub service_running: bool,
    pub pairing_code: Option<String>,
    pub bind_addr: Option<String>,
    pub display_target: Option<String>,
    pub control_mode: String,
    pub view_only: bool,
    pub privacy_screen: bool,
    pub peers: Vec<PeerSessionInfo>,
    pub pending_approvals: Vec<PendingApprovalRequest>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct HostStartConfig {
    pub bind: Option<String>,
    pub display: Option<String>,
    pub view_only: bool,
    pub control_mode: Option<String>,
    pub privacy_screen: bool,
}

pub struct HostController {
    state: Arc<Mutex<HostStateDto>>,
    service_snapshot: Arc<Mutex<Option<HostServiceSnapshot>>>,
    events: Arc<EventBus>,
    runtime: Handle,
}

impl HostController {
    pub fn new(events: Arc<EventBus>, runtime: Handle) -> Self {
        Self {
            state: Arc::new(Mutex::new(HostStateDto {
                control_mode: HostControlMode::Collaborative.as_str().to_owned(),
                ..HostStateDto::default()
            })),
            service_snapshot: Arc::new(Mutex::new(None)),
            events,
            runtime,
        }
    }

    pub fn state_dto(&self) -> HostStateDto {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn service_snapshot(&self) -> Option<HostServiceSnapshot> {
        self.service_snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn start_host(&self, cfg: HostStartConfig) -> Result<()> {
        let code = generate_pairing_code();
        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.sharing = true;
            guard.pairing_code = Some(code);
            guard.bind_addr = Some(cfg.bind.unwrap_or_else(|| "0.0.0.0:47821".to_owned()));
            guard.display_target = Some(cfg.display.unwrap_or_else(|| "primary".to_owned()));
            guard.view_only = cfg.view_only;
            guard.privacy_screen = cfg.privacy_screen;
            if let Some(mode) = cfg.control_mode {
                guard.control_mode = mode;
            }
            guard.last_error = None;
            guard.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
        Ok(())
    }

    pub fn stop_host(&self) {
        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.sharing = false;
            guard.pairing_code = None;
            guard.peers.clear();
            guard.pending_approvals.clear();
            guard.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
    }

    pub fn rotate_pairing_code(&self) -> Result<()> {
        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if !guard.sharing {
                bail!("Host is not currently sharing.");
            }
            guard.pairing_code = Some(generate_pairing_code());
            guard.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
        Ok(())
    }

    pub fn set_control_mode(&self, mode: HostControlMode) {
        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.control_mode = mode.as_str().to_owned();
            guard.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
    }

    pub fn set_privacy_screen(&self, enabled: bool) {
        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.privacy_screen = enabled;
            guard.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
    }

    pub fn disconnect_peer(&self, peer_addr: Option<&str>) {
        let peers = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(addr) = peer_addr {
                guard.peers.retain(|p| p.address != addr);
            } else {
                guard.peers.clear();
            }
            guard.peers.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostPeersChanged, 0, &peers);
    }

    pub fn respond_approval(&self, request_id: &str, approved: bool, view_only: bool) -> Result<()> {
        if request_id.trim().is_empty() {
            bail!("Approval request_id must not be empty.");
        }
        // If connected to a background service daemon, forward the approval decision over IPC.
        let _ = send_ipc_request(&ServiceRequest::RespondApproval {
            request_id: request_id.to_owned(),
            approved,
            view_only,
        });
        let remaining = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .pending_approvals
                .retain(|req| req.request_id != request_id);
            guard.pending_approvals.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostApprovalsChanged, 0, &remaining);
        Ok(())
    }

    pub fn poll_service_status(&self) {
        let state = Arc::clone(&self.state);
        let snap_slot = Arc::clone(&self.service_snapshot);
        let events = Arc::clone(&self.events);
        self.runtime.spawn_blocking(move || {
            match send_ipc_request(&ServiceRequest::GetSnapshot) {
                Ok(resp) if resp.ok => {
                    if let Some(snapshot) = resp.snapshot {
                        {
                            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                            s.service_installed = true;
                            s.service_running = snapshot.running;
                            s.managed_by_service = snapshot.running;
                        }
                        *snap_slot.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(snapshot.clone());
                        events.emit_json(EngineEventKind::ServiceSnapshotUpdated, 0, &snapshot);
                    }
                }
                _ => {
                    let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                    s.service_running = false;
                    s.managed_by_service = false;
                    *snap_slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
                }
            }
        });
    }

    pub fn send_service_command(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
        let resp = send_ipc_request(request)?;
        if let Some(snapshot) = resp.snapshot.clone() {
            *self
                .service_snapshot
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(snapshot.clone());
            self.events
                .emit_json(EngineEventKind::ServiceSnapshotUpdated, 0, &snapshot);
        }
        Ok(resp)
    }

    pub fn install_service(&self, _config: Option<ServiceConfig>) {
        self.events.emit_json(
            EngineEventKind::ServiceActionFinished,
            0,
            &serde_json::json!({
                "install": true,
                "ok": false,
                "error": "Service installation requires running the platform installer elevation helper (--macos-install-service / --windows-install-service)."
            }),
        );
    }

    pub fn uninstall_service(&self) {
        self.events.emit_json(
            EngineEventKind::ServiceActionFinished,
            0,
            &serde_json::json!({
                "install": false,
                "ok": false,
                "error": "Service uninstallation requires running the platform installer elevation helper (--macos-uninstall-service / --windows-uninstall-service)."
            }),
        );
    }
}

fn generate_pairing_code() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let pid = std::process::id();
    let mixed = nanos.wrapping_mul(1_664_525).wrapping_add(pid ^ 0x5A17_93E1);
    format!("{:06}", mixed % 1_000_000)
}

pub fn candidate_ipc_endpoints() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(raw) = std::env::var(IPC_ENDPOINT_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
    #[cfg(target_os = "macos")]
    {
        out.push(DEFAULT_MACOS_DAEMON_IPC_SOCKET.to_owned());
    }
    #[cfg(target_os = "linux")]
    {
        out.push(DEFAULT_LINUX_SYSTEM_IPC_SOCKET.to_owned());
    }
    #[cfg(target_os = "windows")]
    {
        out.push(DEFAULT_WINDOWS_IPC_PIPE.to_owned());
    }
    out
}

pub fn send_ipc_request(request: &ServiceRequest) -> Result<ServiceResponse> {
    let envelope = ServiceRequestEnvelope {
        version: PROTOCOL_VERSION,
        request: request.clone(),
    };
    let mut payload = serde_json::to_vec(&envelope)?;
    payload.push(b'\n');

    let mut last_err = anyhow::anyhow!("No background service IPC endpoint reachable.");
    for endpoint in candidate_ipc_endpoints() {
        match send_ipc_over_endpoint(&endpoint, &payload) {
            Ok(resp) => return Ok(resp),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

#[cfg(unix)]
fn send_ipc_over_endpoint(endpoint: &str, payload: &[u8]) -> Result<ServiceResponse> {
    use std::{os::unix::net::UnixStream, path::PathBuf, time::Duration};

    let path = PathBuf::from(endpoint);
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("Failed to connect to IPC socket {}", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_millis(300)))?;
    stream.set_write_timeout(Some(Duration::from_millis(300)))?;
    stream.write_all(payload)?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 || line.len() > MAX_IPC_LINE_BYTES {
        bail!("Invalid IPC response from {}", path.display());
    }
    serde_json::from_str(&line).context("Failed to parse service IPC response JSON.")
}

#[cfg(windows)]
fn send_ipc_over_endpoint(endpoint: &str, payload: &[u8]) -> Result<ServiceResponse> {
    use std::fs::OpenOptions;

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(endpoint)
        .with_context(|| format!("Failed to open Windows named pipe {endpoint}"))?;
    file.write_all(payload)?;
    file.flush()?;

    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 || line.len() > MAX_IPC_LINE_BYTES {
        bail!("Invalid IPC response from {endpoint}");
    }
    serde_json::from_str(&line).context("Failed to parse service IPC response JSON.")
}

#[cfg(not(any(unix, windows)))]
fn send_ipc_over_endpoint(_endpoint: &str, _payload: &[u8]) -> Result<ServiceResponse> {
    bail!("Background service IPC is not supported on this platform.")
}
