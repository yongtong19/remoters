use std::{
    collections::HashMap,
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use remoters_core::{
    DEFAULT_PORT,
    account::{
        AccountStorage, HostControlSnapshot, HostWebRtcAnswer, RecordAuditEventRequest,
        RelayInfoResponse, ServerToHostCommand,
    },
    network::{
        discovery::{
            DiscoveryBeacon, HostAdvertisement, InterfaceAddress, local_hostname,
            random_instance_id,
        },
        nat_relay::IrohHostConfig,
    },
    session::webrtc::WebRtcOfferRequest,
};
use tokio::sync::Notify;

use crate::{
    account::host_platform,
    account_runtime::{
        AccountEvent, AccountRuntime, HostCommandOutcome, HostControlHandler, LocalSharingSnapshot,
        collect_device_metrics, iroh_host_config_from_relay_info, resolve_heartbeat_address,
        send_wol_packet,
    },
    cli::StartupOptions,
    codec,
    discovery::local_interface_addresses,
    host_service::{
        DEFAULT_HOST_APPROVAL_TIMEOUT, HostServiceHandler, HostServiceServer, HostServiceSnapshot,
        IpcEndpoint, PROTOCOL_VERSION, PeerSessionInfo, PendingApprovalRegistry, ServiceConfig,
        ServiceRequest, ServiceResponse, apply_synced_account_storage, control_mode_str,
        default_user_ipc_endpoint, load_existing_account_storage, parse_control_mode,
        resolve_server_ipc_endpoint,
    },
    i18n,
    platform::{
        self,
        display::{self, DisplaySource, VirtualResolution},
    },
    sharing::{self, HostControlMode, HostDisplayTarget, HostEvent, HostIrohInfo},
};

const IROH_READY_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
const IROH_READY_POLL_INTERVAL: Duration = Duration::from_millis(50);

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
    iroh: Option<HostIrohInfo>,
}

#[derive(Default)]
struct LiveAccountState {
    logged_in: bool,
    user: Option<String>,
    server: Option<String>,
    error: Option<String>,
    relay_info: RelayInfoResponse,
}

static NEXT_HOST_SLOT_ID: AtomicU64 = AtomicU64::new(1);

fn next_host_slot_id() -> u64 {
    NEXT_HOST_SLOT_ID.fetch_add(1, Ordering::Relaxed)
}

