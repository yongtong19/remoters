use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use remoters_core::{
    account::{
        AccountClient, AccountError, AccountStorage, AccountStream, AccountUser,
        DEFAULT_SERVER_URL, DeviceHeartbeat, DeviceMetrics, DeviceRecord, HostControlSnapshot,
        HostToServerEvent, HostWebRtcAnswer, LoginRequest, RecordAuditEventRequest,
        RegisterRequest, RelayInfoResponse, ServerControlEnvelope, ServerToHostCommand,
    },
    network::{self, discovery::local_hostname, nat_relay::IrohHostConfig},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    runtime::Builder,
    sync::{Notify, mpsc, oneshot, watch},
    time::{self, MissedTickBehavior, timeout},
};

pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
pub const DEVICES_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
pub const ACCOUNT_SERVER_ENV: &str = "REMOTERS_ACCOUNT_SERVER";

const WS_ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WS_PING_INTERVAL: Duration = Duration::from_secs(25);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const WS_MAX_HEADER_BYTES: usize = 16 * 1024;
const WS_MAX_MESSAGE_BYTES: usize = 256 * 1024;
const WS_BACKOFF_INITIAL_SECS: u64 = 1;
const WS_BACKOFF_MAX_SECS: u64 = 30;
const DEFAULT_WOL_PORT: u16 = 9;

pub const WS_OPCODE_CONTINUATION: u8 = 0x0;
pub const WS_OPCODE_TEXT: u8 = 0x1;
pub const WS_OPCODE_BINARY: u8 = 0x2;
pub const WS_OPCODE_CLOSE: u8 = 0x8;
pub const WS_OPCODE_PING: u8 = 0x9;
pub const WS_OPCODE_PONG: u8 = 0xA;

static PROCESS_START: OnceLock<Instant> = OnceLock::new();
static CACHED_PRIMARY_MAC: OnceLock<Option<String>> = OnceLock::new();
static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

