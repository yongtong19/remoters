#![allow(dead_code)]

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use remoters_core::account::{AccountStorage, DEFAULT_SERVER_URL};
use serde::{Deserialize, Serialize};

use crate::{headless::HeadlessConfig, platform::display::DisplaySource, sharing::HostControlMode};

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_MACOS_DAEMON_IPC_SOCKET: &str = "/var/run/remoters-host-ipc.sock";
pub const DEFAULT_LINUX_SYSTEM_IPC_SOCKET: &str = "/run/remoters/service.sock";
pub const DEFAULT_WINDOWS_IPC_PIPE: &str = r"\\.\pipe\remoters-service";
pub const IPC_ENDPOINT_ENV: &str = "REMOTERS_IPC_ENDPOINT";
pub const MAX_IPC_LINE_BYTES: usize = 256 * 1024;
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum ServicePlatformStatus {
    #[default]
    NotInstalled,
    Installed {
        running: bool,
    },
}

impl ServicePlatformStatus {
    pub fn is_installed(self) -> bool {
        matches!(self, Self::Installed { .. })
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Installed { running: true })
    }
}

pub type BackgroundServiceStatus = ServicePlatformStatus;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceActionResult {
    pub install: bool,
    pub status: ServicePlatformStatus,
    pub outcome: std::result::Result<(), String>,
    pub cancelled: bool,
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

impl ServiceConfig {
    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Could not read service config {}", path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("Could not parse service config {}", path.display()))
    }

    pub fn load_or_default(path: &Path) -> Self {
        match Self::load_from(path) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("Using default service config ({}): {err:#}", path.display());
                Self::default()
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("Could not create directory {}", parent.display()))?;
        }
        let raw = serde_json::to_vec_pretty(self).context("Could not serialize service config")?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, raw)
            .with_context(|| format!("Could not write temporary config {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| {
            format!(
                "Could not replace service config {} with {}",
                path.display(),
                tmp.display()
            )
        })?;
        Ok(())
    }

    pub fn parse_bind_spec(raw: Option<&str>) -> (Option<Ipv4Addr>, Option<u16>) {
        let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return (None, None);
        };
        if let Ok(addr) = value.parse::<SocketAddrV4>() {
            return (Some(*addr.ip()), Some(addr.port()));
        }
        if let Ok(ip) = value.parse::<Ipv4Addr>() {
            return (Some(ip), None);
        }
        (None, None)
    }

    pub fn control_mode_enum(&self) -> HostControlMode {
        parse_control_mode(self.control_mode.as_deref())
    }

    pub(crate) fn to_headless_config(&self) -> HeadlessConfig {
        let (bind_ip, bind_port) = Self::parse_bind_spec(self.bind.as_deref());
        let display = match self.display.as_deref().map(str::trim) {
            Some("virtual") => Some(DisplaySource::Virtual),
            Some("primary") => Some(DisplaySource::Primary),
            _ => Some(DisplaySource::Virtual),
        };
        HeadlessConfig {
            bind_ip,
            bind_port,
            display,
            view_only: self.view_only,
            control_mode: self.control_mode_enum(),
            privacy_screen: self.privacy_screen,
            invite_file: self.invite_file.as_deref().map(PathBuf::from),
            account_server: self.account_server.clone(),
        }
    }

    pub(crate) fn from_headless_config(cfg: &HeadlessConfig, config_dir: Option<String>) -> Self {
        let bind = match (cfg.bind_ip, cfg.bind_port) {
            (Some(ip), Some(port)) => Some(SocketAddrV4::new(ip, port).to_string()),
            (Some(ip), None) => Some(ip.to_string()),
            (None, Some(port)) => Some(format!("0.0.0.0:{port}")),
            (None, None) => None,
        };
        let display = cfg.display.map(|source| match source {
            DisplaySource::Virtual => "virtual".to_owned(),
            DisplaySource::Primary | DisplaySource::Existing(_) => "primary".to_owned(),
        });
        Self {
            bind,
            display,
            view_only: cfg.view_only,
            control_mode: Some(control_mode_str(cfg.control_mode).to_owned()),
            privacy_screen: cfg.privacy_screen,
            account_server: cfg.account_server.clone(),
            invite_file: cfg
                .invite_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            config_dir,
        }
    }
}

pub fn control_mode_str(mode: HostControlMode) -> &'static str {
    match mode {
        HostControlMode::Collaborative => "collaborative",
        HostControlMode::SingleController => "single",
    }
}

pub fn parse_control_mode(raw: Option<&str>) -> HostControlMode {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("single") | Some("single-controller") | Some("single_controller") => {
            HostControlMode::SingleController
        }
        _ => HostControlMode::Collaborative,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum IpcEndpoint {
    UnixSocket(PathBuf),
    WindowsNamedPipe(String),
}

impl IpcEndpoint {
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("IPC endpoint cannot be empty");
        }
        if let Some(rest) = trimmed
            .strip_prefix(r"\\.\pipe\")
            .or_else(|| trimmed.strip_prefix("//./pipe/"))
        {
            if rest.is_empty() || rest.contains('\\') || rest.contains('/') {
                bail!("Invalid Windows named pipe endpoint: {trimmed}");
            }
            return Ok(Self::WindowsNamedPipe(format!(r"\\.\pipe\{rest}")));
        }
        Ok(Self::UnixSocket(PathBuf::from(trimmed)))
    }

    pub fn display_string(&self) -> String {
        match self {
            Self::UnixSocket(path) => path.to_string_lossy().into_owned(),
            Self::WindowsNamedPipe(name) => name.clone(),
        }
    }
}

pub fn default_system_ipc_endpoint() -> IpcEndpoint {
    #[cfg(target_os = "macos")]
    {
        IpcEndpoint::UnixSocket(PathBuf::from(DEFAULT_MACOS_DAEMON_IPC_SOCKET))
    }
    #[cfg(target_os = "linux")]
    {
        IpcEndpoint::UnixSocket(PathBuf::from(DEFAULT_LINUX_SYSTEM_IPC_SOCKET))
    }
    #[cfg(target_os = "windows")]
    {
        IpcEndpoint::WindowsNamedPipe(DEFAULT_WINDOWS_IPC_PIPE.to_owned())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        IpcEndpoint::UnixSocket(PathBuf::from("/tmp/remoters-service.sock"))
    }
}

pub fn resolve_user_ipc_endpoint_from(
    xdg_runtime_dir: Option<&str>,
    uid: u32,
    is_linux: bool,
    is_windows: bool,
) -> IpcEndpoint {
    if is_windows {
        return IpcEndpoint::WindowsNamedPipe(DEFAULT_WINDOWS_IPC_PIPE.to_owned());
    }
    if is_linux && let Some(dir) = xdg_runtime_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return IpcEndpoint::UnixSocket(PathBuf::from(dir).join("remoters-service.sock"));
    }
    // Keep Unix socket path short so macOS `sun_path` (104-byte limit) is never exceeded.
    IpcEndpoint::UnixSocket(PathBuf::from(format!("/tmp/remoters-service-{uid}.sock")))
}

pub fn default_user_ipc_endpoint() -> IpcEndpoint {
    let xdg = std::env::var("XDG_RUNTIME_DIR").ok();
    resolve_user_ipc_endpoint_from(
        xdg.as_deref(),
        current_effective_uid(),
        cfg!(target_os = "linux"),
        cfg!(target_os = "windows"),
    )
}

pub fn candidate_ipc_endpoints() -> Vec<IpcEndpoint> {
    let mut list = Vec::new();
    if let Ok(raw) = std::env::var(IPC_ENDPOINT_ENV)
        && let Ok(ep) = IpcEndpoint::parse(&raw)
    {
        list.push(ep);
    }
    let system = default_system_ipc_endpoint();
    if !list.contains(&system) {
        list.push(system);
    }
    let user = default_user_ipc_endpoint();
    if !list.contains(&user) {
        list.push(user);
    }
    list
}

pub fn resolve_server_ipc_endpoint(
    explicit: Option<&str>,
    is_system_service: bool,
) -> Result<IpcEndpoint> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return IpcEndpoint::parse(raw);
    }
    if let Ok(raw) = std::env::var(IPC_ENDPOINT_ENV)
        && !raw.trim().is_empty()
    {
        return IpcEndpoint::parse(&raw);
    }
    Ok(if is_system_service {
        default_system_ipc_endpoint()
    } else {
        default_user_ipc_endpoint()
    })
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerSessionInfo {
    pub address: String,
    pub is_controller: bool,
}

pub const DEFAULT_HOST_APPROVAL_TIMEOUT: Duration = Duration::from_secs(28);
pub const APPROVAL_TIMEOUT_REASON: &str = "Timed out waiting for host approval";
pub const APPROVAL_DENIED_REASON: &str = "Host denied the connection request.";
pub const APPROVAL_VIEW_ONLY_REASON: &str = "Approved (view only)";

pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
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

impl PendingApprovalRequest {
    pub fn remaining_ms_at(&self, now_unix_ms: u64) -> u64 {
        self.expires_at_unix_ms.saturating_sub(now_unix_ms)
    }

    pub fn remaining_secs_at(&self, now_unix_ms: u64) -> u64 {
        let rem = self.remaining_ms_at(now_unix_ms);
        if rem == 0 { 0 } else { rem.div_ceil(1000) }
    }