struct ActiveHostSlot {
    slot_id: u64,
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
    fn start(
        config: &HeadlessConfig,
        initial_iroh: Option<IrohHostConfig>,
        controller_weak: Weak<HeadlessServiceController>,
    ) -> Result<Self> {
        let address = resolve_bind_ip(config.bind_ip);
        let port = config.bind_port.unwrap_or(DEFAULT_PORT);
        ensure!(port > 0, "Host port must be greater than zero.");

        if let Err(err) = platform::request_host_permissions(config.view_only) {
            eprintln!("Headless host permission check warning: {err:#}");
        }

        let source = config.display.unwrap_or(DisplaySource::Primary);
        let (target, display_summary) = resolve_display_target(source)?;

        let (sender, events) = channel();
        let host = sharing::Host::start_with_iroh(
            SocketAddrV4::new(address, port),
            config.view_only,
            config.control_mode,
            config.privacy_screen,
            target,
            initial_iroh,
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
            eprintln!("Could not write invite file {}: {err:#}", path.display());
        }

        let beacon = start_discovery_beacon(
            address,
            bound_address.port(),
            &display_summary,
            config.view_only,
        );
        let slot_id = next_host_slot_id();
        let live_peers = Arc::new(Mutex::new(LivePeerState::default()));
        let events_thread = Some(spawn_event_drain_thread(
            slot_id,
            events,
            live_peers.clone(),
            controller_weak,
        ));

        eprintln!(
            "Headless Remote.rs host listening on {} ({})",
            bound_address, display_summary
        );

        Ok(Self {
            slot_id,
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

    fn iroh_info(&self) -> Option<HostIrohInfo> {
        self.host
            .as_ref()
            .and_then(sharing::Host::iroh_info)
            .or_else(|| {
                self.live_peers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .iroh
                    .clone()
            })
    }

    fn local_sharing_snapshot(&self) -> LocalSharingSnapshot {
        let viewer_count = self
            .live_peers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .peers
            .len() as u32;
        let iroh = self.iroh_info();
        LocalSharingSnapshot {
            sharing: true,
            bind_address: Some(self.address),
            pairing_code: Some(self.pairing_code.clone()),
            view_only: self.view_only,
            display_label: self.display_summary.clone(),
            suppress_heartbeat: false,
            privacy_screen: self.privacy_screen,
            viewer_count,
            service_mode: Some("service".to_owned()),
            encoder: None,
            iroh_endpoint_id: iroh.as_ref().map(|i| i.endpoint_id.clone()),
            iroh_relay_url: iroh.as_ref().and_then(|i| i.relay_url.clone()),
            iroh_direct_addrs: iroh.map(|i| i.direct_addrs).unwrap_or_default(),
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
    fn start(
        account_server: Option<String>,
        initial_sharing: LocalSharingSnapshot,
        control_handler: Option<Arc<dyn HostControlHandler>>,
        controller_weak: Weak<HeadlessServiceController>,
    ) -> Self {
        let wake = Arc::new(Notify::new());
        let runtime = AccountRuntime::start_with_control(
            account_server,
            initial_sharing,
            wake,
            control_handler,
        );
        let state = Arc::new(Mutex::new(LiveAccountState {
            logged_in: runtime.initial_user().is_some(),
            user: runtime.initial_user().map(|u| u.username.clone()),
            server: Some(runtime.initial_server_url().to_owned()),
            error: None,
            relay_info: runtime.relay_info(),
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
                    let mut relay_update: Option<RelayInfoResponse> = None;
                    {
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
                                guard.relay_info = RelayInfoResponse::default();
                            }
                            AccountEvent::RelayInfoUpdated(info) => {
                                guard.relay_info = info.clone();
                                relay_update = Some(info);
                            }
                            AccountEvent::TotpRequired(err)
                            | AccountEvent::AuthError(err)
                            | AccountEvent::ActionError(err) => {
                                guard.error = Some(err);
                            }
                            AccountEvent::AuthBusy(_)
                            | AccountEvent::DevicesUpdated(_)
                            | AccountEvent::DevicesSyncFailed(_)
                            | AccountEvent::DeviceRemoved(_) => {}
                        }
                    }
                    if let Some(info) = relay_update
                        && let Some(ctrl) = controller_weak.upgrade()
                    {
                        ctrl.on_relay_info_updated(info);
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

    fn relay_info(&self) -> RelayInfoResponse {
        self.runtime.relay_info()
    }

    fn update_sharing(&self, snapshot: LocalSharingSnapshot) {
        self.runtime.update_sharing(snapshot);
    }

    fn record_audit(&self, event: RecordAuditEventRequest) {
        self.runtime.record_audit(event);
    }

    fn notify_control_snapshot(&self) {
        self.runtime.notify_control_snapshot();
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
        // AccountRuntime drop closes the event sender; let the drain thread exit naturally.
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
    self_weak: Weak<HeadlessServiceController>,
}

pub(crate) struct HeadlessServiceController {
    inner: Mutex<ManagedHostInner>,
    pending_approvals: Arc<PendingApprovalRegistry>,
    approval_timeout: Duration,
    shutdown_requested: AtomicBool,
}

struct WeakControllerControlHandler(Weak<HeadlessServiceController>);

impl HostControlHandler for WeakControllerControlHandler {
    fn current_snapshot(&self, device_id: &str) -> HostControlSnapshot {
        self.0
            .upgrade()
            .map(|ctrl| ctrl.control_snapshot(device_id))
            .unwrap_or_else(|| HostControlSnapshot {
                device_id: device_id.to_owned(),
                ..Default::default()
            })
    }

    fn execute_command(
        &self,
        device_id: &str,
        request_id: &str,
        command: ServerToHostCommand,
    ) -> HostCommandOutcome {
        let Some(ctrl) = self.0.upgrade() else {
            return HostCommandOutcome::CommandResult {
                ok: false,
                message: Some("Host controller is shutting down.".to_owned()),
                snapshot: None,
            };
        };
        ctrl.execute_remote_command(device_id, request_id, command)
    }

    fn start_approval(
        &self,
        _device_id: &str,
        request_id: String,
        viewer_label: String,
        permission: String,
        source_ip: Option<String>,
    ) -> Option<tokio::sync::oneshot::Receiver<HostCommandOutcome>> {
        let ctrl = self.0.upgrade()?;
        Some(ctrl.start_approval(request_id, viewer_label, permission, source_ip))
    }
}

impl HeadlessServiceController {
    fn new_arc(
        config: ServiceConfig,
        config_path: Option<PathBuf>,
        ipc_endpoint: String,
        start_sharing: bool,
    ) -> Result<Arc<Self>> {
        let controller = Arc::new_cyclic(|weak| Self {
            inner: Mutex::new(ManagedHostInner {
                config,
                config_path,
                ipc_endpoint,
                active: None,
                account: None,
                last_error: None,
                self_weak: weak.clone(),
            }),
            pending_approvals: Arc::new(PendingApprovalRegistry::default()),
            approval_timeout: DEFAULT_HOST_APPROVAL_TIMEOUT,
            shutdown_requested: AtomicBool::new(false),
        });

        let mut guard = controller
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let weak = guard.self_weak.clone();
        if start_sharing {
            let headless_cfg = guard.config.to_headless_config();
            guard.active = Some(ActiveHostSlot::start(&headless_cfg, None, weak.clone())?);
        }
        let initial_sharing = guard
            .active
            .as_ref()
            .map(ActiveHostSlot::local_sharing_snapshot)
            .unwrap_or_else(idle_service_sharing_snapshot);
        let control_handler: Arc<dyn HostControlHandler> =
            Arc::new(WeakControllerControlHandler(weak.clone()));
        guard.account = Some(AccountHolder::start(
            guard.config.account_server.clone(),
            initial_sharing,
            Some(control_handler),
            weak,
        ));
        drop(guard);
        Ok(controller)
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
        build_snapshot(&guard, &self.pending_approvals)
    }

    pub(crate) fn start_approval(
        &self,
        request_id: String,
        viewer_label: String,
        permission: String,
        source_ip: Option<String>,
    ) -> tokio::sync::oneshot::Receiver<HostCommandOutcome> {
        self.pending_approvals.start_approval_oneshot(
            request_id,
            viewer_label,
            permission,
            source_ip,
            self.approval_timeout,
        )
    }

    pub(crate) fn control_snapshot(&self, device_id: &str) -> HostControlSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        build_control_snapshot(&guard, device_id)
    }

    fn on_peers_updated(&self) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snap = guard
            .active
            .as_ref()
            .map(ActiveHostSlot::local_sharing_snapshot)
            .unwrap_or_else(idle_service_sharing_snapshot);
        if let Some(account) = guard.account.as_ref() {
            account.update_sharing(snap);
            account.notify_control_snapshot();
        }
    }

    fn on_relay_info_updated(&self, info: RelayInfoResponse) {
        let Some(cfg) = iroh_host_config_from_relay_info(&info) else {
            return;
        };
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(host) = guard.active.as_ref().and_then(|slot| slot.host.as_ref()) {
            host.configure_iroh(cfg);
        }
    }

    fn record_audit_event(&self, event: RecordAuditEventRequest) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(account) = guard.account.as_ref() {
            account.record_audit(event);
        }
    }

    fn on_host_slot_exited(&self, slot_id: u64) {
        let mut stale = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.active.as_ref().is_some_and(|s| s.slot_id == slot_id) {
                let mut slot = guard.active.take();
                if let Some(slot) = slot.as_mut() {
                    // We are executing on this slot's `events_thread`; never self-join.
                    slot.events_thread = None;
                }
                if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(idle_service_sharing_snapshot());
                    account.notify_control_snapshot();
                }
                slot
            } else {
                None
            }
        };
        drop(stale.take());
    }

    fn restart_active_slot(
        &self,
        old_active: Option<ActiveHostSlot>,
        headless_cfg: HeadlessConfig,
        initial_iroh: Option<IrohHostConfig>,
        self_weak: Weak<HeadlessServiceController>,
    ) -> ServiceResponse {
        // Drop the previous slot outside `self.inner` so `events_thread.join()` can
        // safely call `record_audit_event` / `on_peers_updated` without deadlocking.
        drop(old_active);
        let started = ActiveHostSlot::start(&headless_cfg, initial_iroh, self_weak);
        let mut replaced: Option<ActiveHostSlot> = None;
        let resp = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match started {
                Ok(slot) => {
                    let sharing_snap = slot.local_sharing_snapshot();
                    guard.last_error = None;
                    replaced = guard.active.replace(slot);
                    if let Some(account) = guard.account.as_ref() {
                        account.update_sharing(sharing_snap);
                        account.notify_control_snapshot();
                    }
                    ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals))
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    guard.last_error = Some(msg.clone());
                    if let Some(account) = guard.account.as_ref() {
                        account.update_sharing(idle_service_sharing_snapshot());
                        account.notify_control_snapshot();
                    }
                    ServiceResponse::err(msg, Some(build_snapshot(&guard, &self.pending_approvals)))
                }
            }
        };
        drop(replaced);
        resp
    }

    pub(crate) fn shutdown(&self) {
        self.pending_approvals
            .clear_all("Host service is shutting down.");
        // Extract and drop `active` before tearing down `account` and while NOT holding
        // `self.inner` so `events_thread.join()` can flush `session_disconnected` audit
        // events without deadlocking on `self.inner`.
        let old_active = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(account) = guard.account.as_ref() {
                account.update_sharing(idle_service_sharing_snapshot());
            }
            guard.active.take()
        };
        drop(old_active);
        let old_account = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.account.take()
        };
        drop(old_account);
    }

    pub(crate) fn execute_remote_command(
        &self,
        device_id: &str,
        _envelope_request_id: &str,
        command: ServerToHostCommand,
    ) -> HostCommandOutcome {
        match command {
            ServerToHostCommand::StartShare { view_only } => {
                let req = if let Some(vo) = view_only {
                    let mut cfg = {
                        let guard = self
                            .inner
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.config.clone()
                    };
                    cfg.view_only = vo;
                    ServiceRequest::StartShare { config: Some(cfg) }
                } else {
                    ServiceRequest::StartShare { config: None }
                };
                let resp = self.handle_request(req);
                HostCommandOutcome::CommandResult {
                    ok: resp.ok,
                    message: resp.error,
                    snapshot: Some(self.control_snapshot(device_id)),
                }
            }
            ServerToHostCommand::StopShare => {
                let resp = self.handle_request(ServiceRequest::StopShare);
                HostCommandOutcome::CommandResult {
                    ok: resp.ok,
                    message: resp.error,
                    snapshot: Some(self.control_snapshot(device_id)),
                }
            }
            ServerToHostCommand::RotatePairingCode => {
                let resp = self.handle_request(ServiceRequest::RotatePairingCode);
                HostCommandOutcome::CommandResult {
                    ok: resp.ok,
                    message: resp.error,
                    snapshot: Some(self.control_snapshot(device_id)),
                }
            }
            ServerToHostCommand::SetControlMode { view_only } => {
                let mut cfg = {
                    let guard = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.config.clone()
                };
                cfg.view_only = view_only;
                let resp = self.handle_request(ServiceRequest::UpdateConfig {
                    config: cfg,
                    restart_if_sharing: false,
                });
                HostCommandOutcome::CommandResult {
                    ok: resp.ok,
                    message: resp.error,
                    snapshot: Some(self.control_snapshot(device_id)),
                }
            }
            ServerToHostCommand::SetPrivacyScreen { enabled } => {
                let resp = self.handle_request(ServiceRequest::SetPrivacyScreen { enabled });
                HostCommandOutcome::CommandResult {
                    ok: resp.ok,
                    message: resp.error,
                    snapshot: Some(self.control_snapshot(device_id)),
                }
            }
            ServerToHostCommand::DisconnectPeer { peer_id } => {
                let resp = self.handle_request(ServiceRequest::DisconnectPeer { address: peer_id });
                HostCommandOutcome::CommandResult {
                    ok: resp.ok,
                    message: resp.error,
                    snapshot: Some(self.control_snapshot(device_id)),
                }
            }
            ServerToHostCommand::GetSnapshot => HostCommandOutcome::CommandResult {
                ok: true,
                message: None,
                snapshot: Some(self.control_snapshot(device_id)),
            },
            ServerToHostCommand::SendWol {
                mac_address,
                broadcast_addr,
            } => match send_wol_packet(&mac_address, broadcast_addr.as_deref()) {
                Ok(normalized_mac) => HostCommandOutcome::CommandResult {
                    ok: true,
                    message: Some(format!(
                        "Sent Wake-on-LAN magic packet for {normalized_mac}."
                    )),
                    snapshot: Some(self.control_snapshot(device_id)),
                },
                Err(err) => HostCommandOutcome::CommandResult {
                    ok: false,
                    message: Some(format!("{err:#}")),
                    snapshot: Some(self.control_snapshot(device_id)),
                },
            },
            ServerToHostCommand::RequestApproval {
                request_id,
                viewer_label,
                permission,
                source_ip,
            } => self.pending_approvals.wait_for_approval_blocking(
                request_id,
                viewer_label,
                permission,
                source_ip,
                self.approval_timeout,
            ),
            ServerToHostCommand::RequestRelaySession {
                session_id,
                relay_addr,
                ..
            } => match self.ensure_iroh_relay_ready(&session_id, &relay_addr) {
                Ok(msg) => HostCommandOutcome::CommandResult {
                    ok: true,
                    message: Some(msg),
                    snapshot: Some(self.control_snapshot(device_id)),
                },
                Err(err) => HostCommandOutcome::CommandResult {
                    ok: false,
                    message: Some(format!("{err:#}")),
                    snapshot: Some(self.control_snapshot(device_id)),
                },
            },
            ServerToHostCommand::WebRtcOffer {
                offer_sdp,
                pairing_code,
                width,
                height,
                max_fps,
                codec,
                bitrate_mbps,
                view_only,
                ice_servers,
            } => {
                // Clone the lightweight offer submitter and drop `self.inner` BEFORE waiting on
                // the live Host so `HostEvent::PeersChanged` callbacks never deadlock on `inner`.
                let submitter = {
                    let guard = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard
                        .active
                        .as_ref()
                        .and_then(|slot| slot.host.as_ref())
                        .map(sharing::Host::webrtc_offer_submitter)
                };
                let Some(submitter) = submitter else {
                    return HostCommandOutcome::WebRtcAnswer(HostWebRtcAnswer {
                        ok: false,
                        status_code: Some(503),
                        error: Some("Host is not currently sharing.".to_owned()),
                        ..Default::default()
                    });
                };
                let req = WebRtcOfferRequest {
                    code: pairing_code,
                    sdp: offer_sdp,
                    width,
                    height,
                    max_fps,
                    codec,
                    bitrate_mbps,
                    view_only,
                    ice_servers,
                    allow_public_peers: true,
                };
                let peer_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
                match submitter.submit_offer(req, peer_addr) {
                    Ok(resp) => HostCommandOutcome::WebRtcAnswer(HostWebRtcAnswer {
                        ok: true,
                        answer_sdp: Some(resp.sdp),
                        width: Some(u32::from(resp.format.width)),
                        height: Some(u32::from(resp.format.height)),
                        fps: Some(resp.format.fps),
                        codec: Some(resp.format.codec),
                        hdr: Some(resp.format.hdr),
                        can_control: Some(resp.can_control),
                        status_code: Some(200),
                        error: None,
                    }),
                    Err(err) => HostCommandOutcome::WebRtcAnswer(HostWebRtcAnswer {
                        ok: false,
                        status_code: Some(err.status),
                        error: Some(err.message),
                        ..Default::default()
                    }),
                }
            }
        }
    }

    fn ensure_iroh_relay_ready(&self, session_id: &str, relay_addr_raw: &str) -> Result<String> {
        let desired_cfg = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(slot) = guard.active.as_ref() else {
                bail!("Host is not currently sharing.");
            };
            let relay_info = guard
                .account
                .as_ref()
                .map(AccountHolder::relay_info)
                .unwrap_or_default();
            let cfg = resolve_iroh_host_config_for_relay_request(relay_addr_raw, &relay_info);
            if let Some(host) = slot.host.as_ref() {
                let needs_reconfigure = match slot.iroh_info() {
                    None => true,
                    Some(ref current) => {
                        cfg.relay_url.is_some() && current.relay_url != cfg.relay_url
                    }
                };
                if needs_reconfigure {
                    host.configure_iroh(cfg.clone());
                }
            }
            cfg
        };

        let deadline = Instant::now() + IROH_READY_WAIT_TIMEOUT;
        let ready = loop {
            let current = {
                let guard = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(slot) = guard.active.as_ref() else {
                    bail!("Host stopped sharing while preparing iroh relay session.");
                };
                slot.iroh_info()
            };
            if let Some(info) = current
                && (desired_cfg.relay_url.is_none()
                    || info.relay_url == desired_cfg.relay_url
                    || Instant::now() >= deadline)
            {
                break Some(info);
            }
            if Instant::now() >= deadline {
                break None;
            }
            thread::sleep(IROH_READY_POLL_INTERVAL);
        };

        let info = ready.ok_or_else(|| {
            anyhow!(
                "Timed out waiting for host iroh endpoint to initialize for session {session_id}."
            )
        })?;
        self.on_peers_updated();
        Ok(format!(
            "Host iroh endpoint ready for relay session {session_id}: {}",
            info.endpoint_id
        ))
    }

    pub(crate) fn handle_request(&self, req: ServiceRequest) -> ServiceResponse {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let self_weak = guard.self_weak.clone();
        match req {
            ServiceRequest::GetSnapshot => {
                ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals))
            }
            ServiceRequest::StartShare { config } => {
                if let Some(next_cfg) = config {
                    guard.config = next_cfg;
                    persist_config_best_effort(&guard.config, guard.config_path.as_deref());
                } else if guard.active.is_some() {
                    return ServiceResponse::ok_snapshot(build_snapshot(
                        &guard,
                        &self.pending_approvals,
                    ));
                }
                let old_active = guard.active.take();
                let headless_cfg = guard.config.to_headless_config();
                let initial_iroh = initial_iroh_from_account(guard.account.as_ref());
                drop(guard);
                self.restart_active_slot(old_active, headless_cfg, initial_iroh, self_weak)
            }
            ServiceRequest::StopShare => {
                let old_active = guard.active.take();
                guard.last_error = None;
                if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(idle_service_sharing_snapshot());
                    account.notify_control_snapshot();
                }
                let resp =
                    ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals));
                drop(guard);
                drop(old_active);
                resp
            }
            ServiceRequest::RotatePairingCode => {
                if guard.active.is_none() {
                    return ServiceResponse::err(
                        "Host is not currently sharing",
                        Some(build_snapshot(&guard, &self.pending_approvals)),
                    );
                }
                let old_active = guard.active.take();
                let headless_cfg = guard.config.to_headless_config();
                let initial_iroh = initial_iroh_from_account(guard.account.as_ref());
                drop(guard);
                self.restart_active_slot(old_active, headless_cfg, initial_iroh, self_weak)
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
                if let Some(account) = guard.account.as_ref() {
                    account.notify_control_snapshot();
                }
                ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals))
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
                let sharing_snap = guard
                    .active
                    .as_ref()
                    .map(ActiveHostSlot::local_sharing_snapshot)
                    .unwrap_or_else(idle_service_sharing_snapshot);
                if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(sharing_snap);
                }
                ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals))
            }
            ServiceRequest::DisconnectPeer { address } => {
                let Some(slot) = guard.active.as_ref() else {
                    return ServiceResponse::err(
                        "Host is not currently sharing",
                        Some(build_snapshot(&guard, &self.pending_approvals)),
                    );
                };
                let peers_snapshot = slot
                    .live_peers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .peers
                    .clone();
                if let Some(target_addr) =
                    address.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && !peers_snapshot.iter().any(|p| p.address == target_addr)
                {
                    return ServiceResponse::err(
                        format!("Connected peer {target_addr} not found"),
                        Some(build_snapshot(&guard, &self.pending_approvals)),
                    );
                }
                if peers_snapshot.is_empty() {
                    return ServiceResponse::ok_snapshot(build_snapshot(
                        &guard,
                        &self.pending_approvals,
                    ));
                }
                // Cycle host listener cleanly so active peer session(s) are disconnected immediately.
                let old_active = guard.active.take();
                let headless_cfg = guard.config.to_headless_config();
                let initial_iroh = initial_iroh_from_account(guard.account.as_ref());
                drop(guard);
                self.restart_active_slot(old_active, headless_cfg, initial_iroh, self_weak)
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

                let mut replaced_active: Option<ActiveHostSlot> = None;
                let mut guard = if guard.active.is_some() && needs_restart {
                    let old_active = guard.active.take();
                    let headless_cfg = guard.config.to_headless_config();
                    let initial_iroh = initial_iroh_from_account(guard.account.as_ref());
                    drop(guard);
                    drop(old_active);
                    let started =
                        ActiveHostSlot::start(&headless_cfg, initial_iroh, self_weak.clone());
                    let mut guard = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match started {
                        Ok(slot) => {
                            guard.last_error = None;
                            replaced_active = guard.active.replace(slot);
                        }
                        Err(err) => {
                            let msg = format!("{err:#}");
                            guard.last_error = Some(msg.clone());
                            if let Some(account) = guard.account.as_ref() {
                                account.update_sharing(idle_service_sharing_snapshot());
                                account.notify_control_snapshot();
                            }
                            let resp = ServiceResponse::err(
                                msg,
                                Some(build_snapshot(&guard, &self.pending_approvals)),
                            );
                            drop(guard);
                            return resp;
                        }
                    }
                    guard
                } else {
                    if guard.active.is_some() {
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
                    guard
                };

                let sharing_snap = guard
                    .active
                    .as_ref()
                    .map(ActiveHostSlot::local_sharing_snapshot)
                    .unwrap_or_else(idle_service_sharing_snapshot);
                let mut old_account: Option<AccountHolder> = None;
                if account_changed {
                    let account_server = guard.config.account_server.clone();
                    let control_handler: Arc<dyn HostControlHandler> =
                        Arc::new(WeakControllerControlHandler(self_weak.clone()));
                    old_account = guard.account.replace(AccountHolder::start(
                        account_server,
                        sharing_snap,
                        Some(control_handler),
                        self_weak,
                    ));
                } else if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(sharing_snap);
                    account.notify_control_snapshot();
                }

                let resp =
                    ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals));
                drop(guard);
                drop(replaced_active);
                drop(old_account);
                resp
            }
            ServiceRequest::ReloadAccount => {
                let sharing_snap = guard
                    .active
                    .as_ref()
                    .map(ActiveHostSlot::local_sharing_snapshot)
                    .unwrap_or_else(idle_service_sharing_snapshot);
                let account_server = guard.config.account_server.clone();
                let control_handler: Arc<dyn HostControlHandler> =
                    Arc::new(WeakControllerControlHandler(self_weak.clone()));
                let old_account = guard.account.replace(AccountHolder::start(
                    account_server,
                    sharing_snap,
                    Some(control_handler),
                    self_weak,
                ));
                let resp =
                    ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals));
                drop(guard);
                drop(old_account);
                resp
            }
            ServiceRequest::SyncAccount { storage } => {
                let account_path = match guard
                    .config
                    .config_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(dir) => PathBuf::from(dir).join("account.json"),
                    None => match AccountStorage::default_path() {
                        Ok(path) => path,
                        Err(err) => {
                            return ServiceResponse::err(
                                format!("Could not resolve service account path: {err:#}"),
                                Some(build_snapshot(&guard, &self.pending_approvals)),
                            );
                        }
                    },
                };
                let existing = load_existing_account_storage(&account_path);
                let merged = apply_synced_account_storage(existing.as_ref(), storage);
                if let Err(err) = merged.save_to(&account_path) {
                    return ServiceResponse::err(
                        format!("Could not save service account storage: {err:#}"),
                        Some(build_snapshot(&guard, &self.pending_approvals)),
                    );
                }
                if !merged.server_url.trim().is_empty()
                    && guard.config.account_server.as_deref() != Some(merged.server_url.as_str())
                {
                    guard.config.account_server = Some(merged.server_url.clone());
                    persist_config_best_effort(&guard.config, guard.config_path.as_deref());
                }
                let sharing_snap = guard
                    .active
                    .as_ref()
                    .map(ActiveHostSlot::local_sharing_snapshot)
                    .unwrap_or_else(idle_service_sharing_snapshot);
                let account_server = guard.config.account_server.clone();
                let control_handler: Arc<dyn HostControlHandler> =
                    Arc::new(WeakControllerControlHandler(self_weak.clone()));
                let old_account = guard.account.replace(AccountHolder::start(
                    account_server,
                    sharing_snap,
                    Some(control_handler),
                    self_weak,
                ));
                let resp =
                    ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals));
                drop(guard);
                drop(old_account);
                resp
            }
            ServiceRequest::RespondApproval {
                request_id,
                approved,
                view_only,
            } => match self
                .pending_approvals
                .respond(&request_id, approved, view_only)
            {
                Ok((_req, resolution)) => {
                    if resolution.approved && resolution.view_only {
                        if let Some(slot) = guard.active.as_mut() {
                            slot.view_only = true;
                            if let Some(host) = slot.host.as_ref() {
                                host.set_view_only(true);
                            }
                            let sharing_snap = slot.local_sharing_snapshot();
                            if let Some(account) = guard.account.as_ref() {
                                account.update_sharing(sharing_snap);
                                account.notify_control_snapshot();
                            }
                        } else {
                            guard.config.view_only = true;
                            if let Some(account) = guard.account.as_ref() {
                                account.notify_control_snapshot();
                            }
                        }
                    }
                    ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals))
                }
                Err(err) => {
                    ServiceResponse::err(err, Some(build_snapshot(&guard, &self.pending_approvals)))
                }
            },
            ServiceRequest::Shutdown => {
                self.shutdown_requested.store(true, Ordering::Release);
                ServiceResponse::ok_snapshot(build_snapshot(&guard, &self.pending_approvals))
            }
        }
    }
}

