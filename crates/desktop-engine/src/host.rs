use std::{
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail};
use remoters_core::{
    DEFAULT_PORT,
    account::AccountStorage,
    network::discovery::{DiscoveryBeacon, HostAdvertisement, local_hostname, random_instance_id},
};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

pub use crate::host_service::{ServiceConfig, ServiceRequest, ServiceResponse};

use crate::{
    codec,
    events::{EngineEventKind, EventBus},
    host_service::{
        HostServiceClient, HostServiceSnapshot, PeerSessionInfo, PendingApprovalRequest,
    },
    platform::display::VirtualResolution,
    sharing::{Host, HostControlMode as SharingControlMode, HostDisplayTarget, HostEvent},
};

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

    pub const fn to_sharing(self) -> SharingControlMode {
        match self {
            Self::Collaborative => SharingControlMode::Collaborative,
            Self::SingleController => SharingControlMode::SingleController,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Collaborative => "collaborative",
            Self::SingleController => "single",
        }
    }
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

struct ActiveHost {
    host: Host,
    _beacon: Option<DiscoveryBeacon>,
    config: HostStartConfig,
}

type AccountSyncProvider = Arc<dyn Fn(&HostServiceSnapshot) -> Option<AccountStorage> + Send + Sync>;

pub struct HostController {
    state: Arc<Mutex<HostStateDto>>,
    active: Arc<Mutex<Option<ActiveHost>>>,
    service_snapshot: Arc<Mutex<Option<HostServiceSnapshot>>>,
    account_sync_provider: Arc<Mutex<Option<AccountSyncProvider>>>,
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
            active: Arc::new(Mutex::new(None)),
            service_snapshot: Arc::new(Mutex::new(None)),
            account_sync_provider: Arc::new(Mutex::new(None)),
            events,
            runtime,
        }
    }

    pub(crate) fn set_account_sync_provider(&self, provider: AccountSyncProvider) {
        *self
            .account_sync_provider
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(provider);
    }

    pub(crate) fn sync_account_to_service(&self, storage: AccountStorage) {
        let snap_slot = Arc::clone(&self.service_snapshot);
        let events = Arc::clone(&self.events);
        self.runtime.spawn_blocking(move || {
            let Some((client, _)) = HostServiceClient::connect_available() else {
                return;
            };
            if let Ok(snapshot) = client.sync_account(storage) {
                *snap_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(snapshot.clone());
                events.emit_json(EngineEventKind::ServiceSnapshotUpdated, 0, &snapshot);
            }
        });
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
        self.stop_host();

        let bind_addr = parse_bind_addr(cfg.bind.as_deref())?;
        let (target, display_label) = resolve_display_target(cfg.display.as_deref())?;
        let control_mode = match cfg.control_mode.as_deref().map(str::trim) {
            Some("single" | "single_controller" | "single-controller") => {
                HostControlMode::SingleController
            }
            _ => HostControlMode::Collaborative,
        };

        let state_cb = Arc::clone(&self.state);
        let events_cb = Arc::clone(&self.events);
        let host = Host::start(
            bind_addr,
            cfg.view_only,
            control_mode.to_sharing(),
            cfg.privacy_screen,
            target,
            move |ev| match ev {
                HostEvent::PeersChanged {
                    peers, controller, ..
                } => {
                    let peer_infos: Vec<PeerSessionInfo> = peers
                        .into_iter()
                        .map(|addr| PeerSessionInfo {
                            address: addr.to_string(),
                            is_controller: controller == Some(addr),
                        })
                        .collect();
                    {
                        let mut s = state_cb.lock().unwrap_or_else(|p| p.into_inner());
                        s.peers = peer_infos.clone();
                    }
                    events_cb.emit_json(EngineEventKind::HostPeersChanged, 0, &peer_infos);
                }
                HostEvent::FileReceived(received) => {
                    events_cb.emit_json(
                        EngineEventKind::HostFileReceived,
                        0,
                        &serde_json::json!({
                            "name": received.relative_path,
                            "path": received.saved_path.to_string_lossy(),
                            "bytes": received.bytes,
                        }),
                    );
                }
                HostEvent::Finished(Err(err)) => {
                    let msg = format!("{err:#}");
                    {
                        let mut s = state_cb.lock().unwrap_or_else(|p| p.into_inner());
                        s.last_error = Some(msg.clone());
                    }
                    events_cb.emit_json(
                        EngineEventKind::HostError,
                        0,
                        &serde_json::json!({ "error": msg }),
                    );
                }
                HostEvent::Stopped => {
                    let dto = {
                        let mut s = state_cb.lock().unwrap_or_else(|p| p.into_inner());
                        s.sharing = false;
                        s.peers.clear();
                        s.clone()
                    };
                    events_cb.emit_json(EngineEventKind::HostStateChanged, 0, &dto);
                }
                _ => {}
            },
        )
        .context("Failed to start Remote.rs host listener.")?;

        // Real cryptographic CSPRNG pairing code generated by `SessionHost::bind` -> `Pairing::identity()`.
        let pairing_code = host.code.clone();
        let actual_addr = host.address;
        let beacon = random_instance_id().ok().and_then(|instance_id| {
            DiscoveryBeacon::start(HostAdvertisement {
                instance_id,
                port: actual_addr.port(),
                host_name: local_hostname(),
                platform: crate::account::host_platform().to_owned(),
                display_label: display_label.clone(),
                view_only: cfg.view_only,
                interfaces: crate::discovery::local_interface_addresses(),
            })
            .ok()
        });

        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.sharing = true;
            guard.pairing_code = Some(pairing_code);
            guard.bind_addr = Some(actual_addr.to_string());
            guard.display_target = Some(display_label);
            guard.view_only = cfg.view_only;
            guard.privacy_screen = cfg.privacy_screen;
            guard.control_mode = control_mode.as_str().to_owned();
            guard.last_error = None;
            guard.clone()
        };
        *self.active.lock().unwrap_or_else(|p| p.into_inner()) = Some(ActiveHost {
            host,
            _beacon: beacon,
            config: cfg,
        });
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
        Ok(())
    }

    pub fn stop_host(&self) {
        let _prev = self.active.lock().unwrap_or_else(|p| p.into_inner()).take();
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
        if let Ok(resp) = self.send_service_command(&ServiceRequest::RotatePairingCode)
            && resp.ok
        {
            return Ok(());
        }
        let cfg = {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            let Some(active) = guard.as_ref() else {
                bail!("Host is not currently sharing.");
            };
            active.config.clone()
        };
        // Restart host with a fresh cryptographic TLS identity & CSPRNG Pairing secret.
        self.start_host(cfg)
    }

    pub fn set_control_mode(&self, mode: HostControlMode) {
        if let Some(active) = self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            active.host.set_control_mode(mode.to_sharing());
        }
        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.control_mode = mode.as_str().to_owned();
            guard.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
    }

    pub fn set_privacy_screen(&self, enabled: bool) {
        if let Some(active) = self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            active.host.set_privacy_screen(enabled);
        }
        let dto = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.privacy_screen = enabled;
            guard.clone()
        };
        self.events
            .emit_json(EngineEventKind::HostStateChanged, 0, &dto);
    }

    pub fn disconnect_peer(&self, peer_addr: Option<&str>) {
        let _ = self.send_service_command(&ServiceRequest::DisconnectPeer {
            address: peer_addr.map(ToOwned::to_owned),
        });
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

    pub fn respond_approval(
        &self,
        request_id: &str,
        approved: bool,
        view_only: bool,
    ) -> Result<()> {
        if request_id.trim().is_empty() {
            bail!("Approval request_id must not be empty.");
        }
        let _ = self.send_service_command(&ServiceRequest::RespondApproval {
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
        let sync_provider_slot = Arc::clone(&self.account_sync_provider);
        let events = Arc::clone(&self.events);
        self.runtime.spawn_blocking(move || {
            let platform_status = query_platform_service_status();
            match HostServiceClient::connect_available() {
                Some((client, mut snapshot)) => {
                    let provider = sync_provider_slot
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .clone();
                    if let Some(provider) = provider
                        && let Some(storage) = provider(&snapshot)
                        && let Ok(updated) = client.sync_account(storage)
                    {
                        snapshot = updated;
                    }
                    {
                        let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                        s.service_installed = true;
                        s.service_running = snapshot.running;
                        s.managed_by_service = snapshot.running;
                    }
                    *snap_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(snapshot.clone());
                    events.emit_json(EngineEventKind::ServiceSnapshotUpdated, 0, &snapshot);
                }
                None => {
                    let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
                    s.service_installed = platform_status.is_installed();
                    s.service_running = platform_status.is_running();
                    s.managed_by_service = false;
                    *snap_slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
                }
            }
        });
    }

    pub fn send_service_command(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
        let Some((client, _)) = HostServiceClient::connect_available() else {
            bail!("Background host service is not reachable.");
        };
        let resp = client.request(request.clone())?;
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

    pub fn install_service(&self, config: Option<ServiceConfig>) {
        let events = Arc::clone(&self.events);
        self.runtime.spawn_blocking(move || {
            #[cfg(target_os = "macos")]
            let res = crate::macos_service::install_service_with_admin_prompt(
                &config.unwrap_or_default(),
            );
            #[cfg(target_os = "windows")]
            let res = crate::windows_service::install_service_with_uac_prompt(
                &config.unwrap_or_default(),
            );
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            events.emit_json(
                EngineEventKind::ServiceActionFinished,
                0,
                &serde_json::json!({
                    "install": true,
                    "ok": res.outcome.is_ok(),
                    "cancelled": res.cancelled,
                    "error": res.outcome.err(),
                }),
            );
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                let _ = config;
                events.emit_json(
                    EngineEventKind::ServiceActionFinished,
                    0,
                    &serde_json::json!({
                        "install": true,
                        "ok": false,
                        "cancelled": false,
                        "error": "Background service install is supported on macOS and Windows.",
                    }),
                );
            }
        });
    }

    pub fn uninstall_service(&self) {
        let events = Arc::clone(&self.events);
        self.runtime.spawn_blocking(move || {
            #[cfg(target_os = "macos")]
            let res = crate::macos_service::uninstall_service_with_admin_prompt();
            #[cfg(target_os = "windows")]
            let res = crate::windows_service::uninstall_service_with_uac_prompt();
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            events.emit_json(
                EngineEventKind::ServiceActionFinished,
                0,
                &serde_json::json!({
                    "install": false,
                    "ok": res.outcome.is_ok(),
                    "cancelled": res.cancelled,
                    "error": res.outcome.err(),
                }),
            );
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            events.emit_json(
                EngineEventKind::ServiceActionFinished,
                0,
                &serde_json::json!({
                    "install": false,
                    "ok": false,
                    "cancelled": false,
                    "error": "Background service uninstall is supported on macOS and Windows.",
                }),
            );
        });
    }
}

fn query_platform_service_status() -> crate::host_service::ServicePlatformStatus {
    #[cfg(target_os = "macos")]
    {
        crate::macos_service::query_service_status()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows_service::query_service_status()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        crate::host_service::ServicePlatformStatus::NotInstalled
    }
}

fn parse_bind_addr(raw: Option<&str>) -> Result<SocketAddrV4> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT));
    };
    if let Ok(addr) = val.parse::<SocketAddrV4>() {
        return Ok(addr);
    }
    if let Ok(ip) = val.parse::<Ipv4Addr>() {
        return Ok(SocketAddrV4::new(ip, DEFAULT_PORT));
    }
    bail!("Invalid host bind address `{val}`.")
}