    pub fn is_expired_at(&self, now_unix_ms: u64) -> bool {
        self.expires_at_unix_ms <= now_unix_ms
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalResolution {
    pub approved: bool,
    pub view_only: bool,
    pub reason: Option<String>,
}

struct PendingApprovalEntry {
    request: PendingApprovalRequest,
    tx: tokio::sync::oneshot::Sender<ApprovalResolution>,
}

pub struct PendingApprovalRegistry {
    entries: Mutex<Vec<PendingApprovalEntry>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for PendingApprovalRegistry {
    fn default() -> Self {
        Self::new(None)
    }
}

impl PendingApprovalRegistry {
    pub fn new(on_change: Option<Arc<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            on_change,
        }
    }

    fn notify_change(&self) {
        if let Some(cb) = self.on_change.as_ref() {
            cb();
        }
    }

    fn prune_expired_locked(entries: &mut Vec<PendingApprovalEntry>, now_ms: u64) -> bool {
        let before = entries.len();
        entries.retain(|entry| !entry.request.is_expired_at(now_ms));
        entries.len() != before
    }

    pub fn register(
        &self,
        request_id: String,
        viewer_label: String,
        permission: String,
        source_ip: Option<String>,
        timeout: Duration,
    ) -> (
        PendingApprovalRequest,
        tokio::sync::oneshot::Receiver<ApprovalResolution>,
    ) {
        let now_ms = unix_now_ms();
        let expires_at_unix_ms = now_ms.saturating_add(timeout.as_millis() as u64);
        let requester = {
            let trimmed = viewer_label.trim();
            if trimmed.is_empty() {
                "Guest".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let requested_view_only = permission.trim().eq_ignore_ascii_case("view_only");
        let access_role = {
            let trimmed = permission.trim();
            if requested_view_only {
                "view_only".to_owned()
            } else if trimmed.is_empty() {
                "control".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let source_ip = source_ip
            .map(|ip| ip.trim().to_owned())
            .filter(|ip| !ip.is_empty());

        let request = PendingApprovalRequest {
            request_id: request_id.clone(),
            requester,
            access_role,
            source_ip,
            requested_view_only,
            expires_at_unix_ms,
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Self::prune_expired_locked(&mut guard, now_ms);
            guard.retain(|entry| entry.request.request_id != request_id);
            guard.push(PendingApprovalEntry {
                request: request.clone(),
                tx,
            });
        }
        self.notify_change();
        (request, rx)
    }

    pub fn respond(
        &self,
        request_id: &str,
        approved: bool,
        view_only: bool,
    ) -> std::result::Result<(PendingApprovalRequest, ApprovalResolution), String> {
        let now_ms = unix_now_ms();
        let entry = {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Self::prune_expired_locked(&mut guard, now_ms);
            let Some(pos) = guard
                .iter()
                .position(|entry| entry.request.request_id == request_id)
            else {
                return Err(format!(
                    "Approval request {request_id} not found or already expired."
                ));
            };
            guard.remove(pos)
        };
        let effective_view_only = entry.request.requested_view_only || view_only;
        let resolution = if !approved {
            ApprovalResolution {
                approved: false,
                view_only: effective_view_only,
                reason: Some(APPROVAL_DENIED_REASON.to_owned()),
            }
        } else if effective_view_only {
            ApprovalResolution {
                approved: true,
                view_only: true,
                reason: Some(APPROVAL_VIEW_ONLY_REASON.to_owned()),
            }
        } else {
            ApprovalResolution {
                approved: true,
                view_only: false,
                reason: None,
            }
        };
        let _ = entry.tx.send(resolution.clone());
        self.notify_change();
        Ok((entry.request, resolution))
    }

    pub fn remove(&self, request_id: &str) -> bool {
        let removed = {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let before = guard.len();
            guard.retain(|entry| entry.request.request_id != request_id);
            guard.len() != before
        };
        if removed {
            self.notify_change();
        }
        removed
    }

    pub fn pending_requests(&self) -> Vec<PendingApprovalRequest> {
        let now_ms = unix_now_ms();
        let (list, pruned) = {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let pruned = Self::prune_expired_locked(&mut guard, now_ms);
            let list = guard.iter().map(|entry| entry.request.clone()).collect();
            (list, pruned)
        };
        if pruned {
            self.notify_change();
        }
        list
    }

    pub fn clear_all(&self, reason: &str) {
        let entries = {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        let had_entries = !entries.is_empty();
        for entry in entries {
            let _ = entry.tx.send(ApprovalResolution {
                approved: false,
                view_only: entry.request.requested_view_only,
                reason: Some(reason.to_owned()),
            });
        }
        if had_entries {
            self.notify_change();
        }
    }

    pub fn start_approval_oneshot(
        self: &Arc<Self>,
        request_id: String,
        viewer_label: String,
        permission: String,
        source_ip: Option<String>,
        timeout: Duration,
    ) -> tokio::sync::oneshot::Receiver<crate::account_runtime::HostCommandOutcome> {
        let (_req, rx) = self.register(
            request_id.clone(),
            viewer_label,
            permission,
            source_ip,
            timeout,
        );
        let (out_tx, out_rx) = tokio::sync::oneshot::channel();
        let registry = Arc::clone(self);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let outcome = resolve_approval_wait(&registry, request_id, rx, timeout).await;
                let _ = out_tx.send(outcome);
            });
        } else {
            let _ = std::thread::Builder::new()
                .name("approval-waiter".into())
                .spawn(move || {
                    let outcome = match tokio::runtime::Builder::new_current_thread()
                        .enable_time()
                        .build()
                    {
                        Ok(rt) => {
                            rt.block_on(resolve_approval_wait(&registry, request_id, rx, timeout))
                        }
                        Err(_) => {
                            registry.remove(&request_id);
                            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                                request_id,
                                approved: false,
                                reason: Some(APPROVAL_TIMEOUT_REASON.to_owned()),
                            }
                        }
                    };
                    let _ = out_tx.send(outcome);
                });
        }
        out_rx
    }

    pub fn wait_for_approval_blocking(
        self: &Arc<Self>,
        request_id: String,
        viewer_label: String,
        permission: String,
        source_ip: Option<String>,
        timeout: Duration,
    ) -> crate::account_runtime::HostCommandOutcome {
        let rx = self.start_approval_oneshot(
            request_id.clone(),
            viewer_label,
            permission,
            source_ip,
            timeout,
        );
        rx.blocking_recv().unwrap_or_else(|_| {
            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                request_id,
                approved: false,
                reason: Some(APPROVAL_DENIED_REASON.to_owned()),
            }
        })
    }
}

async fn resolve_approval_wait(
    registry: &Arc<PendingApprovalRegistry>,
    request_id: String,
    rx: tokio::sync::oneshot::Receiver<ApprovalResolution>,
    timeout: Duration,
) -> crate::account_runtime::HostCommandOutcome {
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(resolution)) => crate::account_runtime::HostCommandOutcome::ApprovalDecision {
            request_id,
            approved: resolution.approved,
            reason: resolution.reason,
        },
        Ok(Err(_)) => {
            registry.remove(&request_id);
            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                request_id,
                approved: false,
                reason: Some(APPROVAL_DENIED_REASON.to_owned()),
            }
        }
        Err(_) => {
            registry.remove(&request_id);
            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                request_id,
                approved: false,
                reason: Some(APPROVAL_TIMEOUT_REASON.to_owned()),
            }
        }
    }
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
    #[serde(default)]
    pub pending_approvals: Vec<PendingApprovalRequest>,
}

impl HostServiceSnapshot {
    pub fn control_mode_enum(&self) -> HostControlMode {
        parse_control_mode(Some(&self.control_mode))
    }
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
    SyncAccount {
        storage: AccountStorage,
    },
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceResponse {
    pub version: u32,
    pub ok: bool,
    pub error: Option<String>,
    pub snapshot: Option<HostServiceSnapshot>,
}

impl Default for ServiceResponse {
    fn default() -> Self {
        Self {
            version: PROTOCOL_VERSION,
            ok: false,
            error: None,
            snapshot: None,
        }
    }
}

impl ServiceResponse {
    pub fn ok_snapshot(snapshot: HostServiceSnapshot) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            ok: true,
            error: None,
            snapshot: Some(snapshot),
        }
    }

    pub fn ok_empty() -> Self {
        Self {
            version: PROTOCOL_VERSION,
            ok: true,
            error: None,
            snapshot: None,
        }
    }

    pub fn err(msg: impl Into<String>, snapshot: Option<HostServiceSnapshot>) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            ok: false,
            error: Some(msg.into()),
            snapshot,
        }
    }
}

pub const SERVICE_ACCOUNT_SYNC_COOLDOWN: Duration = Duration::from_secs(30);

