use std::{
    collections::HashMap,
    fs, io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use remoters_core::{
    DEFAULT_PORT,
    account::{
        HostControlSnapshot, RecordAuditEventRequest, ServerToHostCommand,
    },
    network::{
        discovery::{
            DiscoveryBeacon, HostAdvertisement, InterfaceAddress, local_hostname,
            random_instance_id,
        },
        nat_relay::{
            DEFAULT_PUNCH_TIMEOUT, RELAY_KEEPALIVE_INTERVAL, RELAY_MAX_PACKET_LEN,
            RELAY_MAX_PAYLOAD_LEN, RelayPacket, RelayRole, SignedRelayTicket,
            attempt_udp_hole_punch_with_rendezvous, bind_tuned_udp_socket, decode_relay_packet,
            derive_punch_key, encode_keepalive, encode_relay_data_into, now_unix_ms,
            register_with_relay,
        },
    },
};
use tokio::sync::{Notify, watch};

use crate::{
    account::{
        AccountEvent, AccountRuntime, HostCommandOutcome, HostControlHandler,
        LocalSharingSnapshot, collect_device_metrics, resolve_heartbeat_address, send_wol_packet,
    },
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

const MAX_ACTIVE_RELAY_BRIDGES: usize = 16;
const RELAY_BRIDGE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const RELAY_BRIDGE_REGISTER_TIMEOUT: Duration = Duration::from_secs(2);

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

struct RelayBridgeHandle {
    stop_tx: watch::Sender<bool>,
}

impl Drop for RelayBridgeHandle {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
    }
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
    relay_bridges: Vec<RelayBridgeHandle>,
}

impl ActiveHostSlot {
    fn start(
        config: &HeadlessConfig,
        controller_weak: Weak<HeadlessServiceController>,
    ) -> Result<Self> {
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
        let events_thread = Some(spawn_event_drain_thread(
            events,
            live_peers.clone(),
            controller_weak,
        ));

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
            relay_bridges: Vec::new(),
        })
    }

    fn local_sharing_snapshot(&self) -> LocalSharingSnapshot {
        let viewer_count = self
            .live_peers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .peers
            .len() as u32;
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
        }
    }

    fn shutdown(&mut self) {
        self.relay_bridges.clear();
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
                        AccountEvent::TotpRequired(err)
                        | AccountEvent::AuthError(err)
                        | AccountEvent::ActionError(err) => {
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
            shutdown_requested: AtomicBool::new(false),
        });

        let mut guard = controller
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let weak = guard.self_weak.clone();
        if start_sharing {
            let headless_cfg = guard.config.to_headless_config();
            guard.active = Some(ActiveHostSlot::start(&headless_cfg, weak.clone())?);
        }
        let initial_sharing = guard
            .active
            .as_ref()
            .map(ActiveHostSlot::local_sharing_snapshot)
            .unwrap_or_else(idle_service_sharing_snapshot);
        let control_handler: Arc<dyn HostControlHandler> =
            Arc::new(WeakControllerControlHandler(weak));
        guard.account = Some(AccountHolder::start(
            guard.config.account_server.clone(),
            initial_sharing,
            Some(control_handler),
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
        build_snapshot(&guard)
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

    fn record_audit_event(&self, event: RecordAuditEventRequest) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(account) = guard.account.as_ref() {
            account.record_audit(event);
        }
    }

    pub(crate) fn shutdown(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(account) = guard.account.as_ref() {
            account.update_sharing(idle_service_sharing_snapshot());
        }
        guard.active = None;
        guard.account = None;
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
                    message: Some(format!("Sent Wake-on-LAN magic packet for {normalized_mac}.")),
                    snapshot: Some(self.control_snapshot(device_id)),
                },
                Err(err) => HostCommandOutcome::CommandResult {
                    ok: false,
                    message: Some(format!("{err:#}")),
                    snapshot: Some(self.control_snapshot(device_id)),
                },
            },
            ServerToHostCommand::RequestApproval { request_id, .. } => {
                HostCommandOutcome::ApprovalDecision {
                    request_id,
                    approved: false,
                    reason: Some(
                        "Host is running unattended without an interactive approval prompt."
                            .to_owned(),
                    ),
                }
            }
            ServerToHostCommand::RequestRelaySession {
                session_id,
                relay_addr,
                host_ticket,
                peer_candidates,
                expires_at_unix_ms,
            } => match self.start_relay_bridge(
                &session_id,
                &relay_addr,
                &host_ticket,
                &peer_candidates,
                expires_at_unix_ms,
            ) {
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
        }
    }

    fn start_relay_bridge(
        &self,
        session_id: &str,
        relay_addr_raw: &str,
        host_ticket_json: &str,
        peer_candidates_raw: &[String],
        expires_at_unix_ms: u64,
    ) -> Result<String> {
        let ticket: SignedRelayTicket = serde_json::from_str(host_ticket_json)
            .context("Invalid host_ticket JSON in RequestRelaySession")?;
        let relay_addr = resolve_socket_addr(relay_addr_raw)?;
        let peer_candidates: Vec<SocketAddr> = peer_candidates_raw
            .iter()
            .filter_map(|raw| raw.trim().parse::<SocketAddr>().ok())
            .collect();

        let (local_target, pairing_code) = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(slot) = guard.active.as_ref() else {
                bail!("Host is not currently sharing.");
            };
            let target_ip = if slot.address.ip().is_unspecified() {
                Ipv4Addr::LOCALHOST
            } else {
                *slot.address.ip()
            };
            (
                SocketAddr::V4(SocketAddrV4::new(target_ip, slot.address.port())),
                slot.pairing_code.clone(),
            )
        };

        let punch_secret = decode_pairing_secret(&pairing_code).map(|s| s.to_vec());
        let (stop_tx, stop_rx) = watch::channel(false);
        let (reg_tx, reg_rx) = std::sync::mpsc::channel::<Result<SocketAddr>>();

        let session_id_label = session_id.to_owned();
        thread::Builder::new()
            .name(format!(
                "relay-bridge-{}",
                &session_id_label[..session_id_label.len().min(8)]
            ))
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = reg_tx.send(Err(anyhow!("Could not start relay bridge runtime.")));
                    return;
                };
                rt.block_on(run_host_relay_bridge(
                    relay_addr,
                    ticket,
                    peer_candidates,
                    punch_secret,
                    local_target,
                    expires_at_unix_ms,
                    stop_rx,
                    reg_tx,
                ));
            })
            .context("Failed to spawn host relay bridge thread")?;

        let observed = reg_rx
            .recv_timeout(RELAY_BRIDGE_REGISTER_TIMEOUT + Duration::from_millis(500))
            .map_err(|_| anyhow!("Timed out waiting for host relay registration."))??;

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = guard.active.as_mut() {
            slot.relay_bridges.retain(|h| !h.stop_tx.is_closed());
            while slot.relay_bridges.len() >= MAX_ACTIVE_RELAY_BRIDGES {
                slot.relay_bridges.remove(0);
            }
            slot.relay_bridges.push(RelayBridgeHandle { stop_tx });
        }

        Ok(format!(
            "Registered host relay session {session_id} via {relay_addr} (observed {observed})."
        ))
    }

    pub(crate) fn handle_request(&self, req: ServiceRequest) -> ServiceResponse {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let self_weak = guard.self_weak.clone();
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
                match ActiveHostSlot::start(&headless_cfg, self_weak) {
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
                            account.update_sharing(idle_service_sharing_snapshot());
                        }
                        ServiceResponse::err(msg, Some(build_snapshot(&guard)))
                    }
                }
            }
            ServiceRequest::StopShare => {
                guard.active = None;
                guard.last_error = None;
                if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(idle_service_sharing_snapshot());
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
                match ActiveHostSlot::start(&headless_cfg, self_weak) {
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
                            account.update_sharing(idle_service_sharing_snapshot());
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
                if let Some(account) = guard.account.as_ref() {
                    account.notify_control_snapshot();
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
                let sharing_snap = guard
                    .active
                    .as_ref()
                    .map(ActiveHostSlot::local_sharing_snapshot)
                    .unwrap_or_else(idle_service_sharing_snapshot);
                if let Some(account) = guard.account.as_ref() {
                    account.update_sharing(sharing_snap);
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
                match ActiveHostSlot::start(&headless_cfg, self_weak) {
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
                        match ActiveHostSlot::start(&headless_cfg, self_weak.clone()) {
                            Ok(slot) => {
                                guard.last_error = None;
                                guard.active = Some(slot);
                            }
                            Err(err) => {
                                let msg = format!("{err:#}");
                                guard.last_error = Some(msg.clone());
                                if let Some(account) = guard.account.as_ref() {
                                    account.update_sharing(idle_service_sharing_snapshot());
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
                    .unwrap_or_else(idle_service_sharing_snapshot);
                if account_changed {
                    let control_handler: Arc<dyn HostControlHandler> =
                        Arc::new(WeakControllerControlHandler(self_weak));
                    guard.account = Some(AccountHolder::start(
                        guard.config.account_server.clone(),
                        sharing_snap,
                        Some(control_handler),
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
                    .unwrap_or_else(idle_service_sharing_snapshot);
                let control_handler: Arc<dyn HostControlHandler> =
                    Arc::new(WeakControllerControlHandler(self_weak));
                guard.account = Some(AccountHolder::start(
                    guard.config.account_server.clone(),
                    sharing_snap,
                    Some(control_handler),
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

fn idle_service_sharing_snapshot() -> LocalSharingSnapshot {
    LocalSharingSnapshot {
        service_mode: Some("service".to_owned()),
        ..Default::default()
    }
}

/// Decodes the canonical 24-byte pairing secret from either the 76-char Base62 or
/// legacy 75-char URL-safe Base64 pairing code, matching `remoters_core::network::Pairing::secret()`.
fn decode_pairing_secret(code: &str) -> Option<[u8; 24]> {
    let trimmed = code.trim();
    let bytes: [u8; 56] = if trimmed.len() == 76 {
        let mut out = [0u8; 56];
        for &ch in trimmed.as_bytes() {
            let digit = match ch {
                b'0'..=b'9' => ch - b'0',
                b'A'..=b'Z' => ch - b'A' + 10,
                b'a'..=b'z' => ch - b'a' + 36,
                _ => return None,
            };
            let mut carry = u32::from(digit);
            for byte in out.iter_mut().rev() {
                let acc = u32::from(*byte) * 62 + carry;
                *byte = (acc & 0xff) as u8;
                carry = acc >> 8;
            }
            if carry != 0 {
                return None;
            }
        }
        out
    } else if trimmed.len() == 75 {
        let mut out = Vec::with_capacity(56);
        let raw = trimmed.as_bytes();
        let mut acc: u32 = 0;
        let mut bits: u8 = 0;
        for &ch in raw {
            let val = match ch {
                b'A'..=b'Z' => ch - b'A',
                b'a'..=b'z' => ch - b'a' + 26,
                b'0'..=b'9' => ch - b'0' + 52,
                b'-' => 62,
                b'_' => 63,
                _ => return None,
            };
            acc = (acc << 6) | u32::from(val);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((acc >> bits) & 0xff) as u8);
            }
        }
        out.try_into().ok()?
    } else {
        return None;
    };
    let mut secret = [0u8; 24];
    secret.copy_from_slice(&bytes[32..56]);
    Some(secret)
}

fn resolve_socket_addr(raw: &str) -> Result<SocketAddr> {
    let trimmed = raw.trim();
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Ok(addr);
    }
    trimmed
        .to_socket_addrs()
        .with_context(|| format!("Could not resolve relay address `{trimmed}`"))?
        .next()
        .ok_or_else(|| anyhow!("No socket address resolved for `{trimmed}`"))
}

#[allow(clippy::too_many_arguments)]
async fn run_host_relay_bridge(
    relay_addr: SocketAddr,
    ticket: SignedRelayTicket,
    peer_candidates: Vec<SocketAddr>,
    punch_secret: Option<Vec<u8>>,
    local_target: SocketAddr,
    expires_at_unix_ms: u64,
    mut stop_rx: watch::Receiver<bool>,
    reg_tx: std::sync::mpsc::Sender<Result<SocketAddr>>,
) {
    let bind_addr = match relay_addr {
        SocketAddr::V4(_) => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from(([0u16; 8], 0)),
    };
    let relay_std = match bind_tuned_udp_socket(bind_addr) {
        Ok(s) => s,
        Err(err) => {
            let _ = reg_tx.send(Err(err.into()));
            return;
        }
    };
    let relay_sock = match tokio::net::UdpSocket::from_std(relay_std) {
        Ok(s) => s,
        Err(err) => {
            let _ = reg_tx.send(Err(err.into()));
            return;
        }
    };

    let registration = match register_with_relay(
        &relay_sock,
        relay_addr,
        &ticket,
        RELAY_BRIDGE_REGISTER_TIMEOUT,
    )
    .await
    {
        Ok(reg) => reg,
        Err(err) => {
            let _ = reg_tx.send(Err(err));
            return;
        }
    };
    let _ = reg_tx.send(Ok(registration.observed_addr));

    let Ok(session_id) = ticket.session_id_bytes() else {
        return;
    };
    let Ok(auth_tag) = ticket.auth_tag() else {
        return;
    };

    let mut candidates = peer_candidates;
    if let Some(peer_addr) = registration.peer_addr
        && !candidates.contains(&peer_addr)
    {
        candidates.push(peer_addr);
    }

    // Attempt simultaneous P2P UDP hole punch before falling back to relayed datagrams.
    let punch_key = derive_punch_key(&session_id, punch_secret.as_deref());
    let direct_peer = tokio::select! {
        _ = stop_rx.changed() => return,
        res = attempt_udp_hole_punch_with_rendezvous(
            &relay_sock,
            session_id,
            RelayRole::Host,
            punch_key,
            &candidates,
            Some(relay_addr),
            DEFAULT_PUNCH_TIMEOUT,
        ) => res.ok().flatten(),
    };

    let local_bind = match local_target {
        SocketAddr::V4(v4) if v4.ip().is_loopback() => {
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        }
        SocketAddr::V4(_) => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from(([0u16; 8], 0)),
    };
    let Ok(local_std) = bind_tuned_udp_socket(local_bind) else {
        return;
    };
    let Ok(local_sock) = tokio::net::UdpSocket::from_std(local_std) else {
        return;
    };
    if local_sock.connect(local_target).await.is_err() {
        return;
    }

    let keepalive_pkt = encode_keepalive(&session_id, RelayRole::Host, &auth_tag);
    let mut keepalive_tick = tokio::time::interval(RELAY_KEEPALIVE_INTERVAL);
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    keepalive_tick.tick().await;

    let mut idle_check = tokio::time::interval(Duration::from_secs(5));
    idle_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    idle_check.tick().await;

    let mut last_activity = Instant::now();
    let mut ext_buf = [0u8; RELAY_MAX_PACKET_LEN];
    let mut local_buf = [0u8; RELAY_MAX_PAYLOAD_LEN + 64];
    let mut out_frame = [0u8; RELAY_MAX_PACKET_LEN];

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            _ = idle_check.tick() => {
                if last_activity.elapsed() >= RELAY_BRIDGE_IDLE_TIMEOUT {
                    break;
                }
                if expires_at_unix_ms > 0 && now_unix_ms() > expires_at_unix_ms {
                    break;
                }
            }
            _ = keepalive_tick.tick(), if direct_peer.is_none() => {
                let _ = relay_sock.send_to(&keepalive_pkt, relay_addr).await;
            }
            recv = relay_sock.recv_from(&mut ext_buf) => {
                match recv {
                    Ok((n, src)) => {
                        if let Some(peer) = direct_peer {
                            if src == peer && n > 0 {
                                last_activity = Instant::now();
                                let _ = local_sock.send(&ext_buf[..n]).await;
                            }
                        } else if src == relay_addr
                            && let Some(RelayPacket::RelayData {
                                session_id: sid,
                                sender_role,
                                auth_tag: pkt_tag,
                                payload,
                            }) = decode_relay_packet(&ext_buf[..n])
                            && sid == session_id
                            && sender_role == RelayRole::Viewer
                            && pkt_tag == auth_tag
                        {
                            last_activity = Instant::now();
                            let _ = local_sock.send(payload).await;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::ConnectionReset => continue,
                    Err(_) => break,
                }
            }
            recv = local_sock.recv(&mut local_buf) => {
                match recv {
                    Ok(n) if n > 0 => {
                        last_activity = Instant::now();
                        if let Some(peer) = direct_peer {
                            let _ = relay_sock.send_to(&local_buf[..n], peer).await;
                        } else if n <= RELAY_MAX_PAYLOAD_LEN
                            && let Ok(framed_len) = encode_relay_data_into(
                                &mut out_frame,
                                &session_id,
                                RelayRole::Host,
                                &auth_tag,
                                &local_buf[..n],
                            )
                        {
                            let _ = relay_sock.send_to(&out_frame[..framed_len], relay_addr).await;
                        }
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::ConnectionReset => continue,
                    Err(_) => break,
                }
            }
        }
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

fn build_control_snapshot(state: &ManagedHostInner, device_id: &str) -> HostControlSnapshot {
    match &state.active {
        Some(slot) => {
            let live = slot
                .live_peers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let active_viewers = live.peers.len() as u32;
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
        },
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
        let controller = HeadlessServiceController::new_arc(
            config,
            config_path,
            endpoint_label,
            start_sharing,
        )?;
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
                        eprintln!("Headless session error: {err:#}");
                        let mut guard = live_peers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.last_error = Some(format!("{err:#}"));
                    }
                    HostEvent::Stopped => {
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
                        }
                        break;
                    }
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
    use super::{decode_pairing_secret, service_config_from_startup};
    use crate::{app::StartupOptions, host_service::ServiceConfig};

    #[test]
    fn decode_pairing_secret_matches_canonical_base62_and_base64url_bytes() {
        // 56 zero bytes in Base62 (76 '0' chars) -> 24-byte zero secret.
        assert_eq!(decode_pairing_secret(&"0".repeat(76)), Some([0u8; 24]));
        // 56 zero bytes in URL-safe Base64 (75 'A' chars) -> 24-byte zero secret.
        assert_eq!(decode_pairing_secret(&"A".repeat(75)), Some([0u8; 24]));

        // Encode known 56-byte [fingerprint: 32 | secret: 24] in Base62 and verify exact secret.
        let mut raw = [0u8; 56];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(3);
        }
        let alphabet = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let mut work = raw;
        let mut encoded = [b'0'; 76];
        for slot in encoded.iter_mut().rev() {
            let mut rem: u16 = 0;
            for byte in &mut work {
                let acc = (rem << 8) | u16::from(*byte);
                *byte = (acc / 62) as u8;
                rem = acc % 62;
            }
            *slot = alphabet[usize::from(rem)];
        }
        let code = String::from_utf8(encoded.to_vec()).unwrap();
        assert!(remoters_core::network::Pairing::parse(&code).is_ok());
        assert_eq!(
            decode_pairing_secret(&format!("  {code}  ")).as_ref().map(|s| s.as_slice()),
            Some(&raw[32..56])
        );

        assert_eq!(decode_pairing_secret("invalid"), None);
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
        assert_eq!(merged.account_server.as_deref(), Some("http://10.0.0.1:8787"));
        assert_eq!(merged.config_dir.as_deref(), Some("/var/lib/remoters"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