impl HostServiceHandler for HeadlessServiceController {
    fn handle(&self, req: ServiceRequest) -> ServiceResponse {
        self.handle_request(req)
    }
}

fn idle_service_sharing_snapshot() -> LocalSharingSnapshot {
    LocalSharingSnapshot {
        service_mode: Some("service".to_owned()),
        ..Default::default()
    }
}

fn initial_iroh_from_account(account: Option<&AccountHolder>) -> Option<IrohHostConfig> {
    let info = account?.relay_info();
    iroh_host_config_from_relay_info(&info)
}

fn resolve_iroh_host_config_for_relay_request(
    relay_addr_raw: &str,
    cached_relay_info: &RelayInfoResponse,
) -> IrohHostConfig {
    let trimmed = relay_addr_raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return IrohHostConfig::with_relay_url(trimmed.to_owned());
    }
    iroh_host_config_from_relay_info(cached_relay_info).unwrap_or_default()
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

fn build_control_snapshot(state: &ManagedHostInner, device_id: &str) -> HostControlSnapshot {
    match &state.active {
        Some(slot) => {
            let live = slot
                .live_peers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let active_viewers = live.peers.len() as u32;
            drop(live);
            let iroh = slot.iroh_info();
            HostControlSnapshot {
                device_id: device_id.to_owned(),
                sharing: true,
                view_only: slot.view_only,
                privacy_screen: slot.privacy_screen,
                host_address: resolve_heartbeat_address(Some(slot.address)),
                pairing_code: Some(slot.pairing_code.clone()),
                display_label: slot.display_summary.clone(),
                active_viewers,
                metrics: Some(collect_device_metrics(
                    active_viewers,
                    Some("service"),
                    None,
                )),
                iroh_endpoint_id: iroh.as_ref().map(|i| i.endpoint_id.clone()),
                iroh_relay_url: iroh.as_ref().and_then(|i| i.relay_url.clone()),
                iroh_direct_addrs: iroh.map(|i| i.direct_addrs).unwrap_or_default(),
            }
        }
        None => HostControlSnapshot {
            device_id: device_id.to_owned(),
            sharing: false,
            view_only: state.config.view_only,
            privacy_screen: state.config.privacy_screen,
            host_address: resolve_heartbeat_address(None),
            pairing_code: None,
            display_label: String::new(),
            active_viewers: 0,
            metrics: Some(collect_device_metrics(0, Some("service"), None)),
            iroh_endpoint_id: None,
            iroh_relay_url: None,
            iroh_direct_addrs: Vec::new(),
        },
    }
}