fn normalize_server_url_for_sync(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

pub fn account_sync_fingerprint(storage: &AccountStorage) -> String {
    let server = normalize_server_url_for_sync(&storage.server_url);
    match storage.session.as_ref() {
        Some(session) => format!("{server}|{}|{}", session.user.username, session.token),
        None => format!("{server}|signed_out"),
    }
}

pub fn load_existing_account_storage(path: &Path) -> Option<AccountStorage> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn apply_synced_account_storage(
    existing: Option<&AccountStorage>,
    mut incoming: AccountStorage,
) -> AccountStorage {
    if let Some(existing) = existing {
        if !existing.device_id.trim().is_empty() {
            incoming.device_id = existing.device_id.clone();
        }
        if incoming.server_url.trim().is_empty() && !existing.server_url.trim().is_empty() {
            incoming.server_url = existing.server_url.clone();
        }
    }
    if incoming.device_id.trim().is_empty() {
        incoming.device_id = AccountStorage::generate_device_id()
            .unwrap_or_else(|_| format!("desktop-{}", std::process::id()));
    }
    if incoming.server_url.trim().is_empty() {
        incoming.server_url = DEFAULT_SERVER_URL.to_owned();
    }
    incoming
}

pub fn merge_migrated_account_storage(
    existing: Option<&AccountStorage>,
    user: &AccountStorage,
) -> Option<AccountStorage> {
    let Some(target) = existing else {
        return Some(user.clone());
    };
    let user_session = user.session.as_ref()?;
    let needs_update = target.session.is_none()
        || normalize_server_url_for_sync(&target.server_url)
            != normalize_server_url_for_sync(&user.server_url)
        || target
            .session
            .as_ref()
            .is_none_or(|s| s.token != user_session.token);
    if needs_update {
        Some(apply_synced_account_storage(Some(target), user.clone()))
    } else {
        None
    }
}

pub fn service_needs_account_sync(
    snapshot: &HostServiceSnapshot,
    gui_storage: &AccountStorage,
) -> bool {
    let Some(session) = gui_storage.session.as_ref() else {
        return false;
    };
    if !snapshot.account_logged_in {
        return true;
    }
    if snapshot.account_user.as_deref() != Some(session.user.username.as_str()) {
        return true;
    }
    let gui_server = normalize_server_url_for_sync(&gui_storage.server_url);
    let svc_server = snapshot
        .account_server
        .as_deref()
        .map(normalize_server_url_for_sync)
        .unwrap_or("");
    !gui_server.is_empty() && svc_server != gui_server
}

pub fn encode_json_line<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut raw = serde_json::to_vec(value).context("serialize IPC JSON frame")?;
    if raw.len() + 1 > MAX_IPC_LINE_BYTES {
        bail!(
            "IPC frame exceeds maximum size ({} > {})",
            raw.len() + 1,
            MAX_IPC_LINE_BYTES
        );
    }
    raw.push(b'\n');
    Ok(raw)
}

pub fn decode_request_line(line: &str) -> Result<ServiceRequestEnvelope> {
    if line.len() > MAX_IPC_LINE_BYTES {
        bail!("IPC request frame exceeds {MAX_IPC_LINE_BYTES} bytes");
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        bail!("Empty IPC request frame");
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).context("Malformed JSON in IPC request")?;
    let envelope: ServiceRequestEnvelope = if value.get("request").is_some() {
        serde_json::from_value(value).context("Invalid IPC request envelope")?
    } else {
        let request: ServiceRequest =
            serde_json::from_value(value).context("Invalid IPC request payload")?;
        ServiceRequestEnvelope {
            version: PROTOCOL_VERSION,
            request,
        }
    };
    if envelope.version > PROTOCOL_VERSION {
        bail!(
            "Unsupported IPC protocol version {} (server supports <= {})",
            envelope.version,
            PROTOCOL_VERSION
        );
    }
    Ok(envelope)
}

pub fn decode_response_line(line: &str) -> Result<ServiceResponse> {
    if line.len() > MAX_IPC_LINE_BYTES {
        bail!("IPC response frame exceeds {MAX_IPC_LINE_BYTES} bytes");
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        bail!("Empty IPC response frame");
    }
    serde_json::from_str(trimmed).context("Malformed JSON in IPC response")
}

fn read_bounded_line<R: Read>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "IPC frame exceeded maximum length",
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let len = available.len();
        if buf.len() + len > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "IPC frame exceeded maximum length",
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    let text = String::from_utf8(buf)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    Ok(Some(text))
}

/// Pure peer UID authorization predicate shared across Unix platforms and tests.
pub fn peer_uid_allowed(peer_uid: u32, server_uid: u32, extra_allowed_uid: Option<u32>) -> bool {
    if peer_uid == server_uid || peer_uid == 0 {
        return true;
    }
    server_uid == 0 && extra_allowed_uid == Some(peer_uid)
}

/// Pure client-side trust predicate: only trust a service running as our own user or root.
pub fn server_uid_trusted(server_uid: u32, client_uid: u32) -> bool {
    server_uid == client_uid || server_uid == 0
}

fn is_forbidden_windows_sid(sid: &str) -> bool {
    let upper = sid.trim().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "" | "WD" | "AN" | "BG" | "S-1-1-0" | "S-1-5-7" | "S-1-5-32-546"
    ) || !upper.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Builds a restrictive Windows SDDL string for the host Named Pipe DACL.
///
/// Always grants access to `LocalSystem` (`SY`) and `BUILTIN\Administrators` (`BA`),
/// plus the authenticated owner SID (or interactive console user `IU` when running as
/// `LocalSystem` without a specific owner SID). Never permits `WD` (Everyone) or `AN`.
pub fn build_windows_pipe_sddl(owner_sid: Option<&str>, extra_sids: &[String]) -> String {
    let mut sddl = String::from("D:P(A;;GA;;;SY)(A;;GA;;;BA)");
    let mut added: Vec<String> = vec!["SY".to_owned(), "BA".to_owned(), "S-1-5-18".to_owned()];

    let mut has_non_system_principal = false;
    if let Some(raw_owner) = owner_sid.map(str::trim)
        && !is_forbidden_windows_sid(raw_owner)
    {
        let upper = raw_owner.to_ascii_uppercase();
        if !added.contains(&upper) {
            sddl.push_str(&format!("(A;;GA;;;{raw_owner})"));
            added.push(upper);
            has_non_system_principal = true;
        }
    }

    for raw in extra_sids {
        let trimmed = raw.trim();
        if is_forbidden_windows_sid(trimmed) {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        if !added.contains(&upper) {
            sddl.push_str(&format!("(A;;GA;;;{trimmed})"));
            added.push(upper);
            has_non_system_principal = true;
        }
    }

    if !has_non_system_principal {
        // When hosted by LocalSystem (e.g. Session 0 / lock-screen worker) without a
        // concrete user SID, permit only locally authenticated Interactive console users
        // (`IU` / S-1-5-4), never remote network users or Everyone (`WD`).
        sddl.push_str("(A;;GRGW;;;IU)");
    }

    sddl
}

#[cfg(unix)]
unsafe extern "C" {
    fn geteuid() -> u32;
}

pub fn current_effective_uid() -> u32 {
    #[cfg(unix)]
    {
        unsafe { geteuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

pub trait HostServiceHandler: Send + Sync + 'static {
    fn handle(&self, req: ServiceRequest) -> ServiceResponse;
}

impl<F> HostServiceHandler for F
where
    F: Fn(ServiceRequest) -> ServiceResponse + Send + Sync + 'static,
{
    fn handle(&self, req: ServiceRequest) -> ServiceResponse {
        (self)(req)
    }
}

#[derive(Clone, Default)]
pub struct IpcServerOptions {
    pub socket_mode: Option<u32>,
    pub allowed_uid_provider: Option<Arc<dyn Fn() -> Option<u32> + Send + Sync>>,
    pub windows_extra_sids: Vec<String>,
}

pub struct HostServiceServer {
    endpoint: IpcEndpoint,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl HostServiceServer {
    pub fn start(endpoint: IpcEndpoint, handler: Arc<dyn HostServiceHandler>) -> Result<Self> {
        Self::start_with_options(endpoint, IpcServerOptions::default(), handler)
    }

    pub fn start_with_options(
        endpoint: IpcEndpoint,
        options: IpcServerOptions,
        handler: Arc<dyn HostServiceHandler>,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let accept_thread = match &endpoint {
            IpcEndpoint::UnixSocket(path) => {
                #[cfg(unix)]
                {
                    unix_ipc::start_server(path, options, handler, stop.clone())?
                }
                #[cfg(not(unix))]
                {
                    let _ = (path, options, handler);
                    bail!("Unix domain socket IPC is not supported on this platform");
                }
            }
            IpcEndpoint::WindowsNamedPipe(pipe_name) => {
                #[cfg(windows)]
                {
                    windows_ipc::start_server(pipe_name, options, handler, stop.clone())?
                }
                #[cfg(not(windows))]
                {
                    let _ = (pipe_name, options, handler);
                    bail!("Windows named pipe IPC is not supported on this platform");
                }
            }
        };
        Ok(Self {
            endpoint,
            stop,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HostServiceServer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

#[derive(Clone, Debug)]
pub struct HostServiceClient {
    endpoint: IpcEndpoint,
    connect_timeout: Duration,
    io_timeout: Duration,
}

impl HostServiceClient {
    pub fn new(endpoint: IpcEndpoint) -> Self {
        Self {
            endpoint,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
        }
    }

    pub fn with_timeouts(
        endpoint: IpcEndpoint,
        connect_timeout: Duration,
        io_timeout: Duration,
    ) -> Self {
        Self {
            endpoint,
            connect_timeout,
            io_timeout,
        }
    }

    pub fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    pub fn connect_available() -> Option<(Self, HostServiceSnapshot)> {
        for endpoint in candidate_ipc_endpoints() {
            let client = Self::new(endpoint);
            if let Some(snapshot) = client.try_get_snapshot() {
                return Some((client, snapshot));
            }
        }
        None
    }

    pub fn try_get_snapshot(&self) -> Option<HostServiceSnapshot> {
        self.get_snapshot().ok()
    }

    pub fn request(&self, req: ServiceRequest) -> Result<ServiceResponse> {
        let envelope = ServiceRequestEnvelope {
            version: PROTOCOL_VERSION,
            request: req,
        };
        let payload = encode_json_line(&envelope)?;
        let raw_response = match &self.endpoint {
            IpcEndpoint::UnixSocket(path) => {
                #[cfg(unix)]
                {
                    unix_ipc::send_request(path, &payload, self.connect_timeout, self.io_timeout)?
                }
                #[cfg(not(unix))]
                {
                    let _ = (path, payload);
                    bail!("Unix domain socket IPC is not supported on this platform");
                }
            }
            IpcEndpoint::WindowsNamedPipe(pipe_name) => {
                #[cfg(windows)]
                {
                    windows_ipc::send_request(
                        pipe_name,
                        &payload,
                        self.connect_timeout,
                        self.io_timeout,
                    )?
                }
                #[cfg(not(windows))]
                {
                    let _ = (pipe_name, payload);
                    bail!("Windows named pipe IPC is not supported on this platform");
                }
            }
        };
        decode_response_line(&raw_response)
    }

    fn expect_snapshot(&self, req: ServiceRequest) -> Result<HostServiceSnapshot> {
        let resp = self.request(req)?;
        if !resp.ok {
            let msg = resp
                .error
                .unwrap_or_else(|| "Host service command failed".to_owned());
            bail!("{msg}");
        }
        resp.snapshot
            .ok_or_else(|| anyhow!("Host service response did not include a snapshot"))
    }

    pub fn get_snapshot(&self) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::GetSnapshot)
    }

    pub fn start_share(&self, config: Option<ServiceConfig>) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::StartShare { config })
    }

    pub fn stop_share(&self) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::StopShare)
    }

    pub fn rotate_pairing_code(&self) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::RotatePairingCode)
    }

    pub fn set_control_mode(&self, mode: HostControlMode) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::SetControlMode {
            mode: control_mode_str(mode).to_owned(),
        })
    }

    pub fn set_privacy_screen(&self, enabled: bool) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::SetPrivacyScreen { enabled })
    }

    pub fn disconnect_peer(&self, address: Option<String>) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::DisconnectPeer { address })
    }

    pub fn update_config(
        &self,
        config: ServiceConfig,
        restart_if_sharing: bool,
    ) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::UpdateConfig {
            config,
            restart_if_sharing,
        })
    }

    pub fn reload_account(&self) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::ReloadAccount)
    }

    pub fn sync_account(&self, storage: AccountStorage) -> Result<HostServiceSnapshot> {
        match self.expect_snapshot(ServiceRequest::SyncAccount { storage }) {
            Ok(snapshot) => Ok(snapshot),
            Err(err) if err.to_string().contains("Invalid IPC request") => self.reload_account(),
            Err(err) => Err(err),
        }
    }

    pub fn respond_approval(
        &self,
        request_id: String,
        approved: bool,
        view_only: bool,
    ) -> Result<HostServiceSnapshot> {
        self.expect_snapshot(ServiceRequest::RespondApproval {
            request_id,
            approved,
            view_only,
        })
    }

    pub fn shutdown(&self) -> Result<()> {
        let resp = self.request(ServiceRequest::Shutdown)?;
        if !resp.ok {
            bail!(
                "{}",
                resp.error
                    .unwrap_or_else(|| "Host service shutdown failed".to_owned())
            );
        }
        Ok(())
    }
}