fn process_uptime_secs() -> u64 {
    PROCESS_START.get_or_init(Instant::now).elapsed().as_secs()
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LocalSharingSnapshot {
    pub sharing: bool,
    pub bind_address: Option<SocketAddrV4>,
    pub pairing_code: Option<String>,
    pub view_only: bool,
    pub display_label: String,
    pub suppress_heartbeat: bool,
    pub privacy_screen: bool,
    pub viewer_count: u32,
    pub service_mode: Option<String>,
    pub encoder: Option<String>,
    pub iroh_endpoint_id: Option<String>,
    pub iroh_relay_url: Option<String>,
    pub iroh_direct_addrs: Vec<String>,
}

/// Converts the account server's `/api/v1/relay/info` response into an [`IrohHostConfig`]
/// for binding an `iroh` NAT-traversal & relay peer listener alongside the LAN host.
pub fn iroh_host_config_from_relay_info(info: &RelayInfoResponse) -> Option<IrohHostConfig> {
    if !info.enabled {
        return None;
    }
    if let Some(url) = info
        .iroh_relay_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        Some(IrohHostConfig::with_relay_url(url.to_owned()))
    } else {
        Some(IrohHostConfig::default())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeartbeatGuardState {
    local_was_sharing: bool,
    external_host_sharing: bool,
}

impl HeartbeatGuardState {
    pub(crate) fn observe_devices(
        &mut self,
        local_device_id: &str,
        devices: &[DeviceRecord],
        local_sharing: bool,
    ) {
        if local_sharing || self.local_was_sharing {
            self.external_host_sharing = false;
            return;
        }
        self.external_host_sharing = devices
            .iter()
            .any(|d| d.device_id == local_device_id && d.online && d.sharing);
    }

    pub(crate) fn should_send_heartbeat(&mut self, snapshot: &LocalSharingSnapshot) -> bool {
        if snapshot.sharing {
            self.local_was_sharing = true;
            self.external_host_sharing = false;
            return true;
        }
        if self.local_was_sharing {
            self.local_was_sharing = false;
            return !snapshot.suppress_heartbeat;
        }
        !snapshot.suppress_heartbeat && !self.external_host_sharing
    }
}

impl LocalSharingSnapshot {
    pub fn to_heartbeat(&self, device_id: &str) -> DeviceHeartbeat {
        DeviceHeartbeat {
            device_id: device_id.to_owned(),
            name: local_hostname(),
            platform: host_platform().to_owned(),
            host_address: resolve_heartbeat_address(if self.sharing {
                self.bind_address
            } else {
                None
            }),
            pairing_code: if self.sharing {
                self.pairing_code.clone()
            } else {
                None
            },
            sharing: self.sharing,
            view_only: self.sharing && self.view_only,
            display_label: if self.sharing {
                self.display_label.clone()
            } else {
                String::new()
            },
            mac_address: primary_lan_mac_address(),
            metrics: Some(collect_device_metrics(
                if self.sharing { self.viewer_count } else { 0 },
                self.service_mode.as_deref(),
                self.encoder.as_deref(),
            )),
            group_name: None,
            tags: None,
            require_approval: None,
            iroh_endpoint_id: if self.sharing {
                self.iroh_endpoint_id.clone()
            } else {
                None
            },
            iroh_relay_url: if self.sharing {
                self.iroh_relay_url.clone()
            } else {
                None
            },
            iroh_direct_addrs: if self.sharing && !self.iroh_direct_addrs.is_empty() {
                Some(self.iroh_direct_addrs.clone())
            } else {
                None
            },
        }
    }

    #[allow(dead_code)]
    pub fn to_control_snapshot(&self, device_id: &str) -> HostControlSnapshot {
        HostControlSnapshot {
            device_id: device_id.to_owned(),
            sharing: self.sharing,
            view_only: self.sharing && self.view_only,
            privacy_screen: self.privacy_screen,
            host_address: resolve_heartbeat_address(if self.sharing {
                self.bind_address
            } else {
                None
            }),
            pairing_code: if self.sharing {
                self.pairing_code.clone()
            } else {
                None
            },
            display_label: if self.sharing {
                self.display_label.clone()
            } else {
                String::new()
            },
            active_viewers: if self.sharing { self.viewer_count } else { 0 },
            metrics: Some(collect_device_metrics(
                if self.sharing { self.viewer_count } else { 0 },
                self.service_mode.as_deref(),
                self.encoder.as_deref(),
            )),
            iroh_endpoint_id: if self.sharing {
                self.iroh_endpoint_id.clone()
            } else {
                None
            },
            iroh_relay_url: if self.sharing {
                self.iroh_relay_url.clone()
            } else {
                None
            },
            iroh_direct_addrs: if self.sharing {
                self.iroh_direct_addrs.clone()
            } else {
                Vec::new()
            },
        }
    }
}

#[derive(Debug)]
pub enum AccountEvent {
    AuthBusy(bool),
    SignedIn {
        server_url: String,
        user: AccountUser,
    },
    SignedOut {
        message: Option<String>,
        is_error: bool,
    },
    TotpRequired(String),
    AuthError(String),
    DevicesUpdated(Vec<DeviceRecord>),
    DevicesSyncFailed(String),
    DeviceRemoved(String),
    RelayInfoUpdated(RelayInfoResponse),
    ActionError(String),
}

#[derive(Debug)]
pub enum HostCommandOutcome {
    CommandResult {
        ok: bool,
        message: Option<String>,
        snapshot: Option<HostControlSnapshot>,
    },
    ApprovalDecision {
        request_id: String,
        approved: bool,
        reason: Option<String>,
    },
    WebRtcAnswer(HostWebRtcAnswer),
}

pub trait HostControlHandler: Send + Sync + 'static {
    fn current_snapshot(&self, device_id: &str) -> HostControlSnapshot;
    fn execute_command(
        &self,
        device_id: &str,
        request_id: &str,
        command: ServerToHostCommand,
    ) -> HostCommandOutcome;

    fn start_approval(
        &self,
        _device_id: &str,
        _request_id: String,
        _viewer_label: String,
        _permission: String,
        _source_ip: Option<String>,
    ) -> Option<oneshot::Receiver<HostCommandOutcome>> {
        None
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ControlCredentials {
    server_url: String,
    token: String,
    device_id: String,
}

enum AccountCommand {
    SignIn {
        server_url: String,
        username: String,
        password: String,
        totp_code: Option<String>,
    },
    Register {
        server_url: String,
        username: String,
        password: String,
        display_name: Option<String>,
        invite_code: Option<String>,
    },
    SignOut,
    RefreshDevices,
    DeleteDevice(String),
    SendHeartbeatNow,
    RecordAudit {
        device_id: String,
        event: RecordAuditEventRequest,
    },
}

pub struct AccountRuntime {
    device_id: String,
    initial_server_url: String,
    initial_user: Option<AccountUser>,
    storage_snapshot: Arc<Mutex<AccountStorage>>,
    pub events: Receiver<AccountEvent>,
    commands: mpsc::UnboundedSender<AccountCommand>,
    sharing_state: Arc<Mutex<LocalSharingSnapshot>>,
    auth_credentials: Arc<Mutex<Option<(String, String)>>>,
    relay_info: Arc<Mutex<RelayInfoResponse>>,
    control_snapshot_notify: Arc<Notify>,
    _stop: oneshot::Sender<()>,
}

impl AccountRuntime {
    #[allow(dead_code)]
    pub fn start(cli_server_override: Option<String>, wake: Arc<Notify>) -> Self {
        Self::start_with_snapshot(cli_server_override, LocalSharingSnapshot::default(), wake)
    }

    pub fn start_with_snapshot(
        cli_server_override: Option<String>,
        initial_sharing: LocalSharingSnapshot,
        wake: Arc<Notify>,
    ) -> Self {
        Self::start_with_control(cli_server_override, initial_sharing, wake, None)
    }

    pub fn start_with_control(
        cli_server_override: Option<String>,
        initial_sharing: LocalSharingSnapshot,
        wake: Arc<Notify>,
        control_handler: Option<Arc<dyn HostControlHandler>>,
    ) -> Self {
        let _ = process_uptime_secs();
        let mut storage = match AccountStorage::load() {
            Ok(storage) => storage,
            Err(_) => AccountStorage {
                server_url: DEFAULT_SERVER_URL.to_owned(),
                device_id: AccountStorage::generate_device_id()
                    .unwrap_or_else(|_| format!("desktop-{}", std::process::id())),
                session: None,
            },
        };
        let env_override = env_account_server();
        let initial_server_url = resolve_server_url(
            cli_server_override.as_deref(),
            env_override.as_deref(),
            &storage.server_url,
        );
        storage.server_url = initial_server_url.clone();
        let device_id = storage.device_id.clone();
        let initial_user = storage.session.as_ref().map(|session| session.user.clone());
        let initial_auth_creds = storage
            .session
            .as_ref()
            .map(|session| (storage.server_url.clone(), session.token.clone()));
        let storage_snapshot = Arc::new(Mutex::new(storage.clone()));
        let worker_storage_snapshot = storage_snapshot.clone();

        let (events_tx, events) = channel();
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let sharing_state = Arc::new(Mutex::new(initial_sharing));
        let worker_sharing = sharing_state.clone();
        let auth_credentials = Arc::new(Mutex::new(initial_auth_creds));
        let worker_creds = auth_credentials.clone();
        let relay_info = Arc::new(Mutex::new(RelayInfoResponse::default()));
        let worker_relay_info = relay_info.clone();
        let control_snapshot_notify = Arc::new(Notify::new());
        let worker_snapshot_notify = control_snapshot_notify.clone();

        let spawn_result = thread::Builder::new()
            .name("account-runtime".into())
            .spawn(move || {
                let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
                    return;
                };
                runtime.block_on(run_account_loop(
                    storage,
                    worker_storage_snapshot,
                    worker_sharing,
                    worker_creds,
                    worker_relay_info,
                    worker_snapshot_notify,
                    control_handler,
                    events_tx,
                    commands_rx,
                    stop_rx,
                    wake,
                ));
            });
        if let Err(error) = spawn_result {
            eprintln!("Failed to spawn account runtime thread: {error}");
        }

        Self {
            device_id,
            initial_server_url,
            initial_user,
            storage_snapshot,
            events,
            commands: commands_tx,
            sharing_state,
            auth_credentials,
            relay_info,
            control_snapshot_notify,
            _stop: stop_tx,
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn initial_server_url(&self) -> &str {
        &self.initial_server_url
    }

    pub fn initial_user(&self) -> Option<&AccountUser> {
        self.initial_user.as_ref()
    }

    pub fn storage_snapshot(&self) -> AccountStorage {
        self.storage_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn auth_credentials(&self) -> Option<(String, String)> {
        self.auth_credentials
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn relay_info(&self) -> RelayInfoResponse {
        self.relay_info
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    #[allow(dead_code)]
    pub fn relay_enabled(&self) -> bool {
        self.relay_info().enabled
    }

    #[allow(dead_code)]
    pub fn sign_in(&self, server_url: String, username: String, password: String) {
        self.sign_in_with_totp(server_url, username, password, None);
    }

    pub fn sign_in_with_totp(
        &self,
        server_url: String,
        username: String,
        password: String,
        totp_code: Option<String>,
    ) {
        let _ = self.commands.send(AccountCommand::SignIn {
            server_url,
            username,
            password,
            totp_code,
        });
    }

    pub fn register(
        &self,
        server_url: String,
        username: String,
        password: String,
        display_name: Option<String>,
        invite_code: Option<String>,
    ) {
        let _ = self.commands.send(AccountCommand::Register {
            server_url,
            username,
            password,
            display_name,
            invite_code: invite_code.filter(|s| !s.trim().is_empty()),
        });
    }

    pub fn sign_out(&self) {
        let _ = self.commands.send(AccountCommand::SignOut);
    }

    pub fn refresh_devices(&self) {
        let _ = self.commands.send(AccountCommand::RefreshDevices);
    }

    pub fn delete_device(&self, device_id: String) {
        let _ = self.commands.send(AccountCommand::DeleteDevice(device_id));
    }

    pub fn record_audit(&self, event: RecordAuditEventRequest) {
        let _ = self.commands.send(AccountCommand::RecordAudit {
            device_id: self.device_id.clone(),
            event,
        });
    }

    pub fn notify_control_snapshot(&self) {
        self.control_snapshot_notify.notify_one();
    }

    pub fn update_sharing(&self, snapshot: LocalSharingSnapshot) {
        let changed = {
            let mut guard = self
                .sharing_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *guard == snapshot {
                false
            } else {
                *guard = snapshot;
                true
            }
        };
        if changed {
            self.control_snapshot_notify.notify_one();
            let _ = self.commands.send(AccountCommand::SendHeartbeatNow);
        }
    }
}

fn current_control_credentials(
    storage: &AccountStorage,
    suppress_control_ws: bool,
) -> Option<ControlCredentials> {
    if suppress_control_ws {
        return None;
    }
    storage.session.as_ref().map(|session| ControlCredentials {
        server_url: storage.server_url.clone(),
        token: session.token.clone(),
        device_id: storage.device_id.clone(),
    })
}

fn sync_shared_credentials(
    storage: &AccountStorage,
    suppress_control_ws: bool,
    storage_snapshot: &Arc<Mutex<AccountStorage>>,
    auth_credentials: &Arc<Mutex<Option<(String, String)>>>,
    ws_creds_tx: &watch::Sender<Option<ControlCredentials>>,
) {
    *storage_snapshot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = storage.clone();
    let pair = storage
        .session
        .as_ref()
        .map(|s| (storage.server_url.clone(), s.token.clone()));
    *auth_credentials
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = pair;
    let next = current_control_credentials(storage, suppress_control_ws);
    if *ws_creds_tx.borrow() != next {
        let _ = ws_creds_tx.send(next);
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_account_loop(
    mut storage: AccountStorage,
    storage_snapshot: Arc<Mutex<AccountStorage>>,
    sharing_state: Arc<Mutex<LocalSharingSnapshot>>,
    auth_credentials: Arc<Mutex<Option<(String, String)>>>,
    relay_info: Arc<Mutex<RelayInfoResponse>>,
    control_snapshot_notify: Arc<Notify>,
    control_handler: Option<Arc<dyn HostControlHandler>>,
    events_tx: Sender<AccountEvent>,
    mut commands: mpsc::UnboundedReceiver<AccountCommand>,
    mut stop: oneshot::Receiver<()>,
    wake: Arc<Notify>,
) {
    let initial_suppress = snapshot_sharing(&sharing_state).suppress_heartbeat;
    let (ws_creds_tx, ws_creds_rx) =
        watch::channel(current_control_credentials(&storage, initial_suppress));
    let (ws_stop_tx, ws_stop_rx) = watch::channel(false);

    let ws_task = control_handler.map(|handler| {
        tokio::spawn(run_host_control_ws_loop(
            ws_creds_rx,
            control_snapshot_notify.clone(),
            handler,
            ws_stop_rx,
        ))
    });

    let mut heartbeat_tick = time::interval(HEARTBEAT_INTERVAL);
    heartbeat_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut refresh_tick = time::interval(DEVICES_REFRESH_INTERVAL);
    refresh_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Consume the immediate initial tick so we run startup sync explicitly below.
    heartbeat_tick.tick().await;
    refresh_tick.tick().await;

    let mut guard = HeartbeatGuardState::default();
    if storage.session.is_some() {
        sync_heartbeat_and_devices(
            &mut storage,
            &storage_snapshot,
            &sharing_state,
            &auth_credentials,
            &ws_creds_tx,
            &relay_info,
            &mut guard,
            &events_tx,
            &wake,
            true,
        )
        .await;
    }

    loop {
        tokio::select! {
            _ = &mut stop => break,
            Some(command) = commands.recv() => {
                handle_command(
                    command,
                    &mut storage,
                    &storage_snapshot,
                    &sharing_state,
                    &auth_credentials,
                    &ws_creds_tx,
                    &relay_info,
                    &mut guard,
                    &events_tx,
                    &wake,
                )
                .await;
            }
            _ = heartbeat_tick.tick(), if storage.session.is_some() => {
                send_heartbeat(
                    &mut storage,
                    &storage_snapshot,
                    &sharing_state,
                    &auth_credentials,
                    &ws_creds_tx,
                    &mut guard,
                    &events_tx,
                    &wake,
                )
                .await;
            }
            _ = refresh_tick.tick(), if storage.session.is_some() => {
                refresh_devices(
                    &mut storage,
                    &storage_snapshot,
                    &sharing_state,
                    &auth_credentials,
                    &ws_creds_tx,
                    &mut guard,
                    &events_tx,
                    &wake,
                )
                .await;
            }
        }
    }

    let _ = ws_stop_tx.send(true);
    if let Some(handle) = ws_task {
        let _ = timeout(Duration::from_secs(2), handle).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_command(
    command: AccountCommand,
    storage: &mut AccountStorage,
    storage_snapshot: &Arc<Mutex<AccountStorage>>,
    sharing_state: &Arc<Mutex<LocalSharingSnapshot>>,
    auth_credentials: &Arc<Mutex<Option<(String, String)>>>,
    ws_creds_tx: &watch::Sender<Option<ControlCredentials>>,
    relay_info: &Arc<Mutex<RelayInfoResponse>>,
    guard: &mut HeartbeatGuardState,
    events_tx: &Sender<AccountEvent>,
    wake: &Arc<Notify>,
) {
    match command {
        AccountCommand::SignIn {
            server_url,
            username,
            password,
            totp_code,
        } => {
            authenticate(
                storage,
                storage_snapshot,
                sharing_state,
                auth_credentials,
                ws_creds_tx,
                relay_info,
                guard,
                events_tx,
                wake,
                server_url,
                AuthRequest::SignIn {
                    username,
                    password,
                    totp_code,
                },
            )
            .await;
        }
        AccountCommand::Register {
            server_url,
            username,
            password,
            display_name,
            invite_code,
        } => {
            authenticate(
                storage,
                storage_snapshot,
                sharing_state,
                auth_credentials,
                ws_creds_tx,
                relay_info,
                guard,
                events_tx,
                wake,
                server_url,
                AuthRequest::Register {
                    username,
                    password,
                    display_name,
                    invite_code,
                },
            )
            .await;
        }
        AccountCommand::SignOut => {
            if let Some(session) = storage.session.take() {
                if let Ok(client) = AccountClient::new(&storage.server_url) {
                    let _ = client.logout(&session.token).await;
                }
                let _ = storage.save();
            }
            *relay_info
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = RelayInfoResponse::default();
            sync_shared_credentials(
                storage,
                snapshot_sharing(sharing_state).suppress_heartbeat,
                storage_snapshot,
                auth_credentials,
                ws_creds_tx,
            );
            emit(
                events_tx,
                wake,
                AccountEvent::SignedOut {
                    message: Some("Signed out.".to_owned()),
                    is_error: false,
                },
            );
        }
        AccountCommand::RefreshDevices => {
            if storage.session.is_some() {
                refresh_devices(
                    storage,
                    storage_snapshot,
                    sharing_state,
                    auth_credentials,
                    ws_creds_tx,
                    guard,
                    events_tx,
                    wake,
                )
                .await;
            }
        }
        AccountCommand::DeleteDevice(device_id) => {
            let Some(token) = storage.session.as_ref().map(|s| s.token.clone()) else {
                return;
            };
            let Ok(client) = AccountClient::new(&storage.server_url) else {
                emit(
                    events_tx,
                    wake,
                    AccountEvent::ActionError("Invalid account server URL.".to_owned()),
                );
                return;
            };
            match client.delete_device(&token, &device_id).await {
                Ok(()) => {
                    emit(events_tx, wake, AccountEvent::DeviceRemoved(device_id));
                    refresh_devices(
                        storage,
                        storage_snapshot,
                        sharing_state,
                        auth_credentials,
                        ws_creds_tx,
                        guard,
                        events_tx,
                        wake,
                    )
                    .await;
                }
                Err(error) => {
                    if is_unauthorized_error(&error) {
                        expire_session(
                            storage,
                            storage_snapshot,
                            auth_credentials,
                            ws_creds_tx,
                            events_tx,
                            wake,
                        );
                    } else {
                        emit(
                            events_tx,
                            wake,
                            AccountEvent::ActionError(format!("{error:#}")),
                        );
                    }
                }
            }
        }
        AccountCommand::SendHeartbeatNow => {
            sync_shared_credentials(
                storage,
                snapshot_sharing(sharing_state).suppress_heartbeat,
                storage_snapshot,
                auth_credentials,
                ws_creds_tx,
            );
            if storage.session.is_some() {
                sync_heartbeat_and_devices(
                    storage,
                    storage_snapshot,
                    sharing_state,
                    auth_credentials,
                    ws_creds_tx,
                    relay_info,
                    guard,
                    events_tx,
                    wake,
                    false,
                )
                .await;
            }
        }
        AccountCommand::RecordAudit { device_id, event } => {
            let Some(token) = storage.session.as_ref().map(|s| s.token.clone()) else {
                return;
            };
            let Ok(client) = AccountClient::new(&storage.server_url) else {
                return;
            };
            // Best-effort fire-and-forget audit event: never block heartbeats or streaming.
            tokio::spawn(async move {
                let _ = client.record_device_audit(&token, &device_id, &event).await;
            });
        }
    }
}

enum AuthRequest {
    SignIn {
        username: String,
        password: String,
        totp_code: Option<String>,
    },
    Register {
        username: String,
        password: String,
        display_name: Option<String>,
        invite_code: Option<String>,
    },
}

#[allow(clippy::too_many_arguments)]
async fn authenticate(
    storage: &mut AccountStorage,
    storage_snapshot: &Arc<Mutex<AccountStorage>>,
    sharing_state: &Arc<Mutex<LocalSharingSnapshot>>,
    auth_credentials: &Arc<Mutex<Option<(String, String)>>>,
    ws_creds_tx: &watch::Sender<Option<ControlCredentials>>,
    relay_info: &Arc<Mutex<RelayInfoResponse>>,
    guard: &mut HeartbeatGuardState,
    events_tx: &Sender<AccountEvent>,
    wake: &Arc<Notify>,
    server_url: String,
    request: AuthRequest,
) {
    emit(events_tx, wake, AccountEvent::AuthBusy(true));
    let client = match AccountClient::new(&server_url) {
        Ok(client) => client,
        Err(error) => {
            emit(events_tx, wake, AccountEvent::AuthBusy(false));
            emit(
                events_tx,
                wake,
                AccountEvent::AuthError(format!("{error:#}")),
            );
            return;
        }
    };
    let device_label = Some(format!("{} ({})", local_hostname(), host_platform()));
    let result = match request {
        AuthRequest::SignIn {
            username,
            password,
            totp_code,
        } => {
            client
                .login_with_options(&LoginRequest {
                    username,
                    password,
                    totp_code,
                    device_label,
                })
                .await
        }
        AuthRequest::Register {
            username,
            password,
            display_name,
            invite_code,
        } => {
            client
                .register_with_options(&RegisterRequest {
                    username,
                    password,
                    display_name,
                    invite_code,
                    device_label,
                })
                .await
        }
    };
    match result {
        Ok(session) => {
            storage.server_url = client.base_url().to_owned();
            storage.session = Some(session.clone());
            if let Err(error) = storage.save() {
                emit(
                    events_tx,
                    wake,
                    AccountEvent::ActionError(format!(
                        "Signed in, but could not save local credentials: {error:#}"
                    )),
                );
            }
            sync_shared_credentials(
                storage,
                snapshot_sharing(sharing_state).suppress_heartbeat,
                storage_snapshot,
                auth_credentials,
                ws_creds_tx,
            );
            emit(events_tx, wake, AccountEvent::AuthBusy(false));
            emit(
                events_tx,
                wake,
                AccountEvent::SignedIn {
                    server_url: storage.server_url.clone(),
                    user: session.user,
                },
            );
            sync_heartbeat_and_devices(
                storage,
                storage_snapshot,
                sharing_state,
                auth_credentials,
                ws_creds_tx,
                relay_info,
                guard,
                events_tx,
                wake,
                false,
            )
            .await;
        }
        Err(error) => {
            emit(events_tx, wake, AccountEvent::AuthBusy(false));
            if is_totp_required_error(&error) {
                emit(
                    events_tx,
                    wake,
                    AccountEvent::TotpRequired(format!("{error:#}")),
                );
            } else {
                emit(
                    events_tx,
                    wake,
                    AccountEvent::AuthError(format!("{error:#}")),
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn sync_heartbeat_and_devices(
    storage: &mut AccountStorage,
    storage_snapshot: &Arc<Mutex<AccountStorage>>,
    sharing_state: &Arc<Mutex<LocalSharingSnapshot>>,
    auth_credentials: &Arc<Mutex<Option<(String, String)>>>,
    ws_creds_tx: &watch::Sender<Option<ControlCredentials>>,
    relay_info: &Arc<Mutex<RelayInfoResponse>>,
    guard: &mut HeartbeatGuardState,
    events_tx: &Sender<AccountEvent>,
    wake: &Arc<Notify>,
    validate_session: bool,
) {
    let Some(token) = storage.session.as_ref().map(|s| s.token.clone()) else {
        return;
    };
    let Ok(client) = AccountClient::new(&storage.server_url) else {
        return;
    };
    let fetched_relay_info = match client.relay_info().await {
        Ok(info) => Some(info),
        Err(_) => client.health().await.ok().map(|health| RelayInfoResponse {
            enabled: health.relay_enabled,
            ..Default::default()
        }),
    };
    if let Some(next_info) = fetched_relay_info {
        let changed = {
            let mut slot = relay_info
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *slot != next_info {
                *slot = next_info.clone();
                true
            } else {
                false
            }
        };
        if changed {
            emit(events_tx, wake, AccountEvent::RelayInfoUpdated(next_info));
        }
    }
    if validate_session {
        match client.me(&token).await {
            Ok(user) => {
                if let Some(session) = storage.session.as_mut()
                    && session.user != user
                {
                    session.user = user.clone();
                    let _ = storage.save();
                    *storage_snapshot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = storage.clone();
                }
                emit(
                    events_tx,
                    wake,
                    AccountEvent::SignedIn {
                        server_url: storage.server_url.clone(),
                        user,
                    },
                );
            }
            Err(error) if is_unauthorized_error(&error) => {
                expire_session(
                    storage,
                    storage_snapshot,
                    auth_credentials,
                    ws_creds_tx,
                    events_tx,
                    wake,
                );
                return;
            }
            Err(_) => {}
        }
    }

    let snapshot = snapshot_sharing(sharing_state);
    if !snapshot.sharing && !guard.local_was_sharing {
        match client.list_devices(&token).await {
            Ok(devices) => {
                guard.observe_devices(&storage.device_id, &devices, snapshot.sharing);
                emit(events_tx, wake, AccountEvent::DevicesUpdated(devices));
            }
            Err(error) if is_unauthorized_error(&error) => {
                expire_session(
                    storage,
                    storage_snapshot,
                    auth_credentials,
                    ws_creds_tx,
                    events_tx,
                    wake,
                );
                return;
            }
            Err(error) => {
                emit(
                    events_tx,
                    wake,
                    AccountEvent::DevicesSyncFailed(error.to_string()),
                );
            }
        }
        if guard.should_send_heartbeat(&snapshot) {
            let heartbeat = snapshot.to_heartbeat(&storage.device_id);
            if let Err(error) = client.heartbeat(&token, &heartbeat).await
                && is_unauthorized_error(&error)
            {
                expire_session(
                    storage,
                    storage_snapshot,
                    auth_credentials,
                    ws_creds_tx,
                    events_tx,
                    wake,
                );
            }
        }
        return;
    }

    if guard.should_send_heartbeat(&snapshot) {
        let heartbeat = snapshot.to_heartbeat(&storage.device_id);
        if let Err(error) = client.heartbeat(&token, &heartbeat).await
            && is_unauthorized_error(&error)
        {
            expire_session(
                storage,
                storage_snapshot,
                auth_credentials,
                ws_creds_tx,
                events_tx,
                wake,
            );
            return;
        }
    }

    match client.list_devices(&token).await {
        Ok(devices) => {
            guard.observe_devices(&storage.device_id, &devices, snapshot.sharing);
            emit(events_tx, wake, AccountEvent::DevicesUpdated(devices));
        }
        Err(error) if is_unauthorized_error(&error) => {
            expire_session(
                storage,
                storage_snapshot,
                auth_credentials,
                ws_creds_tx,
                events_tx,
                wake,
            );
        }
        Err(error) => {
            emit(
                events_tx,
                wake,
                AccountEvent::DevicesSyncFailed(error.to_string()),
            );
        }
    }
}

async fn send_heartbeat(
    storage: &mut AccountStorage,
    storage_snapshot: &Arc<Mutex<AccountStorage>>,
    sharing_state: &Arc<Mutex<LocalSharingSnapshot>>,
    auth_credentials: &Arc<Mutex<Option<(String, String)>>>,
    ws_creds_tx: &watch::Sender<Option<ControlCredentials>>,
    guard: &mut HeartbeatGuardState,
    events_tx: &Sender<AccountEvent>,
    wake: &Arc<Notify>,
) {
    let snapshot = snapshot_sharing(sharing_state);
    if !guard.should_send_heartbeat(&snapshot) {
        return;
    }
    let Some(token) = storage.session.as_ref().map(|s| s.token.clone()) else {
        return;
    };
    let Ok(client) = AccountClient::new(&storage.server_url) else {
        return;
    };
    let heartbeat = snapshot.to_heartbeat(&storage.device_id);
    if let Err(error) = client.heartbeat(&token, &heartbeat).await
        && is_unauthorized_error(&error)
    {
        expire_session(
            storage,
            storage_snapshot,
            auth_credentials,
            ws_creds_tx,
            events_tx,
            wake,
        );
    }
}

async fn refresh_devices(
    storage: &mut AccountStorage,
    storage_snapshot: &Arc<Mutex<AccountStorage>>,
    sharing_state: &Arc<Mutex<LocalSharingSnapshot>>,
    auth_credentials: &Arc<Mutex<Option<(String, String)>>>,
    ws_creds_tx: &watch::Sender<Option<ControlCredentials>>,
    guard: &mut HeartbeatGuardState,
    events_tx: &Sender<AccountEvent>,
    wake: &Arc<Notify>,
) {
    let Some(token) = storage.session.as_ref().map(|s| s.token.clone()) else {
        return;
    };
    let Ok(client) = AccountClient::new(&storage.server_url) else {
        return;
    };
    let local_sharing = snapshot_sharing(sharing_state).sharing;
    match client.list_devices(&token).await {
        Ok(devices) => {
            guard.observe_devices(&storage.device_id, &devices, local_sharing);
            emit(events_tx, wake, AccountEvent::DevicesUpdated(devices));
        }
        Err(error) if is_unauthorized_error(&error) => {
            expire_session(
                storage,
                storage_snapshot,
                auth_credentials,
                ws_creds_tx,
                events_tx,
                wake,
            );
        }
        Err(error) => {
            emit(
                events_tx,
                wake,
                AccountEvent::DevicesSyncFailed(error.to_string()),
            );
        }
    }
}

fn snapshot_sharing(sharing_state: &Arc<Mutex<LocalSharingSnapshot>>) -> LocalSharingSnapshot {
    sharing_state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn expire_session(
    storage: &mut AccountStorage,
    storage_snapshot: &Arc<Mutex<AccountStorage>>,
    auth_credentials: &Arc<Mutex<Option<(String, String)>>>,
    ws_creds_tx: &watch::Sender<Option<ControlCredentials>>,
    events_tx: &Sender<AccountEvent>,
    wake: &Arc<Notify>,
) {
    storage.clear_session();
    let _ = storage.save();
    sync_shared_credentials(
        storage,
        false,
        storage_snapshot,
        auth_credentials,
        ws_creds_tx,
    );
    emit(
        events_tx,
        wake,
        AccountEvent::SignedOut {
            message: Some("Session expired. Please sign in again.".to_owned()),
            is_error: true,
        },
    );
}

fn emit(events_tx: &Sender<AccountEvent>, wake: &Arc<Notify>, event: AccountEvent) {
    let _ = events_tx.send(event);
    wake.notify_one();
}

fn is_unauthorized_error(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<AccountError>()
        .is_some_and(AccountError::is_unauthorized)
}

fn is_totp_required_error(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<AccountError>()
        .is_some_and(AccountError::is_totp_required)
}

// ============================================================================
// Persistent RFC 6455 Host Control WebSocket Client
// ============================================================================

/// Computes capped exponential reconnect backoff (`1s, 2s, 4s, 8s, 16s, 30s`).
pub fn reconnect_backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.min(5);
    let secs = WS_BACKOFF_INITIAL_SECS
        .saturating_mul(1u64 << shift)
        .min(WS_BACKOFF_MAX_SECS);
    Duration::from_secs(secs)
}

async fn run_host_control_ws_loop(
    mut creds_rx: watch::Receiver<Option<ControlCredentials>>,
    snapshot_notify: Arc<Notify>,
    handler: Arc<dyn HostControlHandler>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut attempt: u32 = 0;

    loop {
        if *stop_rx.borrow() {
            break;
        }
        let Some(creds) = creds_rx.borrow().clone() else {
            attempt = 0;
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                changed = creds_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
            continue;
        };

        let connected_at = Instant::now();
        match connect_control_ws(&creds.server_url, &creds.token, &creds.device_id).await {
            Ok(stream) => {
                attempt = 0;
                let _ = serve_control_ws_session(
                    stream,
                    &creds,
                    &mut creds_rx,
                    &snapshot_notify,
                    &handler,
                    &mut stop_rx,
                )
                .await;
                if connected_at.elapsed() >= Duration::from_secs(10) {
                    attempt = 0;
                }
            }
            Err(err) => {
                let is_auth_reject =
                    err.to_string().contains("HTTP 401") || err.to_string().contains("HTTP 403");
                if is_auth_reject {
                    attempt = attempt.max(4);
                }
            }
        }

        if *stop_rx.borrow() {
            break;
        }

        let delay = reconnect_backoff_delay(attempt);
        attempt = attempt.saturating_add(1);
        tokio::select! {
            _ = time::sleep(delay) => {}
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            changed = creds_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                attempt = 0;
            }
        }
    }
}

struct PrefixedStream<S> {
    prefix: Vec<u8>,
    offset: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    fn new(inner: S, prefix: Vec<u8>) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        if self.offset < self.prefix.len() {
            let remaining = &self.prefix[self.offset..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.offset += to_copy;
            if self.offset == self.prefix.len() {
                self.prefix.clear();
                self.offset = 0;
            }
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn connect_control_ws(
    server_url: &str,
    token: &str,
    device_id: &str,
) -> Result<PrefixedStream<AccountStream>> {
    let client = AccountClient::new(server_url)?;
    let ws_path = client.host_control_ws_path(device_id);
    let key_bytes = pseudo_random_bytes_16();
    let ws_key = base64_encode(&key_bytes);
    let expected_accept = compute_ws_accept(&ws_key);

    let request = format!(
        "GET {ws_path} HTTP/1.1\r\n\
         Host: {}\r\n\
         Authorization: Bearer {}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {ws_key}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n",
        client.host_header(),
        token.trim(),
    );

    timeout(WS_CONNECT_TIMEOUT, async {
        let mut stream = client
            .connect_stream()
            .await
            .with_context(|| format!("connect WS control channel at {}", client.base_url()))?;
        stream.write_all(request.as_bytes()).await?;
        stream.flush().await?;

        let mut header_buf = Vec::with_capacity(512);
        let mut chunk = [0u8; 512];
        let header_end = loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                bail!("WebSocket handshake closed before HTTP headers completed.");
            }
            header_buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_http_header_end(&header_buf) {
                break pos;
            }
            if header_buf.len() > WS_MAX_HEADER_BYTES {
                bail!("WebSocket handshake response headers exceeded limit.");
            }
        };

        let header_text = std::str::from_utf8(&header_buf[..header_end])
            .context("Non-UTF-8 WebSocket handshake response")?;
        validate_ws_handshake_response(header_text, &expected_accept)?;

        let leftover = header_buf[header_end + 4..].to_vec();
        Ok(PrefixedStream::new(stream, leftover))
    })
    .await
    .map_err(|_| anyhow!("Timed out connecting to host control WebSocket."))?
}

fn find_http_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

pub(crate) fn validate_ws_handshake_response(
    response_headers: &str,
    expected_accept: &str,
) -> Result<()> {
    let mut lines = response_headers.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| anyhow!("Empty WebSocket handshake response."))?;
    let mut status_parts = status_line.split_whitespace();
    let _http_ver = status_parts.next().unwrap_or("");
    let status_code = status_parts.next().unwrap_or("");
    if status_code != "101" {
        bail!("WebSocket upgrade rejected (HTTP {status_code}): {status_line}");
    }

    let mut upgrade_ok = false;
    let mut connection_ok = false;
    let mut accept_value: Option<&str> = None;

    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let name = name.trim();
            let val = val.trim();
            if name.eq_ignore_ascii_case("upgrade") {
                if val
                    .split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("websocket"))
                {
                    upgrade_ok = true;
                }
            } else if name.eq_ignore_ascii_case("connection") {
                if val
                    .split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
                {
                    connection_ok = true;
                }
            } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
                accept_value = Some(val);
            }
        }
    }

    ensure!(upgrade_ok, "Missing Upgrade: websocket response header.");
    ensure!(
        connection_ok,
        "Missing Connection: Upgrade response header."
    );
    ensure!(
        accept_value == Some(expected_accept),
        "Invalid Sec-WebSocket-Accept header."
    );
    Ok(())
}

async fn serve_control_ws_session(
    stream: PrefixedStream<AccountStream>,
    creds: &ControlCredentials,
    creds_rx: &mut watch::Receiver<Option<ControlCredentials>>,
    snapshot_notify: &Arc<Notify>,
    handler: &Arc<dyn HostControlHandler>,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<()> {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = WsClientReader::new(read_half);

    // Send initial Hello with current snapshot.
    let initial_snapshot = handler.current_snapshot(&creds.device_id);
    let hello = HostToServerEvent::Hello {
        device_id: creds.device_id.clone(),
        snapshot: Some(initial_snapshot),
    };
    send_ws_json(&mut write_half, &hello).await?;

    // Run `WsClientReader::read_message` on a dedicated task so `AsyncReadExt::read_exact`
    // is never cancelled mid-frame by `tokio::select!`.
    let (in_tx, mut in_rx) = mpsc::channel::<Result<Option<WsFrameMessage>>>(32);
    let reader_task = tokio::spawn(async move {
        loop {
            match reader.read_message().await {
                Ok(Some(msg)) => {
                    if in_tx.send(Ok(Some(msg))).await.is_err() {
                        break;
                    }
                }
                Ok(None) => {
                    let _ = in_tx.send(Ok(None)).await;
                    break;
                }
                Err(err) => {
                    let _ = in_tx.send(Err(err)).await;
                    break;
                }
            }
        }
    });
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _reader_guard = AbortOnDrop(reader_task);

    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    let mut ping_tick = time::interval(WS_PING_INTERVAL);
    ping_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ping_tick.tick().await;
    let mut last_rx = Instant::now();

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    let close = encode_ws_frame(WS_OPCODE_CLOSE, &1000u16.to_be_bytes(), Some(random_mask_key()));
                    let _ = write_half.write_all(&close).await;
                    let _ = write_half.flush().await;
                    break;
                }
            }
            changed = creds_rx.changed() => {
                if changed.is_err() || creds_rx.borrow().as_ref() != Some(creds) {
                    let close = encode_ws_frame(WS_OPCODE_CLOSE, &1000u16.to_be_bytes(), Some(random_mask_key()));
                    let _ = write_half.write_all(&close).await;
                    let _ = write_half.flush().await;
                    break;
                }
            }
            _ = snapshot_notify.notified() => {
                let snap = handler.current_snapshot(&creds.device_id);
                let event = HostToServerEvent::SnapshotUpdate { snapshot: snap };
                send_ws_json(&mut write_half, &event).await?;
            }
            Some(frame) = out_rx.recv() => {
                write_half.write_all(&frame).await?;
                write_half.flush().await?;
            }
            _ = ping_tick.tick() => {
                if last_rx.elapsed() > WS_IDLE_TIMEOUT {
                    bail!("Host control WebSocket timed out.");
                }
                let ping = encode_ws_frame(WS_OPCODE_PING, b"keepalive", Some(random_mask_key()));
                write_half.write_all(&ping).await?;
                write_half.flush().await?;
            }
            incoming = in_rx.recv() => {
                let Some(incoming) = incoming else {
                    break;
                };
                match incoming? {
                    None => break,
                    Some(WsFrameMessage::Ping(payload)) => {
                        last_rx = Instant::now();
                        let pong = encode_ws_frame(WS_OPCODE_PONG, &payload, Some(random_mask_key()));
                        write_half.write_all(&pong).await?;
                        write_half.flush().await?;
                    }
                    Some(WsFrameMessage::Pong(_)) => {
                        last_rx = Instant::now();
                    }
                    Some(WsFrameMessage::Close(_)) => {
                        let close = encode_ws_frame(WS_OPCODE_CLOSE, &1000u16.to_be_bytes(), Some(random_mask_key()));
                        let _ = write_half.write_all(&close).await;
                        let _ = write_half.flush().await;
                        break;
                    }
                    Some(WsFrameMessage::Text(text)) => {
                        last_rx = Instant::now();
                        if let Ok(envelope) = serde_json::from_str::<ServerControlEnvelope>(&text) {
                            let handler = handler.clone();
                            let device_id = creds.device_id.clone();
                            let out_tx = out_tx.clone();
                            let async_approval_rx = match &envelope.command {
                                ServerToHostCommand::RequestApproval {
                                    request_id: approval_id,
                                    viewer_label,
                                    permission,
                                    source_ip,
                                } => handler.start_approval(
                                    &device_id,
                                    approval_id.clone(),
                                    viewer_label.clone(),
                                    permission.clone(),
                                    source_ip.clone(),
                                ),
                                _ => None,
                            };
                            if let Some(rx) = async_approval_rx {
                                let envelope_request_id = envelope.request_id;
                                tokio::spawn(async move {
                                    let Ok(outcome) = rx.await else {
                                        return;
                                    };
                                    let reply = host_outcome_to_ws_event(
                                        envelope_request_id,
                                        outcome,
                                    );
                                    if let Ok(json) = serde_json::to_string(&reply) {
                                        let frame = encode_ws_frame(
                                            WS_OPCODE_TEXT,
                                            json.as_bytes(),
                                            Some(random_mask_key()),
                                        );
                                        let _ = out_tx.send(frame).await;
                                    }
                                });
                            } else {
                                tokio::task::spawn_blocking(move || {
                                    let request_id = envelope.request_id;
                                    let outcome = handler.execute_command(
                                        &device_id,
                                        &request_id,
                                        envelope.command,
                                    );
                                    let reply = host_outcome_to_ws_event(request_id, outcome);
                                    if let Ok(json) = serde_json::to_string(&reply) {
                                        let frame = encode_ws_frame(
                                            WS_OPCODE_TEXT,
                                            json.as_bytes(),
                                            Some(random_mask_key()),
                                        );
                                        let _ = out_tx.blocking_send(frame);
                                    }
                                });
                            }
                        }
                    }
                    Some(WsFrameMessage::Binary(_)) => {
                        last_rx = Instant::now();
                    }
                }
            }
        }
    }

    Ok(())
}

fn host_outcome_to_ws_event(request_id: String, outcome: HostCommandOutcome) -> HostToServerEvent {
    match outcome {
        HostCommandOutcome::CommandResult {
            ok,
            message,
            snapshot,
        } => HostToServerEvent::CommandResult {
            request_id,
            ok,
            message,
            snapshot,
        },
        HostCommandOutcome::ApprovalDecision {
            request_id: approval_id,
            approved,
            reason,
        } => HostToServerEvent::ApprovalDecision {
            request_id: approval_id,
            approved,
            reason,
        },
        HostCommandOutcome::WebRtcAnswer(answer) => HostToServerEvent::WebRtcAnswer {
            request_id,
            ok: answer.ok,
            answer_sdp: answer.answer_sdp,
            width: answer.width,
            height: answer.height,
            fps: answer.fps,
            codec: answer.codec,
            hdr: answer.hdr,
            can_control: answer.can_control,
            status_code: answer.status_code,
            error: answer.error,
        },
    }
}

async fn send_ws_json<W: AsyncWrite + Unpin>(
    writer: &mut W,
    event: &HostToServerEvent,
) -> Result<()> {
    let text = serde_json::to_string(event)?;
    let frame = encode_ws_frame(WS_OPCODE_TEXT, text.as_bytes(), Some(random_mask_key()));
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
pub enum WsFrameMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

/// Encodes a single RFC 6455 WebSocket frame (FIN=1). Clients MUST pass `Some(mask_key)`.
pub fn encode_ws_frame(opcode: u8, payload: &[u8], mask_key: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0F));
    let mask_bit = if mask_key.is_some() { 0x80 } else { 0x00 };
    if payload.len() <= 125 {
        out.push(mask_bit | (payload.len() as u8));
    } else if payload.len() <= u16::MAX as usize {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    if let Some(mask) = mask_key {
        out.extend_from_slice(&mask);
        for (i, &byte) in payload.iter().enumerate() {
            out.push(byte ^ mask[i & 3]);
        }
    } else {
        out.extend_from_slice(payload);
    }
    out
}

/// Stateful RFC 6455 frame reader supporting fragmentation and interleaved control frames.
pub struct WsClientReader<R> {
    reader: R,
    max_message_bytes: usize,
    frag_opcode: Option<u8>,
    frag_buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> WsClientReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            max_message_bytes: WS_MAX_MESSAGE_BYTES,
            frag_opcode: None,
            frag_buf: Vec::new(),
        }
    }

    pub async fn read_message(&mut self) -> Result<Option<WsFrameMessage>> {
        loop {
            let mut head = [0u8; 2];
            match self.reader.read_exact(&mut head).await {
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(err) => return Err(err.into()),
            }

            let fin = (head[0] & 0x80) != 0;
            let rsv = head[0] & 0x70;
            ensure!(rsv == 0, "Unsupported non-zero WebSocket RSV bits.");
            let opcode = head[0] & 0x0F;
            let masked = (head[1] & 0x80) != 0;
            let len7 = head[1] & 0x7F;
            let payload_len: usize = match len7 {
                0..=125 => usize::from(len7),
                126 => {
                    let mut ext = [0u8; 2];
                    self.reader.read_exact(&mut ext).await?;
                    usize::from(u16::from_be_bytes(ext))
                }
                127 => {
                    let mut ext = [0u8; 8];
                    self.reader.read_exact(&mut ext).await?;
                    let raw = u64::from_be_bytes(ext);
                    ensure!(
                        (raw & (1u64 << 63)) == 0,
                        "Invalid 64-bit WebSocket length."
                    );
                    usize::try_from(raw)
                        .map_err(|_| anyhow!("WebSocket payload length exceeds usize."))?
                }
                _ => unreachable!(),
            };

            let is_control = (opcode & 0x08) != 0;
            if is_control {
                ensure!(fin, "WebSocket control frames must not be fragmented.");
                ensure!(
                    payload_len <= 125,
                    "WebSocket control frame exceeds 125 bytes."
                );
            } else {
                ensure!(
                    payload_len <= self.max_message_bytes
                        && self.frag_buf.len().saturating_add(payload_len)
                            <= self.max_message_bytes,
                    "WebSocket message exceeds maximum allowed size."
                );
            }

            let mask_key = if masked {
                let mut key = [0u8; 4];
                self.reader.read_exact(&mut key).await?;
                Some(key)
            } else {
                None
            };

            let mut payload = vec![0u8; payload_len];
            if payload_len > 0 {
                self.reader.read_exact(&mut payload).await?;
            }
            if let Some(key) = mask_key {
                for (i, byte) in payload.iter_mut().enumerate() {
                    *byte ^= key[i & 3];
                }
            }

            match opcode {
                WS_OPCODE_PING => return Ok(Some(WsFrameMessage::Ping(payload))),
                WS_OPCODE_PONG => return Ok(Some(WsFrameMessage::Pong(payload))),
                WS_OPCODE_CLOSE => {
                    let info = if payload.len() >= 2 {
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
                        Some((code, reason))
                    } else {
                        None
                    };
                    return Ok(Some(WsFrameMessage::Close(info)));
                }
                WS_OPCODE_TEXT | WS_OPCODE_BINARY => {
                    ensure!(
                        self.frag_opcode.is_none(),
                        "Received new data frame before fragmented message finished."
                    );
                    if fin {
                        return Ok(Some(decode_ws_data_message(opcode, payload)?));
                    }
                    self.frag_opcode = Some(opcode);
                    self.frag_buf = payload;
                }
                WS_OPCODE_CONTINUATION => {
                    let Some(initial) = self.frag_opcode else {
                        bail!("Unexpected WebSocket continuation frame.");
                    };
                    self.frag_buf.extend_from_slice(&payload);
                    if fin {
                        self.frag_opcode = None;
                        let complete = std::mem::take(&mut self.frag_buf);
                        return Ok(Some(decode_ws_data_message(initial, complete)?));
                    }
                }
                _ => bail!("Unsupported WebSocket opcode 0x{opcode:x}."),
            }
        }
    }
}

fn decode_ws_data_message(opcode: u8, payload: Vec<u8>) -> Result<WsFrameMessage> {
    if opcode == WS_OPCODE_TEXT {
        let text = String::from_utf8(payload).context("Invalid UTF-8 in WebSocket text frame")?;
        Ok(WsFrameMessage::Text(text))
    } else {
        Ok(WsFrameMessage::Binary(payload))
    }
}

/// Computes RFC 6455 `Sec-WebSocket-Accept` = `Base64(SHA1(key + GUID))`.
pub fn compute_ws_accept(sec_websocket_key: &str) -> String {
    let mut input = Vec::with_capacity(sec_websocket_key.len() + WS_ACCEPT_GUID.len());
    input.extend_from_slice(sec_websocket_key.trim().as_bytes());
    input.extend_from_slice(WS_ACCEPT_GUID.as_bytes());
    base64_encode(&sha1_digest(&input))
}

/// Pure-Rust FIPS 180-4 SHA-1 used exclusively for RFC 6455 `Sec-WebSocket-Accept`.
pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Pure-Rust standard Base64 encoder (RFC 4648 with `=` padding).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        out.push(TABLE[usize::from(b0 >> 2)] as char);
        out.push(TABLE[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))] as char);
        if i + 1 < input.len() {
            out.push(TABLE[usize::from(((b1 & 0x0F) << 2) | (b2 >> 6))] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[usize::from(b2 & 0x3F)] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn pseudo_random_bytes_16() -> [u8; 16] {
    let mut out = [0u8; 16];
    for chunk in out.chunks_exact_mut(8) {
        let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(seq);
        hasher.write_u64(now);
        hasher.write_u32(std::process::id());
        chunk.copy_from_slice(&hasher.finish().to_ne_bytes());
    }
    out
}

fn random_mask_key() -> [u8; 4] {
    let bytes = pseudo_random_bytes_16();
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

// ============================================================================
// Wake-on-LAN (WOL), MAC Address Discovery & Live Telemetry
// ============================================================================

/// Parses a MAC address in `AA:BB:CC:DD:EE:FF`, `AA-BB-CC-DD-EE-FF`, or `AABBCCDDEEFF` form.
pub fn parse_mac_address(raw: &str) -> Option<[u8; 6]> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let hex_only: String = if trimmed.contains(':') || trimmed.contains('-') {
        let sep = if trimmed.contains(':') { ':' } else { '-' };
        let parts: Vec<&str> = trimmed.split(sep).collect();
        if parts.len() != 6 || parts.iter().any(|p| p.len() != 2) {
            return None;
        }
        parts.concat()
    } else {
        if trimmed.len() != 12 {
            return None;
        }
        trimmed.to_owned()
    };
    let bytes = hex_only.as_bytes();
    if bytes.len() != 12 {
        return None;
    }
    let mut out = [0u8; 6];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let hi = decode_hex_nibble(pair[0])?;
        let lo = decode_hex_nibble(pair[1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Formats a 6-byte MAC address as uppercase colon-separated hex (`AA:BB:CC:DD:EE:FF`).
pub fn format_mac_address(mac: [u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Returns `true` for non-zero, non-broadcast, unicast LAN interface MAC addresses.
pub fn is_usable_interface_mac(mac: [u8; 6]) -> bool {
    mac != [0u8; 6] && mac != [0xFFu8; 6] && (mac[0] & 0x01) == 0
}

/// Builds a standard 102-byte Wake-on-LAN Magic Packet (`6 x 0xFF` + `16 x MAC`).
pub fn build_wol_magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut packet = [0u8; 102];
    packet[..6].fill(0xFF);
    for i in 0..16 {
        let start = 6 + i * 6;
        packet[start..start + 6].copy_from_slice(&mac);
    }
    packet
}

/// Sends a real UDP Wake-on-LAN Magic Packet to `broadcast_addr` (or local LAN broadcast targets).
pub fn send_wol_packet(mac_address: &str, broadcast_addr: Option<&str>) -> Result<String> {
    let mac = parse_mac_address(mac_address)
        .ok_or_else(|| anyhow!("Invalid MAC address `{mac_address}`."))?;
    ensure!(
        mac != [0u8; 6] && mac != [0xFFu8; 6],
        "Refusing to send Wake-on-LAN for all-zero or broadcast MAC address."
    );
    let packet = build_wol_magic_packet(mac);
    let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .context("Failed to bind local UDP socket for Wake-on-LAN")?;
    socket
        .set_broadcast(true)
        .context("Failed to enable UDP broadcast for Wake-on-LAN")?;

    let mut targets: Vec<SocketAddrV4> = Vec::new();
    if let Some(raw_target) = broadcast_addr.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = if let Ok(addr) = raw_target.parse::<SocketAddrV4>() {
            addr
        } else if let Ok(ip) = raw_target.parse::<Ipv4Addr>() {
            SocketAddrV4::new(ip, DEFAULT_WOL_PORT)
        } else {
            bail!("Invalid Wake-on-LAN broadcast address `{raw_target}`.");
        };
        targets.push(parsed);
    } else {
        for iface in if_addrs::get_if_addrs().unwrap_or_default() {
            if let if_addrs::IfAddr::V4(v4) = iface.addr
                && !v4.ip.is_loopback()
                && let Some(bcast) = v4.broadcast
            {
                let target = SocketAddrV4::new(bcast, DEFAULT_WOL_PORT);
                if !targets.contains(&target) {
                    targets.push(target);
                }
            }
        }
        let limited = SocketAddrV4::new(Ipv4Addr::BROADCAST, DEFAULT_WOL_PORT);
        if !targets.contains(&limited) {
            targets.push(limited);
        }
    }

    let mut sent_any = false;
    let mut last_err = None;
    for target in targets {
        match socket.send_to(&packet, target) {
            Ok(_) => sent_any = true,
            Err(err) => last_err = Some(err),
        }
    }
    if !sent_any {
        return Err(last_err
            .map(anyhow::Error::from)
            .unwrap_or_else(|| anyhow!("No Wake-on-LAN broadcast target succeeded.")));
    }
    Ok(format_mac_address(mac))
}

/// Returns the cached primary LAN interface MAC address (OS-native, zero subprocesses).
pub fn primary_lan_mac_address() -> Option<String> {
    CACHED_PRIMARY_MAC
        .get_or_init(discover_primary_lan_mac_address)
        .clone()
}

fn best_local_ipv4_interface() -> Option<(String, Ipv4Addr)> {
    let mut candidates: Vec<(u8, String, Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v4) if network::is_allowed_ip(v4.ip) => {
                let rank = if v4.ip.is_loopback() {
                    3
                } else if v4.ip.is_link_local() {
                    2
                } else if v4.ip.is_private() {
                    0
                } else {
                    1
                };
                Some((rank, iface.name, v4.ip))
            }
            _ => None,
        })
        .collect();
    candidates.sort_by(|a, b| (a.0, a.2).cmp(&(b.0, b.2)));
    candidates
        .into_iter()
        .next()
        .map(|(_, name, ip)| (name, ip))
}

fn discover_primary_lan_mac_address() -> Option<String> {
    let (iface_name, local_ip) = best_local_ipv4_interface()?;
    if local_ip.is_loopback() {
        return None;
    }

    #[cfg(target_os = "macos")]
    {
        discover_macos_interface_mac(&iface_name)
            .filter(|&mac| is_usable_interface_mac(mac))
            .map(format_mac_address)
    }

    #[cfg(target_os = "linux")]
    {
        let _ = local_ip;
        discover_linux_interface_mac(&iface_name)
            .filter(|&mac| is_usable_interface_mac(mac))
            .map(format_mac_address)
    }

    #[cfg(target_os = "windows")]
    {
        let _ = iface_name;
        discover_windows_interface_mac(local_ip)
            .filter(|&mac| is_usable_interface_mac(mac))
            .map(format_mac_address)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (iface_name, local_ip);
        None
    }
}

#[cfg(target_os = "macos")]
fn discover_macos_interface_mac(target_iface: &str) -> Option<[u8; 6]> {
    const AF_LINK: u8 = 18;

    #[repr(C)]
    struct IfAddrs {
        ifa_next: *mut IfAddrs,
        ifa_name: *const std::ffi::c_char,
        ifa_flags: u32,
        ifa_addr: *const SockAddrDlHeader,
        ifa_netmask: *const std::ffi::c_void,
        ifa_dstaddr: *const std::ffi::c_void,
        ifa_data: *const std::ffi::c_void,
    }

    #[repr(C)]
    struct SockAddrDlHeader {
        sdl_len: u8,
        sdl_family: u8,
        sdl_index: u16,
        sdl_type: u8,
        sdl_nlen: u8,
        sdl_alen: u8,
        sdl_slen: u8,
    }

    unsafe extern "C" {
        fn getifaddrs(ifap: *mut *mut IfAddrs) -> i32;
        fn freeifaddrs(ifa: *mut IfAddrs);
    }

    let mut head: *mut IfAddrs = std::ptr::null_mut();
    if unsafe { getifaddrs(&mut head) } != 0 || head.is_null() {
        return None;
    }

    let mut found = None;
    let mut cursor = head;
    while !cursor.is_null() {
        let entry = unsafe { &*cursor };
        if !entry.ifa_name.is_null() && !entry.ifa_addr.is_null() {
            let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) }.to_string_lossy();
            let dl = unsafe { &*entry.ifa_addr };
            if name == target_iface && dl.sdl_family == AF_LINK && dl.sdl_alen == 6 {
                let offset = 8usize + usize::from(dl.sdl_nlen);
                if usize::from(dl.sdl_len) >= offset + 6 {
                    let base = entry.ifa_addr.cast::<u8>();
                    let mut mac = [0u8; 6];
                    unsafe {
                        std::ptr::copy_nonoverlapping(base.add(offset), mac.as_mut_ptr(), 6);
                    }
                    if is_usable_interface_mac(mac) {
                        found = Some(mac);
                        break;
                    }
                }
            }
        }
        cursor = entry.ifa_next;
    }

    unsafe { freeifaddrs(head) };
    found
}

#[cfg(target_os = "linux")]
fn discover_linux_interface_mac(target_iface: &str) -> Option<[u8; 6]> {
    let sysfs_path = format!("/sys/class/net/{target_iface}/address");
    if let Ok(raw) = std::fs::read_to_string(&sysfs_path)
        && let Some(mac) = parse_mac_address(&raw)
        && is_usable_interface_mac(mac)
    {
        return Some(mac);
    }
    None
}

#[cfg(target_os = "windows")]
fn discover_windows_interface_mac(local_ip: Ipv4Addr) -> Option<[u8; 6]> {
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn SendARP(dest_ip: u32, src_ip: u32, mac_addr: *mut u8, phy_addr_len: *mut u32) -> u32;
    }
    let mut mac = [0u8; 8];
    let mut len: u32 = 6;
    let ip_net = u32::from_ne_bytes(local_ip.octets());
    let status = unsafe { SendARP(ip_net, 0, mac.as_mut_ptr(), &mut len) };
    if status == 0 && len == 6 {
        let out = [mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]];
        if is_usable_interface_mac(out) {
            return Some(out);
        }
    }
    None
}

/// Collects lightweight live `DeviceMetrics` without spawning subprocesses.
pub fn collect_device_metrics(
    viewer_count: u32,
    service_mode: Option<&str>,
    encoder: Option<&str>,
) -> DeviceMetrics {
    DeviceMetrics {
        cpu_percent: None,
        memory_mb: current_process_memory_mb(),
        encoder: encoder
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| default_encoder_label().map(ToOwned::to_owned)),
        viewer_count,
        service_mode: service_mode
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        uptime_secs: Some(process_uptime_secs()),
    }
}

fn default_encoder_label() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("VideoToolbox")
    } else if cfg!(target_os = "windows") {
        Some("Hardware GPU")
    } else if cfg!(target_os = "linux") {
        Some("Linux Video")
    } else {
        None
    }
}

