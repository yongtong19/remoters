use std::{
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use remoters_core::{
    DEFAULT_PORT,
    network::discovery::{
        DiscoveryBeacon, HostAdvertisement, InterfaceAddress, local_hostname, random_instance_id,
    },
};
use tokio::sync::Notify;

use crate::{
    account::{AccountEvent, AccountRuntime, LocalSharingSnapshot},
    app::{StartupOptions, host_platform, local_interface_addresses},
    codec,
    host_service::{
        HostServiceHandler, HostServiceServer, HostServiceSnapshot, IpcEndpoint,
        PROTOCOL_VERSION, PeerSessionInfo, ServiceConfig, ServiceRequest, ServiceResponse,
        control_mode_str, default_user_ipc_endpoint, parse_control_mode,
        resolve_server_ipc_endpoint,
    },
    i18n,
    platform::{
        self,
        display::{self, DisplaySource, VirtualResolution},
    },
    sharing::{self, HostControlMode, HostDisplayTarget, HostEvent},
};

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

#[cfg(unix)]
extern "C" fn handle_posix_signal(_sig: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

/// Installs `SIGINT` / `SIGTERM` handlers (Unix) and returns the shared shutdown flag.
pub(crate) fn install_shutdown_signal_flag() -> &'static AtomicBool {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    #[cfg(unix)]
    unsafe {
        // SIGINT = 2, SIGTERM = 15 on both macOS and Linux.
        let _ = signal(2, handle_posix_signal);
        let _ = signal(15, handle_posix_signal);
    }
    &SHUTDOWN_REQUESTED
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HeadlessConfig {
    pub(crate) bind_ip: Option<Ipv4Addr>,
    pub(crate) bind_port: Option<u16>,
    pub(crate) display: Option<DisplaySource>,
    pub(crate) view_only: bool,
    pub(crate) control_mode: HostControlMode,
    pub(crate) privacy_screen: bool,
    pub(crate) invite_file: Option<PathBuf>,
    pub(crate) account_server: Option<String>,
}

impl HeadlessConfig {
    pub(crate) fn from_startup(startup: &StartupOptions) -> Self {
        Self {
            bind_ip: startup.bind_ip,
            bind_port: startup.bind_port,
            display: startup.display,
            view_only: startup.view_only,
            control_mode: startup.control_mode,
            privacy_screen: startup.privacy_screen,
            invite_file: startup.invite_file.clone(),
            account_server: startup.account_server.clone(),
        }
    }
}

pub(crate) fn service_config_from_startup(startup: &StartupOptions) -> ServiceConfig {
    let mut cfg = match startup.service_config.as_deref() {
        Some(path) => ServiceConfig::load_or_default(path),
        None => ServiceConfig::default(),
    };
    if let Some(ip) = startup.bind_ip {
        let port = startup
            .bind_port
            .or_else(|| ServiceConfig::parse_bind_spec(cfg.bind.as_deref()).1)
            .unwrap_or(DEFAULT_PORT);
        cfg.bind = Some(SocketAddrV4::new(ip, port).to_string());
    } else if let Some(port) = startup.bind_port {
        let ip = ServiceConfig::parse_bind_spec(cfg.bind.as_deref())
            .0
            .unwrap_or(Ipv4Addr::UNSPECIFIED);
        cfg.bind = Some(SocketAddrV4::new(ip, port).to_string());
    }
    if let Some(display) = startup.display {
        cfg.display = Some(match display {
            DisplaySource::Virtual => "virtual".to_owned(),
            DisplaySource::Primary | DisplaySource::Existing(_) => "primary".to_owned(),
        });
    }
    if startup.view_only {
        cfg.view_only = true;
    }
    if startup.control_mode != HostControlMode::Collaborative {
        cfg.control_mode = Some(control_mode_str(startup.control_mode).to_owned());
    }
    if startup.privacy_screen {
        cfg.privacy_screen = true;
    }
    if let Some(invite) = startup.invite_file.as_ref() {
        cfg.invite_file = Some(invite.to_string_lossy().into_owned());
    }
    if let Some(account_server) = startup.account_server.as_ref() {
        cfg.account_server = Some(account_server.clone());
    }
    if let Some(config_dir) = startup.config_dir.as_ref() {
        cfg.config_dir = Some(config_dir.to_string_lossy().into_owned());
    }
    cfg
}

#[derive(Default)]
struct LivePeerState {
    peers: Vec<PeerSessionInfo>,
    active_format: Option<(u16, u16, u16)>,
    last_error: Option<String>,
}

#[derive(Default)]
struct LiveAccountState {
    logged_in: bool,
    user: Option<String>,
    server: Option<String>,
    error: Option<String>,
}

struct ActiveHostSlot {
    address: SocketAddrV4,
    pairing_code: String,
    display_summary: String,
    view_only: bool,
    control_mode: HostControlMode,
    privacy_screen: bool,
    host: Option<sharing::Host>,
    beacon: Option<DiscoveryBeacon>,
    events_thread: Option<JoinHandle<()>>,
    live_peers: Arc<Mutex<LivePeerState>>,
}

impl ActiveHostSlot {
    fn start(config: &HeadlessConfig) -> Result<Self> {
        let address = resolve_bind_ip(config.bind_ip);
        let port = config.bind_port.unwrap_or(DEFAULT_PORT);
        ensure!(port > 0, "Host port must be greater than zero.");

        if let Err(err) = platform::request_host_permissions(config.view_only) {
            eprintln!("Headless host permission check warning: {err:#}");
        }

        let source = config.display.unwrap_or_else(|| {
            display::display_choices()
                .into_iter()
                .next()
                .map(|c| c.source)
                .unwrap_or(DisplaySource::Primary)
        });
        let (target, display_summary) = resolve_display_target(source)?;

        let (sender, events) = channel();
        let host = sharing::Host::start(
            SocketAddrV4::new(address, port),
            config.view_only,
            config.control_mode,
            config.privacy_screen,
            target,
            move |event| {
                let _ = sender.send(event);
            },
        )?;
        let bound_address = host.address;
        let pairing_code = host.code.clone();

        if let Some(path) = config.invite_file.as_deref()
            && let Err(err) =
                write_invite_file(path, bound_address, &pairing_code, &display_summary)
        {
            eprintln!(
                "Could not write invite file {}: {err:#}",
                path.display()
            );
        }

        let beacon = start_discovery_beacon(
            address,
            bound_address.port(),
            &display_summary,
            config.view_only,
        );
        let live_peers = Arc::new(Mutex::new(LivePeerState::default()));
        let events_thread = Some(spawn_event_drain_thread(events, live_peers.clone()));

        eprintln!(
            "Headless Remote.rs host listening on {} ({})",
            bound_address, display_summary
        );

        Ok(Self {
            address: bound_address,
            pairing_code,
            display_summary,
            view_only: config.view_only,
            control_mode: config.control_mode,
            privacy_screen: config.privacy_screen,
            host: Some(host),
            beacon,
            events_thread,
            live_peers,
        })
    }

    fn local_sharing_snapshot(&self) -> LocalSharingSnapshot {
        LocalSharingSnapshot {
            sharing: true,
            bind_address: Some(self.address),
            pairing_code: Some(self.pairing_code.clone()),
            view_only: self.view_only,
            display_label: self.display_summary.clone(),
            suppress_heartbeat: false,
        }
    }

    fn shutdown(&mut self) {
        drop(self.beacon.take());
        drop(self.host.take());
        if let Some(handle) = self.events_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveHostSlot {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct AccountHolder {
    runtime: AccountRuntime,
    events_thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<LiveAccountState>>,
}

impl AccountHolder {
    fn start(account_server: Option<String>, initial_sharing: LocalSharingSnapshot) -> Self {
        let wake = Arc::new(Notify::new());
        let runtime = AccountRuntime::start_with_snapshot(account_server, initial_sharing, wake);
        let state = Arc::new(Mutex::new(LiveAccountState {
            logged_in: runtime.initial_user().is_some(),
            user: runtime.initial_user().map(|u| u.username.clone()),
            server: Some(runtime.initial_server_url().to_owned()),
            error: None,
        }));
        let state_thread = state.clone();
        // Move the receiver out by swapping with a dummy channel so we can drain account events cleanly.
        let mut holder_runtime = runtime;
        let (_dummy_tx, dummy_rx) = channel();
        let events_rx = std::mem::replace(&mut holder_runtime.events, dummy_rx);
        let events_thread = thread::Builder::new()
            .name("headless-account-events".into())
            .spawn(move || {
                for event in events_rx {
                    let mut guard = state_thread
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match event {
                        AccountEvent::SignedIn { server_url, user } => {
                            guard.logged_in = true;
                            guard.user = Some(user.username);
                            guard.server = Some(server_url);
                            guard.error = None;
                        }
                        AccountEvent::SignedOut { message, is_error } => {
                            guard.logged_in = false;
                            guard.user = None;
                            guard.error = if is_error { message } else { None };
                        }
                        AccountEvent::AuthError(err) | AccountEvent::ActionError(err) => {
                            guard.error = Some(err);
                        }
                        AccountEvent::AuthBusy(_)
                        | AccountEvent::DevicesUpdated(_)
                        | AccountEvent::DeviceRemoved(_) => {}
                    }
                }
            })
            .ok();
        Self {
            runtime: holder_runtime,
            events_thread,
            state,
        }
    }

    fn update_sharing(&self, snapshot: LocalSharingSnapshot) {
        self.runtime.update_sharing(snapshot);
    }

    fn snapshot_state(&self) -> (bool, Option<String>, Option<String>, Option<String>) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (
            guard.logged_in,
            guard.user.clone(),
            guard.server.clone(),
            guard.error.clone(),
        )
    }
}

impl Drop for AccountHolder {
    fn drop(&mut self) {
        // AccountRuntime drop closes the event sender; join the drain thread once runtime drops.
        // We cannot drop runtime before drop finishes without Option, so let the thread exit naturally on drop.
        let _ = self.events_thread.take();
    }
}

struct ManagedHostInner {
    config: ServiceConfig,
    config_path: Option<PathBuf>,
    ipc_endpoint: String,
    active: Option<ActiveHostSlot>,
    account: Option<AccountHolder>,
    last_error: Option<String>,
}

pub(crate) struct HeadlessServiceController {
    inner: Mutex<ManagedHostInner>,
    shutdown_requested: AtomicBool,
}

impl HeadlessServiceController {
    fn new(
        config: ServiceConfig,
        config_path: Option<PathBuf>,
        ipc_endpoint: String,
        start_sharing: bool,
    ) -> Result<Self> {
        let active = if start_sharing {
            let headless_cfg = config.to_headless_config();
            Some(ActiveHostSlot::start(&headless_cfg)?)
        } else {
            None
        };
        let initial_sharing = active
            .as_ref()
            .map(ActiveHostSlot::local_sharing_snapshot)
            .unwrap_or_default();
        let account = Some(AccountHolder::start(
            config.account_server.clone(),
            initial_sharing,
        ));
        Ok(Self {
            inner: Mutex::new(ManagedHostInner {
                config,
                config_path,
                ipc_endpoint,
                active,
                account,
                last_error: None,
            }),
            shutdown_requested: AtomicBool::new(false),
        })
    }

    pub(crate) fn shutdown_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    pub(crate) fn address(&self) -> Option<SocketAddrV4> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active.as_ref().map(|slot| slot.address)
    }

    #[allow(dead_code)]
    pub(crate) fn snapshot(&self) -> HostServiceSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        build_snapshot(&guard)
    }

    pub(crate) fn shutdown(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(account) = guard.account.as_ref() {
            account.update_sharing(LocalSharingSnapshot::default());
        }
        guard.active = None;
        guard.account = None;
    }

    pub(crate) fn handle_request(&self, req: ServiceRequest) -> ServiceResponse {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match req {
            ServiceRequest::GetSnapshot => ServiceResponse::ok_snapshot(build_snapshot(&guard)),
            ServiceRequest::StartShare { config } => {
                if let Some(next_cfg) = config {
                    guard.config = next_cfg;
                    persist_config_best_effort(&guard.config, guard.config_path.as_deref());
                } else if guard.active.is_some() {
                    return ServiceResponse::ok_snapshot(build_snapshot(&guard));
                }
                guard.active = None;
                let headless_cfg = guard.config.to_headless_config();
                match ActiveHostSlot::start(&headless_cfg) {
                    Ok(slot) => {
                        let sharing_snap = slot.local_sharing_snapshot();
                        guard.last_error = None;
                        guard.active = Some(slot);
                        if let Some(account) = guard.account.as_ref() {
                            account.update_sharing(sharing_snap);
                        }
                        ServiceResponse::ok_snapshot(build_snapshot(&guard))
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        guard.last_error = Some(msg.clone());
                        if let Some(account) = guard.account.as_ref() {
                            account.update_sharing(LocalSharingSnapshot::default());
                        }
                        ServiceResponse::err(msg, Some(build_snapshot(&guard)))
                    }
                }
            }
            ServiceRequest::StopShare => {
                guard.active = None;
                guard.last_error = None;
                if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(LocalSharingSnapshot::default());
                }
                ServiceResponse::ok_snapshot(build_snapshot(&guard))
            }
            ServiceRequest::RotatePairingCode => {
                if guard.active.is_none() {
                    return ServiceResponse::err(
                        "Host is not currently sharing",
                        Some(build_snapshot(&guard)),
                    );
                }
                guard.active = None;
                let headless_cfg = guard.config.to_headless_config();
                match ActiveHostSlot::start(&headless_cfg) {
                    Ok(slot) => {
                        let sharing_snap = slot.local_sharing_snapshot();
                        guard.last_error = None;
                        guard.active = Some(slot);
                        if let Some(account) = guard.account.as_ref() {
                            account.update_sharing(sharing_snap);
                        }
                        ServiceResponse::ok_snapshot(build_snapshot(&guard))
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        guard.last_error = Some(msg.clone());
                        if let Some(account) = guard.account.as_ref() {
                            account.update_sharing(LocalSharingSnapshot::default());
                        }
                        ServiceResponse::err(msg, Some(build_snapshot(&guard)))
                    }
                }
            }
            ServiceRequest::SetControlMode { mode } => {
                let parsed = parse_control_mode(Some(&mode));
                guard.config.control_mode = Some(control_mode_str(parsed).to_owned());
                persist_config_best_effort(&guard.config, guard.config_path.as_deref());
                if let Some(slot) = guard.active.as_mut() {
                    slot.control_mode = parsed;
                    if let Some(host) = slot.host.as_ref() {
                        host.set_control_mode(parsed);
                    }
                }
                ServiceResponse::ok_snapshot(build_snapshot(&guard))
            }
            ServiceRequest::SetPrivacyScreen { enabled } => {
                guard.config.privacy_screen = enabled;
                persist_config_best_effort(&guard.config, guard.config_path.as_deref());
                if let Some(slot) = guard.active.as_mut() {
                    slot.privacy_screen = enabled;
                    if let Some(host) = slot.host.as_ref() {
                        host.set_privacy_screen(enabled);
                    }
                }
                ServiceResponse::ok_snapshot(build_snapshot(&guard))
            }
            ServiceRequest::DisconnectPeer { address } => {
                let Some(slot) = guard.active.as_ref() else {
                    return ServiceResponse::err(
                        "Host is not currently sharing",
                        Some(build_snapshot(&guard)),
                    );
                };
                let peers_snapshot = slot
                    .live_peers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .peers
                    .clone();
                if let Some(target_addr) = address.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && !peers_snapshot.iter().any(|p| p.address == target_addr)
                {
                    return ServiceResponse::err(
                        format!("Connected peer {target_addr} not found"),
                        Some(build_snapshot(&guard)),
                    );
                }
                if peers_snapshot.is_empty() {
                    return ServiceResponse::ok_snapshot(build_snapshot(&guard));
                }
                // Cycle host listener cleanly so active peer session(s) are disconnected immediately.
                guard.active = None;
                let headless_cfg = guard.config.to_headless_config();
                match ActiveHostSlot::start(&headless_cfg) {
                    Ok(slot) => {
                        let sharing_snap = slot.local_sharing_snapshot();
                        guard.last_error = None;
                        guard.active = Some(slot);
                        if let Some(account) = guard.account.as_ref() {
                            account.update_sharing(sharing_snap);
                        }
                        ServiceResponse::ok_snapshot(build_snapshot(&guard))
                    }
                    Err(err) => {
                        let msg = format!("{err:#}");
                        guard.last_error = Some(msg.clone());
                        ServiceResponse::err(msg, Some(build_snapshot(&guard)))
                    }
                }
            }
            ServiceRequest::UpdateConfig {
                config,
                restart_if_sharing,
            } => {
                let prev = guard.config.clone();
                let needs_restart = restart_if_sharing
                    || prev.bind != config.bind
                    || prev.display != config.display
                    || prev.view_only != config.view_only
                    || prev.invite_file != config.invite_file;
                let account_changed = prev.account_server != config.account_server
                    || prev.config_dir != config.config_dir;

                guard.config = config;
                persist_config_best_effort(&guard.config, guard.config_path.as_deref());

                if guard.active.is_some() {
                    if needs_restart {
                        guard.active = None;
                        let headless_cfg = guard.config.to_headless_config();
                        match ActiveHostSlot::start(&headless_cfg) {
                            Ok(slot) => {
                                guard.last_error = None;
                                guard.active = Some(slot);
                            }
                            Err(err) => {
                                let msg = format!("{err:#}");
                                guard.last_error = Some(msg.clone());
                                if let Some(account) = guard.account.as_ref() {
                                    account.update_sharing(LocalSharingSnapshot::default());
                                }
                                return ServiceResponse::err(msg, Some(build_snapshot(&guard)));
                            }
                        }
                    } else {
                        let next_mode = guard.config.control_mode_enum();
                        let next_privacy = guard.config.privacy_screen;
                        if let Some(slot) = guard.active.as_mut() {
                            slot.control_mode = next_mode;
                            slot.privacy_screen = next_privacy;
                            if let Some(host) = slot.host.as_ref() {
                                host.set_control_mode(next_mode);
                                host.set_privacy_screen(next_privacy);
                            }
                        }
                    }
                }

                let sharing_snap = guard
                    .active
                    .as_ref()
                    .map(ActiveHostSlot::local_sharing_snapshot)
                    .unwrap_or_default();
                if account_changed {
                    guard.account = Some(AccountHolder::start(
                        guard.config.account_server.clone(),
                        sharing_snap,
                    ));
                } else if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(sharing_snap);
                }

                ServiceResponse::ok_snapshot(build_snapshot(&guard))
            }
            ServiceRequest::ReloadAccount => {
                let sharing_snap = guard
                    .active
                    .as_ref()
                    .map(ActiveHostSlot::local_sharing_snapshot)
                    .unwrap_or_default();
                guard.account = Some(AccountHolder::start(
                    guard.config.account_server.clone(),
                    sharing_snap,
                ));
                ServiceResponse::ok_snapshot(build_snapshot(&guard))
            }
            ServiceRequest::Shutdown => {
                self.shutdown_requested.store(true, Ordering::Release);
                ServiceResponse::ok_snapshot(build_snapshot(&guard))
            }
        }
    }
}