#[cfg(unix)]
mod unix_ipc {
    use std::{
        fs,
        io::{BufReader, Write},
        os::unix::{
            fs::PermissionsExt,
            io::AsRawFd,
            net::{UnixListener, UnixStream},
        },
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result, bail};

    use super::{
        HostServiceHandler, IpcServerOptions, MAX_IPC_LINE_BYTES, ServiceResponse,
        current_effective_uid, decode_request_line, encode_json_line, peer_uid_allowed,
        read_bounded_line, server_uid_trusted,
    };

    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        fn getpeereid(fd: i32, euid: *mut u32, egid: *mut u32) -> i32;
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    struct LinuxUCred {
        pid: i32,
        uid: u32,
        gid: u32,
    }

    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        fn getsockopt(
            sockfd: i32,
            level: i32,
            optname: i32,
            optval: *mut std::ffi::c_void,
            optlen: *mut u32,
        ) -> i32;
    }

    pub(super) fn query_peer_uid(stream: &UnixStream) -> Result<u32> {
        let fd = stream.as_raw_fd();
        #[cfg(target_os = "macos")]
        {
            let mut euid: u32 = u32::MAX;
            let mut egid: u32 = u32::MAX;
            let rc = unsafe { getpeereid(fd, &mut euid, &mut egid) };
            if rc != 0 {
                return Err(std::io::Error::last_os_error()).context("getpeereid failed");
            }
            Ok(euid)
        }
        #[cfg(target_os = "linux")]
        {
            // SOL_SOCKET = 1, SO_PEERCRED = 17 on Linux.
            const SOL_SOCKET: i32 = 1;
            const SO_PEERCRED: i32 = 17;
            let mut cred = LinuxUCred {
                pid: 0,
                uid: u32::MAX,
                gid: u32::MAX,
            };
            let mut len = std::mem::size_of::<LinuxUCred>() as u32;
            let rc = unsafe {
                getsockopt(
                    fd,
                    SOL_SOCKET,
                    SO_PEERCRED,
                    (&mut cred as *mut LinuxUCred).cast(),
                    &mut len,
                )
            };
            if rc != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("getsockopt(SO_PEERCRED) failed");
            }
            Ok(cred.uid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = fd;
            Ok(current_effective_uid())
        }
    }

    pub(super) fn start_server(
        path: &Path,
        options: IpcServerOptions,
        handler: Arc<dyn HostServiceHandler>,
        stop: Arc<AtomicBool>,
    ) -> Result<JoinHandle<()>> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("Could not create IPC directory {}", parent.display()))?;
        }
        let _ = fs::remove_file(path);
        let listener = UnixListener::bind(path)
            .with_context(|| format!("Could not bind host IPC socket {}", path.display()))?;
        let server_uid = current_effective_uid();
        let mode = options.socket_mode.unwrap_or_else(|| {
            if server_uid == 0 && options.allowed_uid_provider.is_some() {
                0o666
            } else {
                0o600
            }
        });
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        listener
            .set_nonblocking(true)
            .context("set IPC listener nonblocking")?;

        let cleanup_path = path.to_path_buf();
        let handle = thread::Builder::new()
            .name("host-ipc-accept".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let handler = handler.clone();
                            let allowed_provider = options.allowed_uid_provider.clone();
                            let _ = thread::Builder::new().name("host-ipc-conn".into()).spawn(
                                move || {
                                    handle_connection(
                                        stream,
                                        server_uid,
                                        allowed_provider.as_deref(),
                                        handler.as_ref(),
                                    );
                                },
                            );
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                let _ = fs::remove_file(&cleanup_path);
            })
            .context("spawn host IPC accept thread")?;
        Ok(handle)
    }

    fn handle_connection(
        mut stream: UnixStream,
        server_uid: u32,
        allowed_uid_provider: Option<&(dyn Fn() -> Option<u32> + Send + Sync)>,
        handler: &dyn HostServiceHandler,
    ) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let peer_uid = match query_peer_uid(&stream) {
            Ok(uid) => uid,
            Err(err) => {
                let resp = ServiceResponse::err(format!("Peer verification failed: {err:#}"), None);
                if let Ok(bytes) = encode_json_line(&resp) {
                    let _ = stream.write_all(&bytes);
                    let _ = stream.flush();
                }
                return;
            }
        };
        let extra_uid = allowed_uid_provider.and_then(|provider| provider());
        if !peer_uid_allowed(peer_uid, server_uid, extra_uid) {
            let resp =
                ServiceResponse::err(format!("Unauthorized IPC client uid {peer_uid}"), None);
            if let Ok(bytes) = encode_json_line(&resp) {
                let _ = stream.write_all(&bytes);
                let _ = stream.flush();
            }
            return;
        }

        let Ok(read_stream) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(read_stream);
        let line = match read_bounded_line(&mut reader, MAX_IPC_LINE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => return,
            Err(err) => {
                let resp = ServiceResponse::err(format!("Invalid IPC frame: {err}"), None);
                if let Ok(bytes) = encode_json_line(&resp) {
                    let _ = stream.write_all(&bytes);
                    let _ = stream.flush();
                }
                return;
            }
        };

        let response = match decode_request_line(&line) {
            Ok(envelope) => handler.handle(envelope.request),
            Err(err) => ServiceResponse::err(format!("{err:#}"), None),
        };
        if let Ok(bytes) = encode_json_line(&response) {
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }
    }

    pub(super) fn send_request(
        path: &Path,
        payload: &[u8],
        connect_timeout: Duration,
        io_timeout: Duration,
    ) -> Result<String> {
        let deadline = Instant::now() + connect_timeout;
        let mut stream = loop {
            match UnixStream::connect(path) {
                Ok(stream) => break stream,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("Could not connect to host IPC socket {}", path.display())
                    });
                }
            }
        };

        stream
            .set_nonblocking(false)
            .context("configure IPC client blocking mode")?;
        stream
            .set_read_timeout(Some(io_timeout))
            .context("set IPC client read timeout")?;
        stream
            .set_write_timeout(Some(io_timeout))
            .context("set IPC client write timeout")?;

        let server_uid = query_peer_uid(&stream)?;
        let client_uid = current_effective_uid();
        if !server_uid_trusted(server_uid, client_uid) {
            bail!("Refusing untrusted host IPC server uid {server_uid} (client uid {client_uid})");
        }

        stream.write_all(payload).context("write IPC request")?;
        stream.flush().context("flush IPC request")?;

        let mut reader = BufReader::new(stream);
        let line = read_bounded_line(&mut reader, MAX_IPC_LINE_BYTES)
            .context("read IPC response")?
            .ok_or_else(|| anyhow::anyhow!("Host IPC server closed connection without response"))?;
        Ok(line)
    }
}