/// Reads current process resident memory in MiB using OS-native APIs (no subprocesses).
pub fn current_process_memory_mb() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        const MACH_TASK_BASIC_INFO: u32 = 20;

        #[repr(C)]
        struct MachTaskBasicInfo {
            virtual_size: u64,
            resident_size: u64,
            resident_size_max: u64,
            user_time: [i32; 2],
            system_time: [i32; 2],
            policy: i32,
            suspend_count: i32,
        }

        unsafe extern "C" {
            static mach_task_self_: u32;
            fn task_info(
                target_task: u32,
                flavor: u32,
                task_info_out: *mut MachTaskBasicInfo,
                task_info_out_cnt: *mut u32,
            ) -> i32;
        }

        let mut info = MachTaskBasicInfo {
            virtual_size: 0,
            resident_size: 0,
            resident_size_max: 0,
            user_time: [0, 0],
            system_time: [0, 0],
            policy: 0,
            suspend_count: 0,
        };
        let mut count =
            (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<u32>()) as u32;
        let kr = unsafe { task_info(mach_task_self_, MACH_TASK_BASIC_INFO, &mut info, &mut count) };
        if kr == 0 && info.resident_size > 0 {
            return Some((info.resident_size / (1024 * 1024)).max(1));
        }
        None
    }

    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/self/statm").ok()?;
        let resident_pages: u64 = raw.split_whitespace().nth(1)?.parse().ok()?;
        let bytes = resident_pages.saturating_mul(4096);
        Some((bytes / (1024 * 1024)).max(1))
    }

    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut std::ffi::c_void,
                counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }

        let mut counters: ProcessMemoryCounters = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok != 0 && counters.working_set_size > 0 {
            return Some(((counters.working_set_size as u64) / (1024 * 1024)).max(1));
        }
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