impl HostServiceHandler for HeadlessServiceController {
    fn handle(&self, req: ServiceRequest) -> ServiceResponse {
        self.handle_request(req)
    }
}

fn persist_config_best_effort(config: &ServiceConfig, path: Option<&Path>) {
    let Some(path) = path else {
        return;
    };
    if let Err(err) = config.save_to(path) {
        eprintln!(
            "Could not persist updated service config to {}: {err:#}",
            path.display()
        );
    }
}

fn build_snapshot(state: &ManagedHostInner) -> HostServiceSnapshot {
    let lan_addresses: Vec<String> = local_interface_addresses()
        .into_iter()
        .map(|iface| iface.ip.to_string())
        .collect();
    let (account_logged_in, account_user, account_server, account_error) = state
        .account
        .as_ref()
        .map(AccountHolder::snapshot_state)
        .unwrap_or((false, None, state.config.account_server.clone(), None));

    match &state.active {
        Some(slot) => {
            let live = slot
                .live_peers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let peers = live.peers.clone();
            let peer_addresses: Vec<String> = peers.iter().map(|p| p.address.clone()).collect();
            let last_error = state.last_error.clone().or_else(|| live.last_error.clone());
            HostServiceSnapshot {
                protocol_version: PROTOCOL_VERSION,
                running: true,
                sharing: true,
                pairing_code: Some(slot.pairing_code.clone()),
                bind_addr: Some(slot.address.to_string()),
                lan_addresses,
                display_target: Some(slot.display_summary.clone()),
                control_mode: control_mode_str(slot.control_mode).to_owned(),
                view_only: slot.view_only,
                privacy_screen: slot.privacy_screen,
                viewer_count: peers.len(),
                peer_addresses,
                peers,
                active_format: live.active_format,
                account_logged_in,
                account_user,
                account_server,
                account_error,
                last_error,
                service_pid: std::process::id(),
                ipc_endpoint: state.ipc_endpoint.clone(),
                config: state.config.clone(),
            }
        }
        None => HostServiceSnapshot {
            protocol_version: PROTOCOL_VERSION,
            running: true,
            sharing: false,
            pairing_code: None,
            bind_addr: state.config.bind.clone(),
            lan_addresses,
            display_target: state.config.display.clone(),
            control_mode: control_mode_str(state.config.control_mode_enum()).to_owned(),
            view_only: state.config.view_only,
            privacy_screen: state.config.privacy_screen,
            viewer_count: 0,
            peer_addresses: Vec::new(),
            peers: Vec::new(),
            active_format: None,
            account_logged_in,
            account_user,
            account_server,
            account_error,
            last_error: state.last_error.clone(),
            service_pid: std::process::id(),
            ipc_endpoint: state.ipc_endpoint.clone(),
            config: state.config.clone(),
        },
    }
}