#[cfg(windows)]
mod windows_ipc {
    use std::{
        ffi::OsStr,
        os::windows::ffi::OsStrExt,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result, anyhow, bail};
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_BUSY,
                ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
                INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
            },
            Security::{
                Authorization::{
                    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                    SDDL_REVISION_1,
                },
                GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
                TOKEN_USER, TokenUser,
            },
            Storage::FileSystem::{
                CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
                FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
            },
            System::{
                IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
                Pipes::{
                    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
                    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
                    PIPE_WAIT, WaitNamedPipeW,
                },
                Threading::{
                    CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent,
                    WaitForSingleObject,
                },
            },
        },
        core::{BOOL, PCWSTR, PWSTR},
    };

    use super::{
        HostServiceHandler, IpcServerOptions, MAX_IPC_LINE_BYTES, ServiceResponse,
        build_windows_pipe_sddl, decode_request_line, encode_json_line,
    };

    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    unsafe impl Send for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    fn wide_null(raw: &str) -> Vec<u16> {
        OsStr::new(raw)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn current_process_user_sid() -> Option<String> {
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return None;
            }
            let _token_guard = OwnedHandle(token);
            let mut needed = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
            if needed == 0 {
                return None;
            }
            let mut buf = vec![0u8; needed as usize];
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
            .ok()?;
            let token_user = &*(buf.as_ptr().cast::<TOKEN_USER>());
            let mut sid_pwstr = PWSTR::null();
            ConvertSidToStringSidW(token_user.User.Sid, &mut sid_pwstr).ok()?;
            if sid_pwstr.is_null() {
                return None;
            }
            let sid = sid_pwstr.to_string().ok();
            let _ = LocalFree(Some(HLOCAL(sid_pwstr.0.cast())));
            sid
        }
    }

    fn create_secure_pipe_instance(
        pipe_name_w: &[u16],
        sddl_w: &[u16],
        first_instance: bool,
    ) -> Result<OwnedHandle> {
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl_w.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .context("ConvertStringSecurityDescriptorToSecurityDescriptorW failed")?;

            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: BOOL(0),
            };
            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if first_instance {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let handle = CreateNamedPipeW(
                PCWSTR(pipe_name_w.as_ptr()),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                65_536,
                65_536,
                250,
                Some(&sa),
            );
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
                return Err(std::io::Error::last_os_error()).context("CreateNamedPipeW failed");
            }
            Ok(OwnedHandle(handle))
        }
    }

    unsafe fn cancel_overlapped_and_wait(handle: HANDLE, overlapped: &OVERLAPPED) {
        let _ = unsafe { CancelIoEx(handle, Some(overlapped)) };
        let mut transferred = 0u32;
        let _ = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, true) };
    }

    fn write_all_overlapped(handle: HANDLE, data: &[u8], timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let event = OwnedHandle(unsafe {
            CreateEventW(None, true, false, PCWSTR::null()).context("CreateEventW failed")?
        });
        let mut offset = 0usize;
        while offset < data.len() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("Timed out writing to Windows named pipe");
            }
            unsafe {
                let _ = ResetEvent(event.0);
            }
            let mut overlapped = OVERLAPPED {
                hEvent: event.0,
                ..Default::default()
            };
            let mut written = 0u32;
            let write_res = unsafe {
                WriteFile(
                    handle,
                    Some(&data[offset..]),
                    Some(&mut written),
                    Some(&mut overlapped),
                )
            };
            match write_res {
                Ok(()) => {
                    offset += written as usize;
                }
                Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                    let wait_ms = remaining.as_millis().min(u32::MAX as u128) as u32;
                    let wait = unsafe { WaitForSingleObject(event.0, wait_ms) };
                    if wait != WAIT_OBJECT_0 {
                        unsafe { cancel_overlapped_and_wait(handle, &overlapped) };
                        bail!("Timed out waiting for named pipe write");
                    }
                    let mut transferred = 0u32;
                    unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, false) }
                        .context("GetOverlappedResult(write) failed")?;
                    if transferred == 0 {
                        bail!("Named pipe closed during write");
                    }
                    offset += transferred as usize;
                }
                Err(err) => return Err(err).context("WriteFile on named pipe failed"),
            }
        }
        Ok(())
    }

    fn read_line_overlapped(handle: HANDLE, timeout: Duration) -> Result<Option<String>> {
        let deadline = Instant::now() + timeout;
        let event = OwnedHandle(unsafe {
            CreateEventW(None, true, false, PCWSTR::null()).context("CreateEventW failed")?
        });
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("Timed out reading from Windows named pipe");
            }
            unsafe {
                let _ = ResetEvent(event.0);
            }
            let mut overlapped = OVERLAPPED {
                hEvent: event.0,
                ..Default::default()
            };
            let mut read = 0u32;
            let read_res = unsafe {
                ReadFile(
                    handle,
                    Some(&mut chunk),
                    Some(&mut read),
                    Some(&mut overlapped),
                )
            };
            let got = match read_res {
                Ok(()) => read as usize,
                Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => read as usize,
                Err(err) if err.code() == ERROR_BROKEN_PIPE.to_hresult() => 0,
                Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                    let wait_ms = remaining.as_millis().min(u32::MAX as u128) as u32;
                    let wait = unsafe { WaitForSingleObject(event.0, wait_ms) };
                    if wait != WAIT_OBJECT_0 {
                        unsafe { cancel_overlapped_and_wait(handle, &overlapped) };
                        bail!("Timed out waiting for named pipe read");
                    }
                    let mut transferred = 0u32;
                    match unsafe {
                        GetOverlappedResult(handle, &overlapped, &mut transferred, false)
                    } {
                        Ok(()) => transferred as usize,
                        Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => {
                            transferred as usize
                        }
                        Err(err) if err.code() == ERROR_BROKEN_PIPE.to_hresult() => 0,
                        Err(err) => return Err(err).context("GetOverlappedResult(read) failed"),
                    }
                }
                Err(err) => return Err(err).context("ReadFile on named pipe failed"),
            };
            if got == 0 {
                if buf.is_empty() {
                    return Ok(None);
                }
                break;
            }
            if buf.len() + got > MAX_IPC_LINE_BYTES {
                bail!("IPC frame exceeded maximum length");
            }
            if let Some(pos) = chunk[..got].iter().position(|&b| b == b'\n') {
                buf.extend_from_slice(&chunk[..=pos]);
                break;
            }
            buf.extend_from_slice(&chunk[..got]);
        }
        let text = String::from_utf8(buf).context("IPC frame is not valid UTF-8")?;
        Ok(Some(text))
    }

    pub(super) fn start_server(
        pipe_name: &str,
        options: IpcServerOptions,
        handler: Arc<dyn HostServiceHandler>,
        stop: Arc<AtomicBool>,
    ) -> Result<JoinHandle<()>> {
        let owner_sid = current_process_user_sid();
        let sddl = build_windows_pipe_sddl(owner_sid.as_deref(), &options.windows_extra_sids);
        let pipe_name_w = wide_null(pipe_name);
        let sddl_w = wide_null(&sddl);

        // Enforce FILE_FLAG_FIRST_PIPE_INSTANCE on initial creation to prevent pipe squatting.
        let initial_pipe = create_secure_pipe_instance(&pipe_name_w, &sddl_w, true)?;

        let handle = thread::Builder::new()
            .name("host-ipc-pipe".into())
            .spawn(move || {
                let mut current_pipe = Some(initial_pipe);
                while !stop.load(Ordering::Acquire) {
                    let pipe = match current_pipe.take() {
                        Some(pipe) => pipe,
                        None => match create_secure_pipe_instance(&pipe_name_w, &sddl_w, false) {
                            Ok(pipe) => pipe,
                            Err(_) => {
                                thread::sleep(Duration::from_millis(50));
                                continue;
                            }
                        },
                    };
                    let Ok(event_handle) =
                        (unsafe { CreateEventW(None, true, false, PCWSTR::null()) })
                    else {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    };
                    let _event_guard = OwnedHandle(event_handle);
                    let mut overlapped = OVERLAPPED {
                        hEvent: event_handle,
                        ..Default::default()
                    };

                    let connected = match unsafe { ConnectNamedPipe(pipe.0, Some(&mut overlapped)) }
                    {
                        Ok(()) => true,
                        Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
                        Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => loop {
                            if stop.load(Ordering::Acquire) {
                                unsafe { cancel_overlapped_and_wait(pipe.0, &overlapped) };
                                break false;
                            }
                            let wait = unsafe { WaitForSingleObject(event_handle, 50) };
                            if wait == WAIT_OBJECT_0 {
                                let mut transferred = 0u32;
                                break unsafe {
                                    GetOverlappedResult(
                                        pipe.0,
                                        &overlapped,
                                        &mut transferred,
                                        false,
                                    )
                                }
                                .is_ok();
                            }
                            if wait != WAIT_TIMEOUT {
                                unsafe { cancel_overlapped_and_wait(pipe.0, &overlapped) };
                                break false;
                            }
                        },
                        Err(_) => false,
                    };

                    if connected {
                        let handler = handler.clone();
                        let _ =
                            thread::Builder::new()
                                .name("host-ipc-conn".into())
                                .spawn(move || {
                                    let pipe = pipe;
                                    handle_pipe_connection(pipe.raw(), handler.as_ref());
                                    unsafe {
                                        let _ = FlushFileBuffers(pipe.raw());
                                        let _ = DisconnectNamedPipe(pipe.raw());
                                    }
                                });
                    }
                }
            })
            .context("spawn Windows named pipe accept thread")?;
        Ok(handle)
    }

    fn handle_pipe_connection(pipe: HANDLE, handler: &dyn HostServiceHandler) {
        let line = match read_line_overlapped(pipe, Duration::from_secs(5)) {
            Ok(Some(line)) => line,
            Ok(None) => return,
            Err(err) => {
                let resp = ServiceResponse::err(format!("Invalid IPC frame: {err:#}"), None);
                if let Ok(bytes) = encode_json_line(&resp) {
                    let _ = write_all_overlapped(pipe, &bytes, Duration::from_secs(2));
                }
                return;
            }
        };
        let response = match decode_request_line(&line) {
            Ok(envelope) => handler.handle(envelope.request),
            Err(err) => ServiceResponse::err(format!("{err:#}"), None),
        };
        if let Ok(bytes) = encode_json_line(&response) {
            let _ = write_all_overlapped(pipe, &bytes, Duration::from_secs(5));
        }
    }

    pub(super) fn send_request(
        pipe_name: &str,
        payload: &[u8],
        connect_timeout: Duration,
        io_timeout: Duration,
    ) -> Result<String> {
        let pipe_name_w = wide_null(pipe_name);
        let deadline = Instant::now() + connect_timeout;
        let handle = loop {
            let res = unsafe {
                CreateFileW(
                    PCWSTR(pipe_name_w.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
            };
            match res {
                Ok(h) => break OwnedHandle(h),
                Err(err) if err.code() == ERROR_PIPE_BUSY.to_hresult() => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        bail!("Timed out waiting for busy host IPC pipe {pipe_name}");
                    }
                    let wait_ms = remaining.as_millis().clamp(1, u32::MAX as u128) as u32;
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(pipe_name_w.as_ptr()), wait_ms) };
                }
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("Could not connect to host IPC pipe {pipe_name}")
                    });
                }
            }
        };

        write_all_overlapped(handle.0, payload, io_timeout)?;
        let line = read_line_overlapped(handle.0, io_timeout)?
            .ok_or_else(|| anyhow!("Host IPC pipe closed without response"))?;
        Ok(line)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::io::Write;
    use std::{io::BufReader, path::PathBuf};
    #[cfg(any(unix, windows))]
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::{
        APPROVAL_DENIED_REASON, APPROVAL_TIMEOUT_REASON, APPROVAL_VIEW_ONLY_REASON,
        DEFAULT_LINUX_SYSTEM_IPC_SOCKET, DEFAULT_MACOS_DAEMON_IPC_SOCKET, DEFAULT_WINDOWS_IPC_PIPE,
        IpcEndpoint, PROTOCOL_VERSION, PendingApprovalRegistry, ServiceConfig, ServiceRequest,
        ServiceRequestEnvelope, build_windows_pipe_sddl, decode_request_line, decode_response_line,
        encode_json_line, peer_uid_allowed, read_bounded_line, resolve_user_ipc_endpoint_from,
        server_uid_trusted,
    };
    #[cfg(any(unix, windows))]
    use super::{
        HostServiceClient, HostServiceServer, HostServiceSnapshot, IpcServerOptions,
        PeerSessionInfo, ServiceResponse,
    };
    #[cfg(any(unix, windows))]
    use crate::sharing::HostControlMode;

    #[test]
    fn ipc_protocol_roundtrips_and_handles_forward_compat_and_malformed_input() {
        let req = ServiceRequestEnvelope {
            version: PROTOCOL_VERSION,
            request: ServiceRequest::UpdateConfig {
                config: ServiceConfig {
                    bind: Some("100.64.0.13:47821".to_owned()),
                    display: Some("virtual".to_owned()),
                    view_only: true,
                    control_mode: Some("single".to_owned()),
                    privacy_screen: true,
                    account_server: Some("http://127.0.0.1:8787".to_owned()),
                    invite_file: None,
                    config_dir: Some("/tmp/remoters".to_owned()),
                },
                restart_if_sharing: true,
            },
        };
        let encoded = encode_json_line(&req).unwrap();
        assert!(encoded.ends_with(b"\n"));
        let decoded = decode_request_line(std::str::from_utf8(&encoded).unwrap()).unwrap();
        assert_eq!(decoded, req);

        // Bare request without envelope wrapper stays supported.
        let bare = decode_request_line(r#"{"type":"get_snapshot"}"#).unwrap();
        assert_eq!(bare.version, PROTOCOL_VERSION);
        assert_eq!(bare.request, ServiceRequest::GetSnapshot);

        // Forward-compatible unknown fields on snapshot and response are ignored.
        let future_resp = r#"{"version":1,"ok":true,"future_field":123,"snapshot":{"running":true,"sharing":true,"viewer_count":2,"extra_metric":"ok"}}"#;
        let parsed = decode_response_line(future_resp).unwrap();
        assert!(parsed.ok);
        let snap = parsed.snapshot.unwrap();
        assert!(snap.running);
        assert!(snap.sharing);
        assert_eq!(snap.viewer_count, 2);

        // Unsupported future major version is rejected cleanly.
        let err =
            decode_request_line(r#"{"version":99,"request":{"type":"get_snapshot"}}"#).unwrap_err();
        assert!(err.to_string().contains("Unsupported IPC protocol version"));

        // Malformed JSON and empty lines are rejected.
        assert!(decode_request_line("").is_err());
        assert!(decode_request_line("{not-json").is_err());
        assert!(decode_response_line("{broken").is_err());

        // Bounded line reader rejects oversized frames without OOM.
        let huge = format!("{}\n", "a".repeat(256));
        let mut reader = BufReader::new(huge.as_bytes());
        assert!(read_bounded_line(&mut reader, 64).is_err());
    }

    #[test]
    fn endpoint_resolution_and_uid_and_windows_sddl_policies_are_strict() {
        assert_eq!(
            IpcEndpoint::parse(DEFAULT_MACOS_DAEMON_IPC_SOCKET).unwrap(),
            IpcEndpoint::UnixSocket(PathBuf::from(DEFAULT_MACOS_DAEMON_IPC_SOCKET))
        );
        assert_eq!(
            IpcEndpoint::parse(DEFAULT_LINUX_SYSTEM_IPC_SOCKET).unwrap(),
            IpcEndpoint::UnixSocket(PathBuf::from(DEFAULT_LINUX_SYSTEM_IPC_SOCKET))
        );
        assert_eq!(
            IpcEndpoint::parse(DEFAULT_WINDOWS_IPC_PIPE).unwrap(),
            IpcEndpoint::WindowsNamedPipe(DEFAULT_WINDOWS_IPC_PIPE.to_owned())
        );
        assert_eq!(
            IpcEndpoint::parse("//./pipe/remoters-service").unwrap(),
            IpcEndpoint::WindowsNamedPipe(DEFAULT_WINDOWS_IPC_PIPE.to_owned())
        );
        assert!(IpcEndpoint::parse("").is_err());
        assert!(IpcEndpoint::parse(r"\\.\pipe\").is_err());

        assert_eq!(
            resolve_user_ipc_endpoint_from(Some("/run/user/1000"), 1000, true, false),
            IpcEndpoint::UnixSocket(PathBuf::from("/run/user/1000/remoters-service.sock"))
        );
        assert_eq!(
            resolve_user_ipc_endpoint_from(None, 501, false, false),
            IpcEndpoint::UnixSocket(PathBuf::from("/tmp/remoters-service-501.sock"))
        );
        assert_eq!(
            resolve_user_ipc_endpoint_from(None, 0, false, true),
            IpcEndpoint::WindowsNamedPipe(DEFAULT_WINDOWS_IPC_PIPE.to_owned())
        );

        // Peer UID rules: own UID and root allowed; random other user rejected unless root daemon authorizes console UID.
        assert!(peer_uid_allowed(501, 501, None));
        assert!(peer_uid_allowed(0, 501, None));
        assert!(!peer_uid_allowed(502, 501, None));
        assert!(peer_uid_allowed(501, 0, Some(501)));
        assert!(!peer_uid_allowed(502, 0, Some(501)));
        assert!(!peer_uid_allowed(502, 501, Some(502)));

        assert!(server_uid_trusted(501, 501));
        assert!(server_uid_trusted(0, 501));
        assert!(!server_uid_trusted(502, 501));

        // Windows SDDL must restrict to SY, BA, and owner/IU — never Everyone (WD) or Anonymous (AN).
        let user_sddl = build_windows_pipe_sddl(
            Some("S-1-5-21-100-200-300-1001"),
            &["WD".to_owned(), "AN".to_owned(), "S-1-1-0".to_owned()],
        );
        assert!(user_sddl.starts_with("D:P(A;;GA;;;SY)(A;;GA;;;BA)"));
        assert!(user_sddl.contains("(A;;GA;;;S-1-5-21-100-200-300-1001)"));
        assert!(!user_sddl.contains("WD"));
        assert!(!user_sddl.contains("S-1-1-0"));
        assert!(!user_sddl.contains("AN"));

        let system_sddl = build_windows_pipe_sddl(Some("S-1-5-18"), &[]);
        assert_eq!(system_sddl, "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)");
    }

    #[cfg(unix)]
    #[test]
    fn unix_ipc_server_and_client_roundtrip_and_reject_malformed_lines() {
        use std::os::unix::net::UnixStream;

        let dir = format!(
            "/tmp/remoters-ipc-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::fs::create_dir_all(&dir).unwrap();
        let sock = PathBuf::from(&dir).join("host.sock");
        let endpoint = IpcEndpoint::UnixSocket(sock.clone());
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_handler = calls.clone();
        let ep_str = endpoint.display_string();

        let server = HostServiceServer::start_with_options(
            endpoint.clone(),
            IpcServerOptions::default(),
            Arc::new(move |req: ServiceRequest| {
                calls_handler.fetch_add(1, Ordering::SeqCst);
                let mut snap = HostServiceSnapshot {
                    protocol_version: PROTOCOL_VERSION,
                    running: true,
                    sharing: !matches!(req, ServiceRequest::StopShare),
                    pairing_code: Some("ABCD1234".to_owned()),
                    bind_addr: Some("127.0.0.1:47821".to_owned()),
                    lan_addresses: vec!["127.0.0.1".to_owned()],
                    display_target: Some("Virtual".to_owned()),
                    control_mode: match &req {
                        ServiceRequest::SetControlMode { mode } => mode.clone(),
                        _ => "collaborative".to_owned(),
                    },
                    privacy_screen: matches!(
                        req,
                        ServiceRequest::SetPrivacyScreen { enabled: true }
                    ),
                    viewer_count: 1,
                    peer_addresses: vec!["127.0.0.1:50000".to_owned()],
                    peers: vec![PeerSessionInfo {
                        address: "127.0.0.1:50000".to_owned(),
                        is_controller: true,
                    }],
                    service_pid: std::process::id(),
                    ipc_endpoint: ep_str.clone(),
                    ..Default::default()
                };
                if matches!(req, ServiceRequest::RotatePairingCode) {
                    snap.pairing_code = Some("NEWCODE9".to_owned());
                }
                ServiceResponse::ok_snapshot(snap)
            }),
        )
        .unwrap();

        let client = HostServiceClient::with_timeouts(
            endpoint,
            Duration::from_millis(300),
            Duration::from_millis(500),
        );
        let snap = client.try_get_snapshot().expect("snapshot available");
        assert!(snap.running);
        assert!(snap.sharing);
        assert_eq!(snap.pairing_code.as_deref(), Some("ABCD1234"));
        assert_eq!(snap.viewer_count, 1);

        let rotated = client.rotate_pairing_code().unwrap();
        assert_eq!(rotated.pairing_code.as_deref(), Some("NEWCODE9"));

        let single = client
            .set_control_mode(HostControlMode::SingleController)
            .unwrap();
        assert_eq!(single.control_mode, "single");

        let priv_on = client.set_privacy_screen(true).unwrap();
        assert!(priv_on.privacy_screen);

        let stopped = client.stop_share().unwrap();
        assert!(!stopped.sharing);

        // Send malformed JSON directly and confirm structured error response without crashing server.
        let mut raw_stream = UnixStream::connect(&sock).unwrap();
        raw_stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        raw_stream.write_all(b"{invalid-json\n").unwrap();
        raw_stream.flush().unwrap();
        let mut reader = BufReader::new(raw_stream);
        let err_line = read_bounded_line(&mut reader, 4096).unwrap().unwrap();
        let err_resp = decode_response_line(&err_line).unwrap();
        assert!(!err_resp.ok);
        assert!(err_resp.error.is_some());

        // Server remains healthy after malformed client input.
        assert!(client.try_get_snapshot().is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 6);

        server.stop();
        assert!(!sock.exists());

        // Absent socket returns None quickly from try_get_snapshot.
        assert!(client.try_get_snapshot().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_named_pipe_ipc_server_and_client_roundtrip_and_reject_malformed_lines() {
        let pipe_name = format!(
            r"\\.\pipe\remoters-ipc-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let endpoint = IpcEndpoint::WindowsNamedPipe(pipe_name.clone());
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_handler = calls.clone();
        let ep_str = endpoint.display_string();

        let server = HostServiceServer::start_with_options(
            endpoint.clone(),
            IpcServerOptions::default(),
            Arc::new(move |req: ServiceRequest| {
                calls_handler.fetch_add(1, Ordering::SeqCst);
                let mut snap = HostServiceSnapshot {
                    protocol_version: PROTOCOL_VERSION,
                    running: true,
                    sharing: !matches!(req, ServiceRequest::StopShare),
                    pairing_code: Some("ABCD1234".to_owned()),
                    bind_addr: Some("127.0.0.1:47821".to_owned()),
                    lan_addresses: vec!["127.0.0.1".to_owned()],
                    display_target: Some("Virtual".to_owned()),
                    control_mode: match &req {
                        ServiceRequest::SetControlMode { mode } => mode.clone(),
                        _ => "collaborative".to_owned(),
                    },
                    privacy_screen: matches!(
                        req,
                        ServiceRequest::SetPrivacyScreen { enabled: true }
                    ),
                    viewer_count: 1,
                    peer_addresses: vec!["127.0.0.1:50000".to_owned()],
                    peers: vec![PeerSessionInfo {
                        address: "127.0.0.1:50000".to_owned(),
                        is_controller: true,
                    }],
                    service_pid: std::process::id(),
                    ipc_endpoint: ep_str.clone(),
                    ..Default::default()
                };
                if matches!(req, ServiceRequest::RotatePairingCode) {
                    snap.pairing_code = Some("NEWCODE9".to_owned());
                }
                ServiceResponse::ok_snapshot(snap)
            }),
        )
        .unwrap();

        // Duplicate server on same pipe name must fail due to FILE_FLAG_FIRST_PIPE_INSTANCE.
        assert!(
            HostServiceServer::start(endpoint.clone(), Arc::new(|_| ServiceResponse::ok_empty()),)
                .is_err()
        );

        let client = HostServiceClient::with_timeouts(
            endpoint,
            Duration::from_millis(500),
            Duration::from_millis(1000),
        );
        let snap = client.try_get_snapshot().expect("snapshot available");
        assert!(snap.running);
        assert!(snap.sharing);
        assert_eq!(snap.pairing_code.as_deref(), Some("ABCD1234"));
        assert_eq!(snap.viewer_count, 1);

        let rotated = client.rotate_pairing_code().unwrap();
        assert_eq!(rotated.pairing_code.as_deref(), Some("NEWCODE9"));

        let single = client
            .set_control_mode(HostControlMode::SingleController)
            .unwrap();
        assert_eq!(single.control_mode, "single");

        let priv_on = client.set_privacy_screen(true).unwrap();
        assert!(priv_on.privacy_screen);

        let stopped = client.stop_share().unwrap();
        assert!(!stopped.sharing);

        // Send malformed JSON directly over the pipe and confirm structured error response.
        let raw_err = super::windows_ipc::send_request(
            &pipe_name,
            b"{invalid-json\n",
            Duration::from_millis(500),
            Duration::from_millis(1000),
        )
        .unwrap();
        let err_resp = decode_response_line(&raw_err).unwrap();
        assert!(!err_resp.ok);
        assert!(err_resp.error.is_some());

        // Server remains healthy after malformed client input.
        assert!(client.try_get_snapshot().is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 6);

        server.stop();

        // Absent pipe returns None quickly from try_get_snapshot.
        assert!(client.try_get_snapshot().is_none());
    }

    #[test]
    fn pending_approval_registry_lifecycle_approve_downgrade_deny_and_timeout() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let registry = Arc::new(PendingApprovalRegistry::default());

        // 1. Approve full control
        let rx_ctrl = rt.block_on(async {
            registry.start_approval_oneshot(
                "req-ctrl".into(),
                "@bob".into(),
                "control".into(),
                Some("192.0.2.42".into()),
                Duration::from_secs(5),
            )
        });
        let pending = registry.pending_requests();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].request_id, "req-ctrl");
        assert_eq!(pending[0].requester, "@bob");
        assert_eq!(pending[0].access_role, "control");
        assert_eq!(pending[0].source_ip.as_deref(), Some("192.0.2.42"));
        assert!(!pending[0].requested_view_only);

        let (_, res_ctrl) = registry.respond("req-ctrl", true, false).unwrap();
        assert!(res_ctrl.approved);
        assert!(!res_ctrl.view_only);
        assert!(res_ctrl.reason.is_none());
        assert!(registry.pending_requests().is_empty());

        let outcome_ctrl = rt.block_on(rx_ctrl).unwrap();
        match outcome_ctrl {
            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                request_id,
                approved,
                reason,
            } => {
                assert_eq!(request_id, "req-ctrl");
                assert!(approved);
                assert!(reason.is_none());
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // 2. Downgrade control request to view_only
        let rx_down = rt.block_on(async {
            registry.start_approval_oneshot(
                "req-down".into(),
                "@alice".into(),
                "control".into(),
                Some("192.0.2.43".into()),
                Duration::from_secs(5),
            )
        });
        let (_, res_down) = registry.respond("req-down", true, true).unwrap();
        assert!(res_down.approved);
        assert!(res_down.view_only);
        assert_eq!(res_down.reason.as_deref(), Some(APPROVAL_VIEW_ONLY_REASON));
        let outcome_down = rt.block_on(rx_down).unwrap();
        match outcome_down {
            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                approved,
                reason,
                ..
            } => {
                assert!(approved);
                assert_eq!(reason.as_deref(), Some(APPROVAL_VIEW_ONLY_REASON));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // 3. View-only requester cannot be upgraded to control
        let rx_vo = rt.block_on(async {
            registry.start_approval_oneshot(
                "req-vo".into(),
                "Guest".into(),
                "view_only".into(),
                None,
                Duration::from_secs(5),
            )
        });
        assert!(registry.pending_requests()[0].requested_view_only);
        let (_, res_vo) = registry.respond("req-vo", true, false).unwrap();
        assert!(res_vo.approved);
        assert!(res_vo.view_only);
        let _ = rt.block_on(rx_vo).unwrap();

        // 4. Deny request
        let rx_deny = rt.block_on(async {
            registry.start_approval_oneshot(
                "req-deny".into(),
                "@mallory".into(),
                "control".into(),
                Some("198.51.100.7".into()),
                Duration::from_secs(5),
            )
        });
        let (_, res_deny) = registry.respond("req-deny", false, false).unwrap();
        assert!(!res_deny.approved);
        let outcome_deny = rt.block_on(rx_deny).unwrap();
        match outcome_deny {
            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                approved,
                reason,
                ..
            } => {
                assert!(!approved);
                assert_eq!(reason.as_deref(), Some(APPROVAL_DENIED_REASON));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // 5. Timeout fails closed with exact message and clears pending list
        let outcome_timeout = rt.block_on(async {
            let rx = registry.start_approval_oneshot(
                "req-timeout".into(),
                "@charlie".into(),
                "control".into(),
                Some("203.0.113.5".into()),
                Duration::from_millis(40),
            );
            rx.await.unwrap()
        });
        match outcome_timeout {
            crate::account_runtime::HostCommandOutcome::ApprovalDecision {
                request_id,
                approved,
                reason,
            } => {
                assert_eq!(request_id, "req-timeout");
                assert!(!approved);
                assert_eq!(reason.as_deref(), Some(APPROVAL_TIMEOUT_REASON));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(registry.pending_requests().is_empty());
        assert!(registry.respond("req-timeout", true, false).is_err());
    }

    #[test]
    fn respond_approval_ipc_json_roundtrip_and_snapshot_default() {
        let req_env = ServiceRequestEnvelope {
            version: PROTOCOL_VERSION,
            request: ServiceRequest::RespondApproval {
                request_id: "apr-123".into(),
                approved: true,
                view_only: true,
            },
        };
        let encoded = encode_json_line(&req_env).unwrap();
        let decoded = decode_request_line(std::str::from_utf8(&encoded).unwrap()).unwrap();
        assert_eq!(decoded, req_env);

        // Missing `view_only` defaults to false for wire compatibility.
        let bare = decode_request_line(
            r#"{"type":"respond_approval","request_id":"apr-456","approved":false}"#,
        )
        .unwrap();
        assert_eq!(
            bare.request,
            ServiceRequest::RespondApproval {
                request_id: "apr-456".into(),
                approved: false,
                view_only: false,
            }
        );

        // Snapshot without `pending_approvals` deserializes cleanly with empty vec.
        let legacy_snap: HostServiceSnapshot =
            serde_json::from_str(r#"{"protocol_version":1,"running":true,"sharing":true}"#)
                .unwrap();
        assert!(legacy_snap.pending_approvals.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unix_ipc_approval_request_and_respond_roundtrip() {
        let dir = format!(
            "/tmp/remoters-apr-ipc-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::fs::create_dir_all(&dir).unwrap();
        let sock = PathBuf::from(&dir).join("approval.sock");
        let endpoint = IpcEndpoint::UnixSocket(sock);

        let registry = Arc::new(PendingApprovalRegistry::default());
        let (_req, decision_rx) = registry.register(
            "req-ipc-1".into(),
            "@bob".into(),
            "control".into(),
            Some("192.0.2.42".into()),
            Duration::from_secs(28),
        );

        let handler_reg = registry.clone();
        let ep_str = endpoint.display_string();
        let server = HostServiceServer::start(
            endpoint.clone(),
            Arc::new(move |req: ServiceRequest| match req {
                ServiceRequest::GetSnapshot => ServiceResponse::ok_snapshot(HostServiceSnapshot {
                    protocol_version: PROTOCOL_VERSION,
                    running: true,
                    sharing: true,
                    ipc_endpoint: ep_str.clone(),
                    pending_approvals: handler_reg.pending_requests(),
                    ..Default::default()
                }),
                ServiceRequest::RespondApproval {
                    request_id,
                    approved,
                    view_only,
                } => match handler_reg.respond(&request_id, approved, view_only) {
                    Ok((_, res)) => ServiceResponse::ok_snapshot(HostServiceSnapshot {
                        protocol_version: PROTOCOL_VERSION,
                        running: true,
                        sharing: true,
                        view_only: res.approved && res.view_only,
                        ipc_endpoint: ep_str.clone(),
                        pending_approvals: handler_reg.pending_requests(),
                        ..Default::default()
                    }),
                    Err(err) => ServiceResponse::err(err, None),
                },
                _ => ServiceResponse::ok_empty(),
            }),
        )
        .unwrap();

        let client = HostServiceClient::with_timeouts(
            endpoint,
            Duration::from_millis(300),
            Duration::from_millis(500),
        );
        let snap = client.get_snapshot().unwrap();
        assert_eq!(snap.pending_approvals.len(), 1);
        assert_eq!(snap.pending_approvals[0].requester, "@bob");
        assert_eq!(
            snap.pending_approvals[0].source_ip.as_deref(),
            Some("192.0.2.42")
        );

        let after = client
            .respond_approval("req-ipc-1".into(), true, true)
            .unwrap();
        assert!(after.pending_approvals.is_empty());
        assert!(after.view_only);

        let decision = decision_rx.blocking_recv().unwrap();
        assert!(decision.approved);
        assert!(decision.view_only);

        server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_account_roundtrips_merges_and_detects_drift() {
        use remoters_core::account::{AccountStorage, AccountUser, AuthSession};

        use super::{
            HostServiceSnapshot, apply_synced_account_storage, merge_migrated_account_storage,
            service_needs_account_sync,
        };

        let make_session = |username: &str, token: &str| AuthSession {
            token: token.to_owned(),
            user: AccountUser {
                id: format!("usr-{username}"),
                username: username.to_owned(),
                display_name: None,
                role: "admin".to_owned(),
                totp_enabled: false,
                created_at_unix_ms: 1_700_000_000_000,
            },
            expires_at_unix_ms: Some(1_800_000_000_000),
        };

        let incoming = AccountStorage {
            server_url: "https://example.invalid:2083/".to_owned(),
            device_id: "gui-device-1".to_owned(),
            session: Some(make_session("alice", "tok-new")),
        };
        let encoded = encode_json_line(&ServiceRequestEnvelope {
            version: PROTOCOL_VERSION,
            request: ServiceRequest::SyncAccount {
                storage: incoming.clone(),
            },
        })
        .unwrap();
        let decoded = decode_request_line(std::str::from_utf8(&encoded).unwrap()).unwrap();
        assert_eq!(
            decoded.request,
            ServiceRequest::SyncAccount {
                storage: incoming.clone()
            }
        );

        // Existing service device_id is preserved across SyncAccount merges.
        let existing_empty = AccountStorage {
            server_url: "https://old.invalid".to_owned(),
            device_id: "service-device-mac-mini".to_owned(),
            session: None,
        };
        let merged = apply_synced_account_storage(Some(&existing_empty), incoming.clone());
        assert_eq!(merged.device_id, "service-device-mac-mini");
        assert_eq!(merged.server_url, "https://example.invalid:2083/");
        assert_eq!(
            merged.session.as_ref().map(|s| s.token.as_str()),
            Some("tok-new")
        );

        // Installer migration preserves device_id and upgrades stale/missing session,
        // while never overwriting a signed-in service with a signed-out user file.
        let signed_out_user = AccountStorage {
            server_url: "https://example.invalid:2083".to_owned(),
            device_id: "gui-device-1".to_owned(),
            session: None,
        };
        assert!(merge_migrated_account_storage(None, &signed_out_user).is_some());
        let signed_in_service = AccountStorage {
            server_url: "https://example.invalid:2083".to_owned(),
            device_id: "service-device-mac-mini".to_owned(),
            session: Some(make_session("alice", "tok-old")),
        };
        assert!(merge_migrated_account_storage(Some(&signed_in_service), &signed_out_user).is_none());
        let upgraded =
            merge_migrated_account_storage(Some(&signed_in_service), &incoming).unwrap();
        assert_eq!(upgraded.device_id, "service-device-mac-mini");
        assert_eq!(
            upgraded.session.as_ref().map(|s| s.token.as_str()),
            Some("tok-new")
        );
        assert!(merge_migrated_account_storage(Some(&upgraded), &incoming).is_none());

        // Passive snapshot drift detection catches logged-out service, wrong user, and server mismatch.
        let mut snap = HostServiceSnapshot::default();
        assert!(!service_needs_account_sync(&snap, &signed_out_user));
        assert!(service_needs_account_sync(&snap, &incoming));

        snap.account_logged_in = true;
        snap.account_user = Some("alice".to_owned());
        snap.account_server = Some("https://example.invalid:2083".to_owned());
        assert!(!service_needs_account_sync(&snap, &incoming));

        snap.account_user = Some("bob".to_owned());
        assert!(service_needs_account_sync(&snap, &incoming));

        snap.account_user = Some("alice".to_owned());
        snap.account_server = Some("https://other.invalid".to_owned());
        assert!(service_needs_account_sync(&snap, &incoming));
    }
}