fn build_snapshot(
    state: &ManagedHostInner,
    pending_approvals: &PendingApprovalRegistry,
) -> HostServiceSnapshot {
    let lan_addresses: Vec<String> = local_interface_addresses()
        .into_iter()
        .map(|iface| iface.ip.to_string())
        .collect();
    let (account_logged_in, account_user, account_server, account_error) = state
        .account
        .as_ref()
        .map(AccountHolder::snapshot_state)
        .unwrap_or((false, None, state.config.account_server.clone(), None));
    let pending_approvals = pending_approvals.pending_requests();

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
                pending_approvals,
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
            pending_approvals,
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
        let controller =
            HeadlessServiceController::new_arc(config, config_path, endpoint_label, start_sharing)?;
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
pub fn run_headless_host_with_service_config(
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
pub fn run_headless_service(
    config: ServiceConfig,
    config_path: Option<PathBuf>,
    ipc_endpoint: IpcEndpoint,
    stop_flag: Option<&AtomicBool>,
) -> Result<()> {
    let running =
        RunningHeadlessHost::start_managed(config, config_path, Some(ipc_endpoint), true)?;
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

pub fn run_headless_host(startup: &StartupOptions) -> Result<()> {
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
                let label =
                    i18n::fmt_main_display_size(u32::from(format.width), u32::from(format.height));
                return Ok((
                    HostDisplayTarget::Fixed {
                        display_id: 0,
                        format,
                    },
                    label,
                ));
            }
            match display::open_existing(source).and_then(|monitor| {
                let format = codec::desktop_format(&monitor, false)?;
                let display_id = monitor.id()?;
                Ok((monitor, format, display_id))
            }) {
                Ok((monitor, format, display_id)) => {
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
                Err(error)
                    if matches!(source, DisplaySource::Primary)
                        && display::virtual_display_supported().is_ok() =>
                {
                    eprintln!(
                        "Primary display unavailable ({error:#}); falling back to virtual display."
                    );
                    Ok((
                        HostDisplayTarget::Virtual(VirtualResolution::Adaptive),
                        t.virtual_display_match_viewer.to_string(),
                    ))
                }
                Err(error) => Err(error),
            }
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

/// Returns `true` when a finished host session error describes a normal or
/// transient remote peer disconnect rather than a persistent host failure.
pub fn is_transient_peer_disconnect(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "connection lost",
        "timed out",
        "connection closed",
        "application closed",
        "aborted by peer",
        "reset by peer",
        "broken pipe",
        "unexpected eof",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn spawn_event_drain_thread(
    slot_id: u64,
    events: Receiver<HostEvent>,
    live_peers: Arc<Mutex<LivePeerState>>,
    controller_weak: Weak<HeadlessServiceController>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("headless-host-events".into())
        .spawn(move || {
            let mut connected_at: HashMap<SocketAddr, Instant> = HashMap::new();
            for event in events {
                match event {
                    HostEvent::PeersChanged {
                        peers,
                        controller,
                        active_format,
                    } => {
                        eprintln!("Headless host peers connected: {}", peers.len());
                        let now = Instant::now();
                        let mut newly_connected = Vec::new();
                        for &addr in &peers {
                            if !connected_at.contains_key(&addr) {
                                connected_at.insert(addr, now);
                                newly_connected.push(addr);
                            }
                        }
                        let mut disconnected = Vec::new();
                        connected_at.retain(|addr, started| {
                            if peers.contains(addr) {
                                true
                            } else {
                                disconnected.push((*addr, started.elapsed().as_millis() as u64));
                                false
                            }
                        });

                        {
                            let mut guard = live_peers
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if !newly_connected.is_empty() {
                                guard.last_error = None;
                            }
                            guard.peers = peers
                                .into_iter()
                                .map(|addr: SocketAddr| PeerSessionInfo {
                                    address: addr.to_string(),
                                    is_controller: controller == Some(addr),
                                })
                                .collect();
                            guard.active_format = active_format;
                        }

                        if let Some(ctrl) = controller_weak.upgrade() {
                            ctrl.on_peers_updated();
                            for addr in newly_connected {
                                ctrl.record_audit_event(RecordAuditEventRequest {
                                    event_type: "session_connected".to_owned(),
                                    protocol: Some("quic".to_owned()),
                                    duration_ms: None,
                                    details: Some(serde_json::json!({
                                        "peer_address": addr.to_string(),
                                        "is_controller": controller == Some(addr),
                                    })),
                                });
                            }
                            for (addr, duration_ms) in disconnected {
                                ctrl.record_audit_event(RecordAuditEventRequest {
                                    event_type: "session_disconnected".to_owned(),
                                    protocol: Some("quic".to_owned()),
                                    duration_ms: Some(duration_ms),
                                    details: Some(serde_json::json!({
                                        "peer_address": addr.to_string(),
                                    })),
                                });
                            }
                        }
                    }
                    HostEvent::Finished(Err(err)) => {
                        let msg = format!("{err:#}");
                        eprintln!("Headless session error: {msg}");
                        if !is_transient_peer_disconnect(&msg) {
                            let mut guard = live_peers
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.last_error = Some(msg);
                        }
                    }
                    HostEvent::Stopped => {
                        break;
                    }
                    HostEvent::IrohReady(info) => {
                        {
                            let mut guard = live_peers
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.iroh = Some(info);
                        }
                        if let Some(ctrl) = controller_weak.upgrade() {
                            ctrl.on_peers_updated();
                        }
                    }
                    HostEvent::Finished(Ok(())) => {
                        let mut guard = live_peers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.last_error = None;
                    }
                    HostEvent::ClipboardFiles(paths) => {
                        let _ = crate::clipboard::write_clipboard_files(&paths);
                    }
                    HostEvent::Clipboard(_)
                    | HostEvent::FileReceived(_)
                    | HostEvent::FileDropDelivered(_) => {}
                }
            }
            if let Some(ctrl) = controller_weak.upgrade() {
                for (addr, started) in connected_at.drain() {
                    ctrl.record_audit_event(RecordAuditEventRequest {
                        event_type: "session_disconnected".to_owned(),
                        protocol: Some("quic".to_owned()),
                        duration_ms: Some(started.elapsed().as_millis() as u64),
                        details: Some(serde_json::json!({
                            "peer_address": addr.to_string(),
                            "reason": "host_stopped",
                        })),
                    });
                }
                // If the host thread exited unexpectedly while this slot is still registered as
                // active, clear stale state so heartbeats never advertise a dead iroh endpoint.
                ctrl.on_host_slot_exited(slot_id);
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
    use remoters_core::account::RelayInfoResponse;

    use super::{
        is_transient_peer_disconnect, resolve_iroh_host_config_for_relay_request,
        service_config_from_startup,
    };
    use crate::{cli::StartupOptions, host_service::ServiceConfig};

    #[test]
    fn resolve_iroh_host_config_for_relay_request_handles_custom_and_default() {
        let cached = RelayInfoResponse {
            enabled: true,
            mode: "iroh".to_owned(),
            relay_addr: None,
            iroh_relay_url: Some("https://relay.cached.example".to_owned()),
        };

        let explicit = resolve_iroh_host_config_for_relay_request(
            "  https://relay.override.example  ",
            &cached,
        );
        assert_eq!(
            explicit.relay_url.as_deref(),
            Some("https://relay.override.example")
        );
        assert!(!explicit.use_n0_defaults);

        let from_cached = resolve_iroh_host_config_for_relay_request("", &cached);
        assert_eq!(
            from_cached.relay_url.as_deref(),
            Some("https://relay.cached.example")
        );
        assert!(!from_cached.use_n0_defaults);

        let fallback_n0 = resolve_iroh_host_config_for_relay_request(
            "192.0.2.1:47822",
            &RelayInfoResponse::default(),
        );
        assert!(fallback_n0.relay_url.is_none());
        assert!(fallback_n0.use_n0_defaults);
    }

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
        assert_eq!(
            merged.account_server.as_deref(),
            Some("http://10.0.0.1:8787")
        );
        assert_eq!(merged.config_dir.as_deref(), Some("/var/lib/remoters"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_controller(
        timeout: std::time::Duration,
    ) -> std::sync::Arc<super::HeadlessServiceController> {
        std::sync::Arc::new_cyclic(|weak| super::HeadlessServiceController {
            inner: std::sync::Mutex::new(super::ManagedHostInner {
                config: ServiceConfig::default(),
                config_path: None,
                ipc_endpoint: "test".to_owned(),
                active: None,
                account: None,
                last_error: None,
                self_weak: weak.clone(),
            }),
            pending_approvals: std::sync::Arc::new(
                crate::host_service::PendingApprovalRegistry::default(),
            ),
            approval_timeout: timeout,
            shutdown_requested: std::sync::atomic::AtomicBool::new(false),
        })
    }

    #[test]
    fn headless_controller_approval_approve_downgrade_deny_timeout_and_nonblocking() {
        use crate::{
            account_runtime::HostCommandOutcome,
            host_service::{APPROVAL_TIMEOUT_REASON, APPROVAL_VIEW_ONLY_REASON, ServiceRequest},
        };
        use remoters_core::account::ServerToHostCommand;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let ctrl = test_controller(std::time::Duration::from_secs(5));

        // 1. Register approval asynchronously; verify snapshot exposes it and other commands are NOT blocked.
        let rx_ctrl = rt.block_on(async {
            ctrl.start_approval(
                "req-1".into(),
                "@bob".into(),
                "control".into(),
                Some("192.0.2.42".into()),
            )
        });
        let snap = ctrl.snapshot();
        assert_eq!(snap.pending_approvals.len(), 1);
        assert_eq!(snap.pending_approvals[0].requester, "@bob");
        assert_eq!(
            snap.pending_approvals[0].source_ip.as_deref(),
            Some("192.0.2.42")
        );

        // Concurrent GetSnapshot remote command completes immediately while approval is pending.
        let non_blocking =
            ctrl.execute_remote_command("dev-1", "env-snap", ServerToHostCommand::GetSnapshot);
        assert!(matches!(
            non_blocking,
            HostCommandOutcome::CommandResult { ok: true, .. }
        ));

        // Approve control via ServiceRequest::RespondApproval.
        let resp = ctrl.handle_request(ServiceRequest::RespondApproval {
            request_id: "req-1".into(),
            approved: true,
            view_only: false,
        });
        assert!(resp.ok);
        assert!(resp.snapshot.unwrap().pending_approvals.is_empty());
        let outcome = rt.block_on(rx_ctrl).unwrap();
        assert!(matches!(
            outcome,
            HostCommandOutcome::ApprovalDecision {
                approved: true,
                reason: None,
                ..
            }
        ));

        // 2. Downgrade to view_only updates controller view_only flag.
        let rx_vo = rt.block_on(async {
            ctrl.start_approval(
                "req-2".into(),
                "@alice".into(),
                "control".into(),
                Some("192.0.2.43".into()),
            )
        });
        let resp = ctrl.handle_request(ServiceRequest::RespondApproval {
            request_id: "req-2".into(),
            approved: true,
            view_only: true,
        });
        assert!(resp.ok);
        let snap_after = resp.snapshot.unwrap();
        assert!(snap_after.view_only);
        assert!(snap_after.pending_approvals.is_empty());
        let outcome_vo = rt.block_on(rx_vo).unwrap();
        match outcome_vo {
            HostCommandOutcome::ApprovalDecision {
                approved, reason, ..
            } => {
                assert!(approved);
                assert_eq!(reason.as_deref(), Some(APPROVAL_VIEW_ONLY_REASON));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // 3. Deny via ServiceRequest::RespondApproval.
        let rx_deny = rt.block_on(async {
            ctrl.start_approval("req-3".into(), "Guest".into(), "view_only".into(), None)
        });
        let resp = ctrl.handle_request(ServiceRequest::RespondApproval {
            request_id: "req-3".into(),
            approved: false,
            view_only: false,
        });
        assert!(resp.ok);
        let outcome_deny = rt.block_on(rx_deny).unwrap();
        assert!(matches!(
            outcome_deny,
            HostCommandOutcome::ApprovalDecision {
                approved: false,
                ..
            }
        ));

        // 4. Timeout fails closed with exact reason.
        let fast_ctrl = test_controller(std::time::Duration::from_millis(40));
        let outcome_timeout = rt.block_on(async {
            let rx = fast_ctrl.start_approval(
                "req-timeout".into(),
                "@bob".into(),
                "control".into(),
                Some("192.0.2.42".into()),
            );
            rx.await.unwrap()
        });
        match outcome_timeout {
            HostCommandOutcome::ApprovalDecision {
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
        assert!(fast_ctrl.snapshot().pending_approvals.is_empty());
    }

    #[test]
    fn transient_peer_disconnect_classification() {
        assert!(is_transient_peer_disconnect("connection lost"));
        assert!(is_transient_peer_disconnect("connection lost: timed out"));
        assert!(is_transient_peer_disconnect(
            "Connection Closed by remote endpoint"
        ));
        assert!(is_transient_peer_disconnect("application closed: 0"));
        assert!(is_transient_peer_disconnect(
            "aborted by peer: certificate expired"
        ));
        assert!(!is_transient_peer_disconnect(
            "Could not open VideoToolbox encoder"
        ));
        assert!(!is_transient_peer_disconnect(
            "Input permission is unavailable"
        ));
    }

    fn install_synthetic_active_slot(
        ctrl: &std::sync::Arc<super::HeadlessServiceController>,
    ) -> std::sync::mpsc::Sender<super::HostEvent> {
        let (tx, rx) = std::sync::mpsc::channel();
        let slot_id = super::next_host_slot_id();
        let live_peers =
            std::sync::Arc::new(std::sync::Mutex::new(super::LivePeerState::default()));
        let weak = std::sync::Arc::downgrade(ctrl);
        let events_thread = super::spawn_event_drain_thread(slot_id, rx, live_peers.clone(), weak);
        let slot = super::ActiveHostSlot {
            slot_id,
            address: std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 47821),
            pairing_code: "TEST-PAIR-CODE".to_owned(),
            display_summary: "Test Display".to_owned(),
            view_only: false,
            control_mode: super::HostControlMode::Collaborative,
            privacy_screen: false,
            host: None,
            beacon: None,
            events_thread: Some(events_thread),
            live_peers,
        };
        let mut guard = ctrl
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active = Some(slot);
        tx
    }

    #[test]
    fn stop_share_and_shutdown_with_connected_peer_do_not_deadlock() {
        use crate::host_service::ServiceRequest;

        // 1. StopShare while a peer is connected: previously deadlocked because
        // `guard.active = None` joined `events_thread` while holding `self.inner`,
        // and `events_thread` acquired `self.inner` inside `record_audit_event`.
        let ctrl = test_controller(std::time::Duration::from_secs(5));
        let tx = install_synthetic_active_slot(&ctrl);
        let peer: std::net::SocketAddr = "192.0.2.10:50000".parse().unwrap();
        tx.send(super::HostEvent::PeersChanged {
            peers: vec![peer],
            controller: Some(peer),
            active_format: Some((1920, 1080, 60)),
        })
        .unwrap();
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while ctrl.snapshot().peers.is_empty() {
            assert!(
                std::time::Instant::now() < wait_deadline,
                "events thread did not ingest PeersChanged in time"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let ctrl_stop = ctrl.clone();
        std::thread::spawn(move || {
            let resp = ctrl_stop.handle_request(ServiceRequest::StopShare);
            let _ = done_tx.send(resp.ok);
        });
        std::thread::sleep(std::time::Duration::from_millis(25));
        tx.send(super::HostEvent::Stopped).unwrap();
        drop(tx);

        let ok = done_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .expect("StopShare deadlocked waiting on events_thread while holding inner mutex");
        assert!(ok);
        assert!(!ctrl.snapshot().sharing);

        // 2. Controller shutdown while a peer is connected must also never deadlock.
        let tx2 = install_synthetic_active_slot(&ctrl);
        tx2.send(super::HostEvent::PeersChanged {
            peers: vec![peer],
            controller: Some(peer),
            active_format: Some((1920, 1080, 60)),
        })
        .unwrap();
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while ctrl.snapshot().peers.is_empty() {
            assert!(
                std::time::Instant::now() < wait_deadline,
                "events thread did not ingest second PeersChanged in time"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let (shut_tx, shut_rx) = std::sync::mpsc::channel();
        let ctrl_shut = ctrl.clone();
        std::thread::spawn(move || {
            ctrl_shut.shutdown();
            let _ = shut_tx.send(());
        });
        std::thread::sleep(std::time::Duration::from_millis(25));
        tx2.send(super::HostEvent::Stopped).unwrap();
        drop(tx2);

        shut_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .expect("shutdown() deadlocked waiting on events_thread while holding inner mutex");
        assert!(!ctrl.snapshot().sharing);
    }

    #[test]
    fn unexpected_host_exit_clears_stale_active_slot_and_iroh_info() {
        for send_stopped_event in [false, true] {
            let ctrl = test_controller(std::time::Duration::from_secs(5));
            let tx = install_synthetic_active_slot(&ctrl);
            tx.send(super::HostEvent::IrohReady(super::HostIrohInfo {
                endpoint_id: "stale-endpoint-id".to_owned(),
                relay_url: Some("https://relay.example.invalid".to_owned()),
                direct_addrs: vec!["192.0.2.10:49436".to_owned()],
            }))
            .unwrap();

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while ctrl.control_snapshot("dev-1").iroh_endpoint_id.as_deref()
                != Some("stale-endpoint-id")
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "events thread did not publish IrohReady in time"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(ctrl.snapshot().sharing);

            if send_stopped_event {
                tx.send(super::HostEvent::Stopped).unwrap();
            }
            drop(tx);

            let clear_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while ctrl.snapshot().sharing {
                assert!(
                    std::time::Instant::now() < clear_deadline,
                    "stale active slot was not cleared after unexpected host exit (send_stopped={send_stopped_event})"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let snap = ctrl.control_snapshot("dev-1");
            assert!(!snap.sharing);
            assert!(snap.iroh_endpoint_id.is_none());
            assert!(snap.iroh_relay_url.is_none());
        }
    }

    #[test]
    fn headless_controller_sync_account_updates_storage_preserves_device_id_and_updates_snapshot() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_env = std::env::var_os(remoters_core::account::CONFIG_DIR_ENV);
        struct EnvRestore(Option<std::ffi::OsString>);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                unsafe {
                    match self.0.take() {
                        Some(val) => {
                            std::env::set_var(remoters_core::account::CONFIG_DIR_ENV, val);
                        }
                        None => std::env::remove_var(remoters_core::account::CONFIG_DIR_ENV),
                    }
                }
            }
        }
        let _restore = EnvRestore(prev_env);

        let dir = format!(
            "/tmp/remoters-headless-sync-account-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir_path = std::path::PathBuf::from(&dir);
        std::fs::create_dir_all(&dir_path).unwrap();
        unsafe {
            std::env::set_var(remoters_core::account::CONFIG_DIR_ENV, &dir_path);
        }

        let initial_account = remoters_core::account::AccountStorage {
            server_url: "https://old.invalid:8787".to_owned(),
            device_id: "service-host-device-id".to_owned(),
            session: None,
        };
        let account_path = dir_path.join("account.json");
        initial_account.save_to(&account_path).unwrap();

        let cfg_path = dir_path.join("service.json");
        let cfg = ServiceConfig {
            account_server: Some("https://old.invalid:8787".to_owned()),
            config_dir: Some(dir.clone()),
            ..ServiceConfig::default()
        };
        cfg.save_to(&cfg_path).unwrap();

        let ctrl = std::sync::Arc::new_cyclic(|weak| super::HeadlessServiceController {
            inner: std::sync::Mutex::new(super::ManagedHostInner {
                config: cfg,
                config_path: Some(cfg_path.clone()),
                ipc_endpoint: "test".to_owned(),
                active: None,
                account: None,
                last_error: None,
                self_weak: weak.clone(),
            }),
            pending_approvals: std::sync::Arc::new(
                crate::host_service::PendingApprovalRegistry::default(),
            ),
            approval_timeout: std::time::Duration::from_secs(5),
            shutdown_requested: std::sync::atomic::AtomicBool::new(false),
        });

        let synced_storage = remoters_core::account::AccountStorage {
            server_url: "https://new.invalid:2083".to_owned(),
            device_id: "viewer-gui-device-id".to_owned(),
            session: Some(remoters_core::account::AuthSession {
                token: "sync-token-123".to_owned(),
                user: remoters_core::account::AccountUser {
                    id: "usr-sync".to_owned(),
                    username: "ytliu".to_owned(),
                    display_name: None,
                    role: "admin".to_owned(),
                    totp_enabled: false,
                    created_at_unix_ms: 1_700_000_000_000,
                },
                expires_at_unix_ms: Some(1_900_000_000_000),
            }),
        };

        let resp = ctrl.handle_request(crate::host_service::ServiceRequest::SyncAccount {
            storage: synced_storage,
        });
        assert!(resp.ok, "unexpected error: {:?}", resp.error);
        let snap = resp.snapshot.expect("expected snapshot");
        assert!(snap.account_logged_in);
        assert_eq!(snap.account_user.as_deref(), Some("ytliu"));
        assert_eq!(
            snap.account_server.as_deref(),
            Some("https://new.invalid:2083")
        );

        let persisted = remoters_core::account::AccountStorage::load_from(&account_path).unwrap();
        assert_eq!(persisted.device_id, "service-host-device-id");
        assert_eq!(persisted.server_url, "https://new.invalid:2083");
        assert_eq!(
            persisted.session.as_ref().map(|s| s.token.as_str()),
            Some("sync-token-123")
        );

        let updated_cfg = ServiceConfig::load_from(&cfg_path).unwrap();
        assert_eq!(
            updated_cfg.account_server.as_deref(),
            Some("https://new.invalid:2083")
        );

        drop(ctrl);
        let _ = std::fs::remove_dir_all(&dir_path);
    }
}