fn resolve_display_target(display: Option<&str>) -> Result<(HostDisplayTarget, String)> {
    match display.map(str::trim) {
        Some("virtual") => Ok((
            HostDisplayTarget::Virtual(VirtualResolution::Adaptive),
            "Virtual Display".to_owned(),
        )),
        other => {
            let requested = other.filter(|s| !s.is_empty() && *s != "primary");
            let is_primary_target = requested.is_none();
            let resolve_fixed = || -> Result<(HostDisplayTarget, String)> {
                let monitor = if let Some(id_str) = requested
                    && let Ok(id) = id_str.parse::<u32>()
                {
                    crate::platform::display::monitor_by_id(id)
                        .or_else(|_| crate::platform::primary_monitor())?
                } else {
                    crate::platform::primary_monitor()?
                };
                let display_id = monitor.id()?;
                let format = codec::desktop_format(&monitor, false)?;
                let label = format!(
                    "{} · {} × {}",
                    monitor.name().unwrap_or_else(|_| "Primary".to_owned()),
                    format.width,
                    format.height
                );
                Ok((HostDisplayTarget::Fixed { display_id, format }, label))
            };
            match resolve_fixed() {
                Ok(resolved) => Ok(resolved),
                Err(error)
                    if is_primary_target
                        && crate::platform::display::virtual_display_supported().is_ok() =>
                {
                    eprintln!(
                        "Primary display unavailable ({error:#}); falling back to virtual display."
                    );
                    Ok((
                        HostDisplayTarget::Virtual(VirtualResolution::Adaptive),
                        "Virtual Display".to_owned(),
                    ))
                }
                Err(error) => Err(error),
            }
        }
    }
}