pub fn env_account_server() -> Option<String> {
    std::env::var(ACCOUNT_SERVER_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub fn resolve_server_url(
    cli_override: Option<&str>,
    env_override: Option<&str>,
    stored: &str,
) -> String {
    for candidate in [cli_override, env_override, Some(stored)] {
        if let Some(value) = candidate.map(str::trim).filter(|value| !value.is_empty()) {
            return value.trim_end_matches('/').to_owned();
        }
    }
    DEFAULT_SERVER_URL.to_owned()
}

pub fn host_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Desktop"
    }
}

pub fn best_local_ipv4() -> Option<Ipv4Addr> {
    best_local_ipv4_interface().map(|(_, ip)| ip)
}

pub fn resolve_heartbeat_address(sharing_addr: Option<SocketAddrV4>) -> Option<String> {
    match sharing_addr {
        Some(addr) if addr.ip().is_unspecified() => {
            let ip = best_local_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
            Some(SocketAddrV4::new(ip, addr.port()).to_string())
        }
        Some(addr) => Some(addr.to_string()),
        None => best_local_ipv4().map(|ip| ip.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Cursor,
        net::{Ipv4Addr, SocketAddrV4},
        time::Duration,
    };

    use remoters_core::account::DeviceRecord;

    use super::{
        HeartbeatGuardState, LocalSharingSnapshot, WS_OPCODE_BINARY, WS_OPCODE_CONTINUATION,
        WS_OPCODE_PING, WS_OPCODE_TEXT, WsClientReader, WsFrameMessage, build_wol_magic_packet,
        collect_device_metrics, compute_ws_accept, current_process_memory_mb, encode_ws_frame,
        format_mac_address, is_usable_interface_mac, parse_mac_address, reconnect_backoff_delay,
        resolve_heartbeat_address, resolve_server_url, sha1_digest, validate_ws_handshake_response,
    };

    #[test]
    fn resolve_server_url_prefers_cli_then_env_then_stored_then_default() {
        assert_eq!(
            resolve_server_url(
                Some(" http://10.0.0.5:8787/ "),
                Some("http://env:8787"),
                "http://stored:8787"
            ),
            "http://10.0.0.5:8787"
        );
        assert_eq!(
            resolve_server_url(None, Some("http://env:8787/"), "http://stored:8787"),
            "http://env:8787"
        );
        assert_eq!(
            resolve_server_url(None, None, "http://stored:8787/"),
            "http://stored:8787"
        );
        assert_eq!(
            resolve_server_url(Some("  "), None, ""),
            "http://127.0.0.1:8787"
        );
    }

    #[test]
    fn resolve_heartbeat_address_preserves_explicit_socket_addr() {
        let addr = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 42), 47821);
        assert_eq!(
            resolve_heartbeat_address(Some(addr)),
            Some("192.168.1.42:47821".to_owned())
        );
    }

    #[test]
    fn resolve_heartbeat_address_replaces_unspecified_ip() {
        let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 47821);
        let resolved = resolve_heartbeat_address(Some(addr)).expect("resolved address");
        assert!(resolved.ends_with(":47821"));
        assert!(!resolved.starts_with("0.0.0.0:"));
    }

    #[test]
    fn sharing_snapshot_builds_heartbeat_cleanly() {
        let idle = LocalSharingSnapshot::default().to_heartbeat("dev-1");
        assert_eq!(idle.device_id, "dev-1");
        assert!(!idle.sharing);
        assert!(!idle.view_only);
        assert_eq!(idle.pairing_code, None);
        assert!(idle.display_label.is_empty());
        assert!(idle.metrics.is_some());

        let sharing_snap = LocalSharingSnapshot {
            sharing: true,
            bind_address: Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 8), 47821)),
            pairing_code: Some("ABCD-1234".to_owned()),
            view_only: true,
            display_label: "Virtual display · Match viewer".to_owned(),
            suppress_heartbeat: false,
            privacy_screen: true,
            viewer_count: 2,
            service_mode: Some("service".to_owned()),
            encoder: Some("VideoToolbox".to_owned()),
            iroh_endpoint_id: Some("endpoint-test-1".to_owned()),
            iroh_relay_url: Some("https://relay.example.com".to_owned()),
            iroh_direct_addrs: vec!["192.0.2.10:47821".to_owned()],
        };
        let sharing = sharing_snap.to_heartbeat("dev-1");
        assert!(sharing.sharing);
        assert!(sharing.view_only);
        assert_eq!(sharing.host_address.as_deref(), Some("10.0.0.8:47821"));
        assert_eq!(sharing.pairing_code.as_deref(), Some("ABCD-1234"));
        assert_eq!(sharing.display_label, "Virtual display · Match viewer");
        assert_eq!(sharing.iroh_endpoint_id.as_deref(), Some("endpoint-test-1"));
        assert_eq!(
            sharing.iroh_relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert_eq!(
            sharing.iroh_direct_addrs.as_deref(),
            Some(&["192.0.2.10:47821".to_owned()][..])
        );
        let metrics = sharing.metrics.expect("metrics present");
        assert_eq!(metrics.viewer_count, 2);
        assert_eq!(metrics.service_mode.as_deref(), Some("service"));
        assert_eq!(metrics.encoder.as_deref(), Some("VideoToolbox"));

        let ctrl_snap = sharing_snap.to_control_snapshot("dev-1");
        assert_eq!(
            ctrl_snap.iroh_endpoint_id.as_deref(),
            Some("endpoint-test-1")
        );
        assert_eq!(
            ctrl_snap.iroh_relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert_eq!(ctrl_snap.iroh_direct_addrs, vec!["192.0.2.10:47821"]);
    }

    #[test]
    fn iroh_host_config_from_relay_info_selects_custom_or_n0_defaults() {
        use remoters_core::account::RelayInfoResponse;

        let disabled = RelayInfoResponse {
            enabled: false,
            mode: "disabled".to_owned(),
            relay_addr: None,
            iroh_relay_url: Some("https://relay.example.com".to_owned()),
        };
        assert!(super::iroh_host_config_from_relay_info(&disabled).is_none());

        let custom = RelayInfoResponse {
            enabled: true,
            mode: "iroh".to_owned(),
            relay_addr: None,
            iroh_relay_url: Some("  https://relay.example.com  ".to_owned()),
        };
        let cfg = super::iroh_host_config_from_relay_info(&custom).expect("custom config");
        assert_eq!(cfg.relay_url.as_deref(), Some("https://relay.example.com"));
        assert!(!cfg.use_n0_defaults);

        let n0_default = RelayInfoResponse {
            enabled: true,
            mode: "iroh".to_owned(),
            relay_addr: None,
            iroh_relay_url: Some("   ".to_owned()),
        };
        let cfg = super::iroh_host_config_from_relay_info(&n0_default).expect("default config");
        assert!(cfg.relay_url.is_none());
        assert!(cfg.use_n0_defaults);
    }

    #[test]
    fn heartbeat_guard_suppresses_idle_heartbeat_when_background_service_shares() {
        let mut guard = HeartbeatGuardState::default();
        let suppressed = LocalSharingSnapshot {
            suppress_heartbeat: true,
            ..Default::default()
        };
        assert!(!guard.should_send_heartbeat(&suppressed));

        let idle = LocalSharingSnapshot::default();
        assert!(guard.should_send_heartbeat(&idle));

        let external_record = DeviceRecord {
            device_id: "dev-1".to_owned(),
            name: "host".to_owned(),
            platform: "macOS".to_owned(),
            host_address: Some("100.64.0.11:47821".to_owned()),
            pairing_code: Some("CODE".to_owned()),
            sharing: true,
            view_only: false,
            display_label: "Virtual".to_owned(),
            last_seen_unix_ms: 1,
            online: true,
            ..Default::default()
        };
        guard.observe_devices("dev-1", std::slice::from_ref(&external_record), false);
        assert!(!guard.should_send_heartbeat(&idle));

        let stopped_external = DeviceRecord {
            sharing: false,
            ..external_record
        };
        guard.observe_devices("dev-1", &[stopped_external], false);
        assert!(guard.should_send_heartbeat(&idle));
    }

    #[test]
    fn heartbeat_guard_sends_stop_transition_unless_suppressed_for_handover() {
        let mut guard = HeartbeatGuardState::default();
        let active = LocalSharingSnapshot {
            sharing: true,
            bind_address: Some(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 8), 47821)),
            pairing_code: Some("CODE".to_owned()),
            view_only: false,
            display_label: "Main".to_owned(),
            suppress_heartbeat: false,
            ..Default::default()
        };
        assert!(guard.should_send_heartbeat(&active));

        let normal_stop = LocalSharingSnapshot::default();
        assert!(guard.should_send_heartbeat(&normal_stop));
        assert!(guard.should_send_heartbeat(&normal_stop));

        assert!(guard.should_send_heartbeat(&active));
        let handover_stop = LocalSharingSnapshot {
            suppress_heartbeat: true,
            ..Default::default()
        };
        assert!(!guard.should_send_heartbeat(&handover_stop));
        assert!(!guard.should_send_heartbeat(&handover_stop));
    }

    #[test]
    fn sha1_and_rfc6455_websocket_accept_match_standard_vectors() {
        assert_eq!(
            sha1_digest(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ]
        );
        // RFC 6455 section 1.3 example key/accept vector.
        let accept = compute_ws_accept("dGhlIHNhbXBsZSBub25jZQ==");
        assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");

        let valid_resp = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
        assert!(validate_ws_handshake_response(valid_resp, &accept).is_ok());

        let wrong_accept = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: wrong==";
        assert!(validate_ws_handshake_response(wrong_accept, &accept).is_err());

        let rejected = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0";
        assert!(validate_ws_handshake_response(rejected, &accept).is_err());
    }

    #[test]
    fn ws_reconnect_backoff_is_exponential_and_capped() {
        assert_eq!(reconnect_backoff_delay(0), Duration::from_secs(1));
        assert_eq!(reconnect_backoff_delay(1), Duration::from_secs(2));
        assert_eq!(reconnect_backoff_delay(2), Duration::from_secs(4));
        assert_eq!(reconnect_backoff_delay(3), Duration::from_secs(8));
        assert_eq!(reconnect_backoff_delay(4), Duration::from_secs(16));
        assert_eq!(reconnect_backoff_delay(5), Duration::from_secs(30));
        assert_eq!(reconnect_backoff_delay(50), Duration::from_secs(30));
    }

    #[test]
    fn ws_framing_roundtrips_masked_unmasked_extended_and_fragmented_frames() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut wire = Vec::new();
            wire.extend_from_slice(&encode_ws_frame(
                WS_OPCODE_TEXT,
                b"hello control tower",
                Some([0x12, 0x34, 0x56, 0x78]),
            ));
            let medium_payload = vec![0xAB; 300];
            wire.extend_from_slice(&encode_ws_frame(WS_OPCODE_BINARY, &medium_payload, None));
            // Fragmented text frame with an interleaved ping control frame.
            wire.extend_from_slice(&[WS_OPCODE_TEXT, 5]);
            wire.extend_from_slice(b"hello");
            wire.extend_from_slice(&encode_ws_frame(WS_OPCODE_PING, b"p", None));
            wire.extend_from_slice(&[0x80 | WS_OPCODE_CONTINUATION, 6]);
            wire.extend_from_slice(b" world");

            let mut reader = WsClientReader::new(Cursor::new(wire));
            assert_eq!(
                reader.read_message().await.unwrap(),
                Some(WsFrameMessage::Text("hello control tower".to_owned()))
            );
            assert_eq!(
                reader.read_message().await.unwrap(),
                Some(WsFrameMessage::Binary(medium_payload))
            );
            assert_eq!(
                reader.read_message().await.unwrap(),
                Some(WsFrameMessage::Ping(b"p".to_vec()))
            );
            assert_eq!(
                reader.read_message().await.unwrap(),
                Some(WsFrameMessage::Text("hello world".to_owned()))
            );
            assert_eq!(reader.read_message().await.unwrap(), None);
        });
    }

    #[test]
    fn wol_magic_packet_has_6_ff_bytes_and_16_mac_repetitions() {
        let mac = parse_mac_address("aa:bb:cc:dd:ee:ff").expect("valid mac");
        assert_eq!(mac, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(format_mac_address(mac), "AA:BB:CC:DD:EE:FF");

        let packet = build_wol_magic_packet(mac);
        assert_eq!(packet.len(), 102);
        assert_eq!(&packet[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&packet[6 + i * 6..6 + (i + 1) * 6], &mac);
        }
    }

    #[test]
    fn mac_parsing_handles_formats_and_filters_invalid_values() {
        assert_eq!(
            parse_mac_address("00-11-22-33-44-55"),
            Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55])
        );
        assert_eq!(
            parse_mac_address("001122334455"),
            Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55])
        );
        assert_eq!(parse_mac_address("00:11:22:33:44"), None);
        assert_eq!(parse_mac_address("GG:11:22:33:44:55"), None);
        assert_eq!(parse_mac_address(""), None);

        assert!(!is_usable_interface_mac([0, 0, 0, 0, 0, 0]));
        assert!(!is_usable_interface_mac([0xFF; 6]));
        assert!(!is_usable_interface_mac([
            0x01, 0x00, 0x5E, 0x00, 0x00, 0x01
        ]));
        assert!(is_usable_interface_mac([
            0x02, 0x11, 0x22, 0x33, 0x44, 0x55
        ]));
    }

    #[test]
    fn telemetry_collection_populates_live_memory_and_uptime() {
        let metrics = collect_device_metrics(3, Some("headless"), Some("VideoToolbox"));
        assert_eq!(metrics.viewer_count, 3);
        assert_eq!(metrics.service_mode.as_deref(), Some("headless"));
        assert_eq!(metrics.encoder.as_deref(), Some("VideoToolbox"));
        assert!(metrics.uptime_secs.is_some());
        assert!(current_process_memory_mb().is_some_and(|mb| mb >= 1));
    }

    #[test]
    fn host_control_ws_client_completes_handshake_executes_command_and_stops_cleanly() {
        use std::sync::Arc;

        use remoters_core::account::{
            HostControlSnapshot, HostToServerEvent, ServerControlEnvelope, ServerToHostCommand,
        };
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
            sync::{Notify, watch},
        };

        use super::{
            ControlCredentials, HostCommandOutcome, HostControlHandler, WS_OPCODE_PONG,
            run_host_control_ws_loop,
        };

        struct DummyHandler;
        impl HostControlHandler for DummyHandler {
            fn current_snapshot(&self, device_id: &str) -> HostControlSnapshot {
                HostControlSnapshot {
                    device_id: device_id.to_owned(),
                    sharing: true,
                    view_only: false,
                    privacy_screen: false,
                    host_address: Some("10.0.0.10:47821".to_owned()),
                    pairing_code: Some("MASKED".to_owned()),
                    display_label: "Main".to_owned(),
                    active_viewers: 1,
                    metrics: None,
                    iroh_endpoint_id: None,
                    iroh_relay_url: None,
                    iroh_direct_addrs: Vec::new(),
                }
            }

            fn execute_command(
                &self,
                device_id: &str,
                _request_id: &str,
                command: ServerToHostCommand,
            ) -> HostCommandOutcome {
                match command {
                    ServerToHostCommand::GetSnapshot => HostCommandOutcome::CommandResult {
                        ok: true,
                        message: Some("ok".to_owned()),
                        snapshot: Some(self.current_snapshot(device_id)),
                    },
                    _ => HostCommandOutcome::CommandResult {
                        ok: false,
                        message: Some("unsupported".to_owned()),
                        snapshot: None,
                    },
                }
            }
        }

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let (_creds_tx, creds_rx) = watch::channel(Some(ControlCredentials {
                server_url: format!("http://{addr}"),
                token: "test-token".to_owned(),
                device_id: "dev-ws-1".to_owned(),
            }));
            let (stop_tx, stop_rx) = watch::channel(false);
            let snapshot_notify = Arc::new(Notify::new());
            let client_task = tokio::spawn(run_host_control_ws_loop(
                creds_rx,
                snapshot_notify,
                Arc::new(DummyHandler),
                stop_rx,
            ));

            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 512];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                req_buf.extend_from_slice(&tmp[..n]);
                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let req_text = String::from_utf8_lossy(&req_buf);
            assert!(req_text.contains("GET /api/v1/host/control/ws?device_id=dev-ws-1 HTTP/1.1"));
            assert!(req_text.contains("Authorization: Bearer test-token"));
            let ws_key = req_text
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_owned())
                })
                .expect("Sec-WebSocket-Key header");
            let accept = compute_ws_accept(&ws_key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();

            let (read_half, mut write_half) = tokio::io::split(sock);
            let mut server_reader = WsClientReader::new(read_half);

            // 1. Expect Hello frame with snapshot.
            let hello_msg = server_reader.read_message().await.unwrap().unwrap();
            let WsFrameMessage::Text(hello_json) = hello_msg else {
                panic!("expected text Hello frame");
            };
            let hello_event: HostToServerEvent = serde_json::from_str(&hello_json).unwrap();
            assert!(matches!(
                hello_event,
                HostToServerEvent::Hello { ref device_id, snapshot: Some(_) } if device_id == "dev-ws-1"
            ));

            // 2. Send Ping, expect Pong.
            write_half
                .write_all(&encode_ws_frame(WS_OPCODE_PING, b"ping1", None))
                .await
                .unwrap();
            let pong = server_reader.read_message().await.unwrap().unwrap();
            assert_eq!(pong, WsFrameMessage::Pong(b"ping1".to_vec()));
            let _ = WS_OPCODE_PONG;

            // 3. Send ServerControlEnvelope(GetSnapshot), expect CommandResult.
            let env = ServerControlEnvelope {
                request_id: "req-42".to_owned(),
                command: ServerToHostCommand::GetSnapshot,
            };
            let env_json = serde_json::to_string(&env).unwrap();
            write_half
                .write_all(&encode_ws_frame(WS_OPCODE_TEXT, env_json.as_bytes(), None))
                .await
                .unwrap();

            let reply_msg = server_reader.read_message().await.unwrap().unwrap();
            let WsFrameMessage::Text(reply_json) = reply_msg else {
                panic!("expected text CommandResult frame");
            };
            let reply_event: HostToServerEvent = serde_json::from_str(&reply_json).unwrap();
            assert!(matches!(
                reply_event,
                HostToServerEvent::CommandResult {
                    ref request_id,
                    ok: true,
                    snapshot: Some(ref snap),
                    ..
                } if request_id == "req-42" && snap.sharing
            ));

            // 4. Clean shutdown with zero hang.
            let _ = stop_tx.send(true);
            tokio::time::timeout(Duration::from_secs(2), client_task)
                .await
                .expect("ws client task stopped promptly")
                .unwrap();
        });
    }
}