pub(crate) struct RunningHeadlessHost {
    controller: Arc<HeadlessServiceController>,
    ipc_server: Option<HostServiceServer>,
}

impl RunningHeadlessHost {
    #[allow(dead_code)]
    pub(crate) fn start(config: &HeadlessConfig) -> Result<Self> {
        let svc_cfg = ServiceConfig::from_headless_config(config, None);
        Self::start_managed(svc_cfg, None, None, true)
    }

    pub(crate) fn start_managed(
        config: ServiceConfig,
        config_path: Option<PathBuf>,
        ipc_endpoint: Option<IpcEndpoint>,
        start_sharing: bool,
    ) -> Result<Self> {
        let endpoint_label = ipc_endpoint
            .as_ref()
            .map(IpcEndpoint::display_string)
            .unwrap_or_default();
        let controller = Arc::new(HeadlessServiceController::new(
            config,
            config_path,
            endpoint_label,
            start_sharing,
        )?);
        let ipc_server = match ipc_endpoint {
            Some(ep) => Some(HostServiceServer::start(ep, controller.clone())?),
            None => None,
        };
        Ok(Self {
            controller,
            ipc_server,
        })
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn address(&self) -> Option<SocketAddrV4> {
        self.controller.address()
    }

    #[allow(dead_code)]
    pub(crate) fn snapshot(&self) -> HostServiceSnapshot {
        self.controller.snapshot()
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn handle_request(&self, req: ServiceRequest) -> ServiceResponse {
        self.controller.handle_request(req)
    }

    pub(crate) fn shutdown_requested(&self) -> bool {
        self.controller.shutdown_requested()
    }

    pub(crate) fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(server) = self.ipc_server.take() {
            server.stop();
        }
        self.controller.shutdown();
    }
}

impl Drop for RunningHeadlessHost {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// Runs the headless host with a `ServiceConfig` and optional unified `host_service` IPC server.
/// Used by Windows and Linux service runners (`--windows-service-worker`, `--linux-service`).
#[allow(dead_code)]
pub(crate) fn run_headless_host_with_service_config(
    config: &ServiceConfig,
    ipc_endpoint: Option<IpcEndpoint>,
) -> Result<()> {
    let config_path = config
        .config_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|dir| PathBuf::from(dir).join("service.json"));
    let running =
        RunningHeadlessHost::start_managed(config.clone(), config_path, ipc_endpoint, true)?;
    let signal_flag = install_shutdown_signal_flag();
    while !signal_flag.load(Ordering::Acquire) && !running.shutdown_requested() {
        thread::sleep(Duration::from_millis(150));
    }
    eprintln!("Headless service received shutdown signal; stopping.");
    running.stop();
    Ok(())
}

/// Runs the headless host with the unified `host_service` IPC server bound to `ipc_endpoint`.
#[allow(dead_code)]
pub(crate) fn run_headless_service(
    config: ServiceConfig,
    config_path: Option<PathBuf>,
    ipc_endpoint: IpcEndpoint,
    stop_flag: Option<&AtomicBool>,
) -> Result<()> {
    let running = RunningHeadlessHost::start_managed(config, config_path, Some(ipc_endpoint), true)?;
    let signal_flag = install_shutdown_signal_flag();
    while !signal_flag.load(Ordering::Acquire)
        && !running.shutdown_requested()
        && stop_flag.is_none_or(|flag| !flag.load(Ordering::Acquire))
    {
        thread::sleep(Duration::from_millis(150));
    }
    eprintln!("Headless service received shutdown signal; stopping.");
    running.stop();
    Ok(())
}

pub(crate) fn run_headless_host(startup: &StartupOptions) -> Result<()> {
    let config = if startup.service_config.is_some() {
        service_config_from_startup(startup)
    } else {
        let headless = HeadlessConfig::from_startup(startup);
        ServiceConfig::from_headless_config(
            &headless,
            startup
                .config_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
        )
    };
    let explicit_ipc = startup.ipc_endpoint.as_deref();
    let ipc_endpoint = if explicit_ipc.is_some() {
        Some(resolve_server_ipc_endpoint(explicit_ipc, false)?)
    } else {
        Some(default_user_ipc_endpoint())
    };
    let running = match RunningHeadlessHost::start_managed(
        config.clone(),
        startup.service_config.clone(),
        ipc_endpoint,
        true,
    ) {
        Ok(host) => host,
        Err(err) if explicit_ipc.is_none() => {
            eprintln!("Headless host IPC bind warning (continuing without IPC): {err:#}");
            RunningHeadlessHost::start_managed(config, startup.service_config.clone(), None, true)?
        }
        Err(err) => return Err(err),
    };
    let stop_flag = install_shutdown_signal_flag();
    while !stop_flag.load(Ordering::Acquire) && !running.shutdown_requested() {
        thread::sleep(Duration::from_millis(200));
    }
    eprintln!("Headless host received shutdown signal; stopping.");
    running.stop();
    Ok(())
}

fn resolve_bind_ip(explicit: Option<Ipv4Addr>) -> Ipv4Addr {
    if let Some(ip) = explicit {
        return ip;
    }
    local_interface_addresses()
        .into_iter()
        .next()
        .map(|iface| iface.ip)
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

fn resolve_display_target(source: DisplaySource) -> Result<(HostDisplayTarget, String)> {
    let t = i18n::tr();
    match source {
        DisplaySource::Primary | DisplaySource::Existing(_) => {
            #[cfg(target_os = "linux")]
            if platform::wayland_portal::is_wayland_session() {
                let (_, w, h, fps) = platform::linux::linux_primary_display_spec()
                    .unwrap_or_else(|| ("Main".to_owned(), 1920, 1080, 60));
                let format = codec::virtual_format(w, h, fps)?;
                let label = i18n::fmt_main_display_size(
                    u32::from(format.width),
                    u32::from(format.height),
                );
                return Ok((
                    HostDisplayTarget::Fixed {
                        display_id: 0,
                        format,
                    },
                    label,
                ));
            }
            let monitor = display::open_existing(source)?;
            let format = codec::desktop_format(&monitor, false)?;
            let display_id = monitor.id()?;
            let label = match source {
                DisplaySource::Primary => i18n::fmt_main_display_size(
                    u32::from(format.width),
                    u32::from(format.height),
                ),
                DisplaySource::Existing(_) => format!(
                    "{} · {} × {}",
                    monitor.name().unwrap_or_else(|_| t.display.into()),
                    format.width,
                    format.height
                ),
                DisplaySource::Virtual => unreachable!(),
            };
            Ok((HostDisplayTarget::Fixed { display_id, format }, label))
        }
        DisplaySource::Virtual => {
            display::virtual_display_supported()?;
            Ok((
                HostDisplayTarget::Virtual(VirtualResolution::Adaptive),
                t.virtual_display_match_viewer.to_string(),
            ))
        }
    }
}

fn start_discovery_beacon(
    address: Ipv4Addr,
    port: u16,
    display_summary: &str,
    view_only: bool,
) -> Option<DiscoveryBeacon> {
    let instance_id = random_instance_id().ok()?;
    let iface = local_interface_addresses()
        .into_iter()
        .find(|iface| iface.ip == address)
        .unwrap_or(InterfaceAddress {
            ip: address,
            broadcast: None,
        });
    DiscoveryBeacon::start(HostAdvertisement {
        instance_id,
        port,
        host_name: local_hostname(),
        platform: host_platform().to_string(),
        display_label: display_summary.to_string(),
        view_only,
        interfaces: vec![iface],
    })
    .ok()
}

fn spawn_event_drain_thread(
    events: Receiver<HostEvent>,
    live_peers: Arc<Mutex<LivePeerState>>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("headless-host-events".into())
        .spawn(move || {
            for event in events {
                match event {
                    HostEvent::PeersChanged {
                        peers,
                        controller,
                        active_format,
                    } => {
                        eprintln!("Headless host peers connected: {}", peers.len());
                        let mut guard = live_peers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.peers = peers
                            .into_iter()
                            .map(|addr: SocketAddr| PeerSessionInfo {
                                address: addr.to_string(),
                                is_controller: controller == Some(addr),
                            })
                            .collect();
                        guard.active_format = active_format;
                    }
                    HostEvent::Finished(Err(err)) => {
                        eprintln!("Headless session error: {err:#}");
                        let mut guard = live_peers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.last_error = Some(format!("{err:#}"));
                    }
                    HostEvent::Stopped => break,
                    HostEvent::Clipboard(_)
                    | HostEvent::FileReceived(_)
                    | HostEvent::Finished(Ok(())) => {}
                }
            }
        })
        .expect("spawn headless host event thread")
}

fn write_invite_file(
    path: &Path,
    address: SocketAddrV4,
    code: &str,
    display_summary: &str,
) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let body = format!("address={address}\ncode={code}\ndisplay={display_summary}\n");
    fs::write(path, body).with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::service_config_from_startup;
    use crate::{app::StartupOptions, host_service::ServiceConfig};

    #[test]
    fn service_config_from_startup_merges_file_and_cli_overrides() {
        let dir = format!(
            "/tmp/remoters-headless-cfg-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = std::path::PathBuf::from(&dir).join("service.json");
        let base = ServiceConfig {
            bind: Some("10.0.0.2:47821".to_owned()),
            display: Some("primary".to_owned()),
            view_only: false,
            control_mode: Some("collaborative".to_owned()),
            privacy_screen: false,
            account_server: Some("http://10.0.0.1:8787".to_owned()),
            invite_file: None,
            config_dir: Some("/var/lib/remoters".to_owned()),
        };
        base.save_to(&cfg_path).unwrap();

        let startup = StartupOptions::from_iter([
            "--headless",
            "--service-config",
            cfg_path.to_str().unwrap(),
            "--privacy-screen",
            "--control-mode",
            "single",
            "--display",
            "virtual",
        ]);
        let merged = service_config_from_startup(&startup);
        assert_eq!(merged.bind.as_deref(), Some("10.0.0.2:47821"));
        assert_eq!(merged.display.as_deref(), Some("virtual"));
        assert_eq!(merged.control_mode.as_deref(), Some("single"));
        assert!(merged.privacy_screen);
        assert_eq!(merged.account_server.as_deref(), Some("http://10.0.0.1:8787"));
        assert_eq!(merged.config_dir.as_deref(), Some("/var/lib/remoters"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
