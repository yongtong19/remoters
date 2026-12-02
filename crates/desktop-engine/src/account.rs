use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, anyhow, bail};
use remoters_core::{
    account::{
        ACCESS_ROLE_SHARED, AccountClient, AccountError, AccountStorage, AccountUser,
        DEFAULT_SERVER_URL, DeviceHeartbeat, DeviceRecord, LoginRequest, PERM_CONTROL,
        PERM_VIEW_ONLY, RegisterRequest, RelayInfoResponse, ServerToHostCommand, TotpSetupResponse,
        WolRequest,
    },
    network::discovery::local_hostname,
};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use crate::{
    events::{EngineEventKind, EventBus},
    host::HostController,
    host_service::{
        SERVICE_ACCOUNT_SYNC_COOLDOWN, account_sync_fingerprint, service_needs_account_sync,
    },
};

#[derive(Clone, Debug, Serialize)]
pub struct DeviceRecordDto {
    #[serde(flatten)]
    pub record: DeviceRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_permission: Option<String>,
    pub relay_available: bool,
}

impl DeviceRecordDto {
    pub fn from_record(record: DeviceRecord, relay_enabled: bool) -> Self {
        let shared_permission = if record.access_role == ACCESS_ROLE_SHARED {
            Some(
                if record.view_only {
                    PERM_VIEW_ONLY
                } else {
                    PERM_CONTROL
                }
                .to_owned(),
            )
        } else {
            None
        };
        let has_iroh = record
            .iroh_endpoint_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty());
        let relay_available = has_iroh || (relay_enabled && record.control_connected);
        Self {
            record,
            shared_permission,
            relay_available,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AccountStateDto {
    pub signed_in: bool,
    pub server_url: String,
    pub local_device_id: String,
    pub user: Option<AccountUser>,
    pub devices: Vec<DeviceRecordDto>,
    pub relay_enabled: bool,
    pub relay_info: RelayInfoResponse,
}

#[derive(Debug, Default, Deserialize)]
struct StartSharePayload {
    #[serde(default)]
    view_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct SetPrivacyPayload {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct SetControlModePayload {
    view_only: bool,
}

#[derive(Debug, Default, Deserialize)]
struct DisconnectPeerPayload {
    #[serde(default)]
    peer_id: Option<String>,
}

pub fn parse_device_command(
    command_type: &str,
    payload_json: Option<&str>,
) -> Result<ServerToHostCommand> {
    let trimmed = payload_json.map(str::trim).filter(|s| !s.is_empty());
    match command_type.trim() {
        "start_share" => {
            let p = match trimmed {
                Some(raw) => serde_json::from_str::<StartSharePayload>(raw)
                    .context("Invalid start_share payload JSON.")?,
                None => StartSharePayload::default(),
            };
            Ok(ServerToHostCommand::StartShare {
                view_only: p.view_only,
            })
        }
        "stop_share" => Ok(ServerToHostCommand::StopShare),
        "rotate_code" | "rotate_pairing_code" => Ok(ServerToHostCommand::RotatePairingCode),
        "set_privacy_screen" => {
            let raw =
                trimmed.ok_or_else(|| anyhow!("Missing payload JSON for set_privacy_screen."))?;
            let p: SetPrivacyPayload =
                serde_json::from_str(raw).context("Invalid set_privacy_screen payload JSON.")?;
            Ok(ServerToHostCommand::SetPrivacyScreen { enabled: p.enabled })
        }
        "set_control_mode" => {
            let raw =
                trimmed.ok_or_else(|| anyhow!("Missing payload JSON for set_control_mode."))?;
            let p: SetControlModePayload =
                serde_json::from_str(raw).context("Invalid set_control_mode payload JSON.")?;
            Ok(ServerToHostCommand::SetControlMode {
                view_only: p.view_only,
            })
        }
        "disconnect_peer" => {
            let p = match trimmed {
                Some(raw) => serde_json::from_str::<DisconnectPeerPayload>(raw)
                    .context("Invalid disconnect_peer payload JSON.")?,
                None => DisconnectPeerPayload::default(),
            };
            Ok(ServerToHostCommand::DisconnectPeer { peer_id: p.peer_id })
        }
        other => bail!("Unsupported device command: {other}"),
    }
}

struct AccountInner {
    storage_path: PathBuf,
    storage: AccountStorage,
    devices: Vec<DeviceRecord>,
    relay_info: RelayInfoResponse,
    last_service_sync: Option<(String, Instant)>,
}

fn mark_service_sync_attempt(inner: &mut AccountInner) -> AccountStorage {
    let fp = account_sync_fingerprint(&inner.storage);
    inner.last_service_sync = Some((fp, Instant::now()));
    inner.storage.clone()
}

pub struct AccountService {
    inner: Arc<Mutex<AccountInner>>,
    events: Arc<EventBus>,
    host: Arc<HostController>,
    runtime: Handle,
    next_req_id: AtomicU64,
}

impl AccountService {
    pub fn new(
        config_dir: PathBuf,
        server_override: Option<String>,
        events: Arc<EventBus>,
        host: Arc<HostController>,
        runtime: Handle,
    ) -> Self {
        let storage_path = config_dir.join("account.json");
        let mut storage =
            AccountStorage::load_from(&storage_path).unwrap_or_else(|_| AccountStorage {
                server_url: DEFAULT_SERVER_URL.to_owned(),
                device_id: AccountStorage::generate_device_id()
                    .unwrap_or_else(|_| format!("desktop-{}", std::process::id())),
                session: None,
            });
        if let Some(url) = server_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            storage.server_url = url.to_owned();
        }
        let inner = Arc::new(Mutex::new(AccountInner {
            storage_path,
            storage,
            devices: Vec::new(),
            relay_info: RelayInfoResponse::default(),
            last_service_sync: None,
        }));
        let sync_inner = Arc::clone(&inner);
        host.set_account_sync_provider(Arc::new(move |snapshot| {
            let mut guard = sync_inner.lock().unwrap_or_else(|p| p.into_inner());
            if !service_needs_account_sync(snapshot, &guard.storage) {
                return None;
            }
            let fp = account_sync_fingerprint(&guard.storage);
            if let Some((prev_fp, prev_at)) = guard.last_service_sync.as_ref()
                && prev_fp == &fp
                && prev_at.elapsed() < SERVICE_ACCOUNT_SYNC_COOLDOWN
            {
                return None;
            }
            guard.last_service_sync = Some((fp, Instant::now()));
            Some(guard.storage.clone())
        }));
        Self {
            inner,
            events,
            host,
            runtime,
            next_req_id: AtomicU64::new(1),
        }
    }

    pub fn state_dto(&self) -> AccountStateDto {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let relay_enabled = guard.relay_info.enabled;
        let devices = guard
            .devices
            .iter()
            .cloned()
            .map(|r| DeviceRecordDto::from_record(r, relay_enabled))
            .collect();
        AccountStateDto {
            signed_in: guard.storage.session.is_some(),
            server_url: guard.storage.server_url.clone(),
            local_device_id: guard.storage.device_id.clone(),
            user: guard.storage.session.as_ref().map(|s| s.user.clone()),
            devices,
            relay_enabled,
            relay_info: guard.relay_info.clone(),
        }
    }

    pub fn sign_in(
        &self,
        server_url: String,
        username: String,
        password: String,
        totp_code: Option<String>,
    ) -> Result<()> {
        if server_url.trim().is_empty() || username.trim().is_empty() || password.is_empty() {
            bail!("Server URL, username, and password are required.");
        }
        let inner = Arc::clone(&self.inner);
        let events = Arc::clone(&self.events);
        let host = Arc::clone(&self.host);
        self.runtime.spawn(async move {
            events.emit_json(
                EngineEventKind::AccountAuthBusy,
                0,
                &serde_json::json!({ "busy": true }),
            );
            let client = match AccountClient::new(&server_url) {
                Ok(c) => c,
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::AccountAuthError,
                        0,
                        &serde_json::json!({ "error": err.to_string() }),
                    );
                    events.emit_json(
                        EngineEventKind::AccountAuthBusy,
                        0,
                        &serde_json::json!({ "busy": false }),
                    );
                    return;
                }
            };
            let req = LoginRequest {
                username,
                password,
                totp_code: totp_code.filter(|c| !c.trim().is_empty()),
                device_label: Some(local_hostname()),
            };
            match client.login_with_options(&req).await {
                Ok(session) => {
                    let user = session.user.clone();
                    let synced_storage = {
                        let mut guard = inner.lock().unwrap_or_else(|p| p.into_inner());
                        guard.storage.server_url = server_url.clone();
                        guard.storage.session = Some(session);
                        let _ = guard.storage.save_to(&guard.storage_path);
                        mark_service_sync_attempt(&mut guard)
                    };
                    host.sync_account_to_service(synced_storage);
                    events.emit_json(
                        EngineEventKind::AccountSignedIn,
                        0,
                        &serde_json::json!({
                            "server_url": server_url,
                            "user": user,
                        }),
                    );
                }
                Err(err) => {
                    if err
                        .downcast_ref::<AccountError>()
                        .is_some_and(AccountError::is_totp_required)
                    {
                        events.emit_json(
                            EngineEventKind::AccountTotpRequired,
                            0,
                            &serde_json::json!({ "message": err.to_string() }),
                        );
                    } else {
                        events.emit_json(
                            EngineEventKind::AccountAuthError,
                            0,
                            &serde_json::json!({ "error": err.to_string() }),
                        );
                    }
                }
            }
            events.emit_json(
                EngineEventKind::AccountAuthBusy,
                0,
                &serde_json::json!({ "busy": false }),
            );
        });
        Ok(())
    }

    pub fn register(
        &self,
        server_url: String,
        username: String,
        password: String,
        display_name: Option<String>,
        invite_code: Option<String>,
    ) -> Result<()> {
        if server_url.trim().is_empty() || username.trim().is_empty() || password.is_empty() {
            bail!("Server URL, username, and password are required.");
        }
        let inner = Arc::clone(&self.inner);
        let events = Arc::clone(&self.events);
        let host = Arc::clone(&self.host);
        self.runtime.spawn(async move {
            events.emit_json(
                EngineEventKind::AccountAuthBusy,
                0,
                &serde_json::json!({ "busy": true }),
            );
            let client = match AccountClient::new(&server_url) {
                Ok(c) => c,
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::AccountAuthError,
                        0,
                        &serde_json::json!({ "error": err.to_string() }),
                    );
                    events.emit_json(
                        EngineEventKind::AccountAuthBusy,
                        0,
                        &serde_json::json!({ "busy": false }),
                    );
                    return;
                }
            };
            let req = RegisterRequest {
                username,
                password,
                display_name: display_name.filter(|s| !s.trim().is_empty()),
                invite_code: invite_code.filter(|s| !s.trim().is_empty()),
                device_label: Some(local_hostname()),
            };
            match client.register_with_options(&req).await {
                Ok(session) => {
                    let user = session.user.clone();
                    let synced_storage = {
                        let mut guard = inner.lock().unwrap_or_else(|p| p.into_inner());
                        guard.storage.server_url = server_url.clone();
                        guard.storage.session = Some(session);
                        let _ = guard.storage.save_to(&guard.storage_path);
                        mark_service_sync_attempt(&mut guard)
                    };
                    host.sync_account_to_service(synced_storage);
                    events.emit_json(
                        EngineEventKind::AccountSignedIn,
                        0,
                        &serde_json::json!({
                            "server_url": server_url,
                            "user": user,
                        }),
                    );
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::AccountAuthError,
                        0,
                        &serde_json::json!({ "error": err.to_string() }),
                    );
                }
            }
            events.emit_json(
                EngineEventKind::AccountAuthBusy,
                0,
                &serde_json::json!({ "busy": false }),
            );
        });
        Ok(())
    }

    pub fn sign_out(&self) {
        let (creds, synced_storage) = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let prev = guard
                .storage
                .session
                .as_ref()
                .map(|s| (guard.storage.server_url.clone(), s.token.clone()));
            guard.storage.clear_session();
            guard.devices.clear();
            let _ = guard.storage.save_to(&guard.storage_path);
            let synced_storage = mark_service_sync_attempt(&mut guard);
            (prev, synced_storage)
        };
        self.host.sync_account_to_service(synced_storage);
        let events = Arc::clone(&self.events);
        self.runtime.spawn(async move {
            if let Some((url, token)) = creds
                && let Ok(client) = AccountClient::new(&url)
            {
                let _ = client.logout(&token).await;
            }
            events.emit_json(
                EngineEventKind::AccountSignedOut,
                0,
                &serde_json::json!({ "message": serde_json::Value::Null, "is_error": false }),
            );
        });
    }

    pub fn refresh_devices(&self) -> Result<()> {
        let (url, token) = self.require_auth()?;
        let inner = Arc::clone(&self.inner);
        let events = Arc::clone(&self.events);
        self.runtime.spawn(async move {
            let Ok(client) = AccountClient::new(&url) else {
                return;
            };
            if let Ok(info) = client.relay_info().await {
                {
                    let mut guard = inner.lock().unwrap_or_else(|p| p.into_inner());
                    guard.relay_info = info.clone();
                }
                events.emit_json(EngineEventKind::AccountRelayInfoUpdated, 0, &info);
            }
            match client.list_devices(&token).await {
                Ok(devices) => {
                    let relay_enabled = {
                        let mut guard = inner.lock().unwrap_or_else(|p| p.into_inner());
                        guard.devices = devices.clone();
                        guard.relay_info.enabled
                    };
                    let dtos: Vec<DeviceRecordDto> = devices
                        .into_iter()
                        .map(|r| DeviceRecordDto::from_record(r, relay_enabled))
                        .collect();
                    events.emit_json(EngineEventKind::AccountDevicesUpdated, 0, &dtos);
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::AccountDevicesSyncFailed,
                        0,
                        &serde_json::json!({ "error": err.to_string() }),
                    );
                }
            }
        });
        Ok(())
    }

    pub fn delete_device(&self, device_id: String) -> Result<()> {
        let (url, token) = self.require_auth()?;
        let inner = Arc::clone(&self.inner);
        let events = Arc::clone(&self.events);
        self.runtime.spawn(async move {
            let Ok(client) = AccountClient::new(&url) else {
                return;
            };
            match client.delete_device(&token, &device_id).await {
                Ok(()) => {
                    {
                        let mut guard = inner.lock().unwrap_or_else(|p| p.into_inner());
                        guard.devices.retain(|d| d.device_id != device_id);
                    }
                    events.emit_json(
                        EngineEventKind::AccountDeviceRemoved,
                        0,
                        &serde_json::json!({ "device_id": device_id }),
                    );
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::AccountActionError,
                        0,
                        &serde_json::json!({ "error": err.to_string() }),
                    );
                }
            }
        });
        Ok(())
    }

    pub fn wake_device(&self, device_id: String) -> Result<u64> {
        let (url, token) = self.require_auth()?;
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let events = Arc::clone(&self.events);
        self.runtime.spawn(async move {
            let result = async {
                let client = AccountClient::new(&url)?;
                client
                    .send_wol(&token, &device_id, &WolRequest::default())
                    .await
            }
            .await;
            match result {
                Ok(resp) => {
                    events.emit_json(
                        EngineEventKind::AccountWolResult,
                        0,
                        &serde_json::json!({
                            "request_id": request_id,
                            "device_id": device_id,
                            "ok": true,
                            "sent": resp.sent,
                            "mac_address": resp.mac_address,
                            "via": resp.via,
                        }),
                    );
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::AccountWolResult,
                        0,
                        &serde_json::json!({
                            "request_id": request_id,
                            "device_id": device_id,
                            "ok": false,
                            "error": err.to_string(),
                        }),
                    );
                }
            }
        });
        Ok(request_id)
    }

    pub fn send_device_command(
        &self,
        device_id: String,
        command_type: &str,
        payload_json: Option<&str>,
    ) -> Result<u64> {
        let (url, token) = self.require_auth()?;
        let cmd = parse_device_command(command_type, payload_json)?;
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let events = Arc::clone(&self.events);
        self.runtime.spawn(async move {
            let result = async {
                let client = AccountClient::new(&url)?;
                client.send_device_command(&token, &device_id, &cmd).await
            }
            .await;
            match result {
                Ok(resp) => {
                    events.emit_json(
                        EngineEventKind::AccountDeviceCmdResult,
                        0,
                        &serde_json::json!({
                            "request_id": request_id,
                            "device_id": device_id,
                            "ok": resp.ok,
                            "message": resp.message,
                            "snapshot": resp.snapshot,
                        }),
                    );
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::AccountDeviceCmdResult,
                        0,
                        &serde_json::json!({
                            "request_id": request_id,
                            "device_id": device_id,
                            "ok": false,
                            "error": err.to_string(),
                        }),
                    );
                }
            }
        });
        Ok(request_id)
    }

    pub fn trigger_heartbeat(&self) -> Result<()> {
        let (url, token) = self.require_auth()?;
        let device_id = {
            let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.storage.device_id.clone()
        };
        let host_state = self.host.state_dto();
        let platform = host_platform().to_owned();
        let name = local_hostname();
        let peer_count = u32::try_from(host_state.peers.len()).unwrap_or(u32::MAX);
        let service_mode = host_state.managed_by_service.then_some("service");
        self.runtime.spawn(async move {
            let metrics = tokio::task::spawn_blocking(move || {
                crate::account_runtime::collect_device_metrics(peer_count, service_mode, None)
            })
            .await
            .ok();
            let parsed_addr = host_state
                .bind_addr
                .as_deref()
                .and_then(|raw| raw.parse::<std::net::SocketAddrV4>().ok());
            let host_address = crate::account_runtime::resolve_heartbeat_address(parsed_addr)
                .or(host_state.bind_addr);
            if let Ok(client) = AccountClient::new(&url) {
                let hb = DeviceHeartbeat {
                    device_id,
                    name,
                    platform,
                    host_address,
                    pairing_code: host_state.pairing_code,
                    sharing: host_state.sharing,
                    view_only: host_state.view_only,
                    display_label: host_state.display_target.unwrap_or_default(),
                    mac_address: None,
                    metrics,
                    group_name: None,
                    tags: None,
                    require_approval: None,
                    iroh_endpoint_id: None,
                    iroh_relay_url: None,
                    iroh_direct_addrs: None,
                };
                let _ = client.heartbeat(&token, &hb).await;
            }
        });
        Ok(())
    }

    pub fn totp_setup(&self) -> Result<TotpSetupResponse> {
        let (url, token) = self.require_auth()?;
        let client = AccountClient::new(&url)?;
        self.runtime.block_on(client.setup_totp(&token))
    }

    pub fn totp_enable(&self, code: &str) -> Result<()> {
        let (url, token) = self.require_auth()?;
        let client = AccountClient::new(&url)?;
        self.runtime.block_on(client.enable_totp(&token, code))?;
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = guard.storage.session.as_mut() {
            session.user.totp_enabled = true;
            let _ = guard.storage.save_to(&guard.storage_path);
        }
        Ok(())
    }

    pub fn totp_disable(&self, code: &str) -> Result<()> {
        let (url, token) = self.require_auth()?;
        let client = AccountClient::new(&url)?;
        self.runtime
            .block_on(client.disable_totp(&token, None, Some(code)))?;
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = guard.storage.session.as_mut() {
            session.user.totp_enabled = false;
            let _ = guard.storage.save_to(&guard.storage_path);
        }
        Ok(())
    }

    pub fn connection_hints_for_device(
        &self,
        device_id: &str,
    ) -> Option<(crate::viewer::RelayFallbackParams, Option<String>)> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let session = guard.storage.session.as_ref()?;
        let dev = guard.devices.iter().find(|d| d.device_id == device_id)?;
        let relay = crate::viewer::RelayFallbackParams {
            server_url: guard.storage.server_url.clone(),
            token: session.token.clone(),
            device_id: dev.device_id.clone(),
            iroh_endpoint_id: dev.iroh_endpoint_id.clone(),
            iroh_relay_url: dev.iroh_relay_url.clone(),
            iroh_direct_addrs: dev.iroh_direct_addrs.clone(),
        };
        Some((relay, dev.pairing_code.clone()))
    }

    fn require_auth(&self) -> Result<(String, String)> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(session) = guard.storage.session.as_ref() else {
            bail!("Not signed in.");
        };
        Ok((guard.storage.server_url.clone(), session.token.clone()))
    }
}

pub const fn host_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "desktop"
    }
}

#[cfg(test)]
mod tests {
    use remoters_core::account::{AccountUser, AuthSession, DeviceRecord};
    use tokio::runtime::Builder;

    use super::*;

    #[test]
    fn connection_hints_for_device_requires_auth_and_returns_relay_and_code() {
        let rt = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let events = Arc::new(EventBus::new(
            None,
            std::ptr::null_mut(),
            None,
            std::ptr::null_mut(),
        ));
        let host = Arc::new(HostController::new(
            Arc::clone(&events),
            rt.handle().clone(),
        ));
        let tmp = std::env::temp_dir().join(format!(
            "remoters-account-hints-test-{}",
            std::process::id()
        ));
        let svc = AccountService::new(
            tmp.clone(),
            Some("https://tower.example.invalid".to_owned()),
            events,
            host,
            rt.handle().clone(),
        );

        assert!(svc.connection_hints_for_device("dev-1").is_none());

        {
            let mut guard = svc.inner.lock().unwrap();
            guard.storage.session = Some(AuthSession {
                token: "tok-fixture".to_owned(),
                user: AccountUser {
                    id: "u1".to_owned(),
                    username: "alex".to_owned(),
                    display_name: Some("Alex Chen".to_owned()),
                    created_at_unix_ms: 0,
                    role: "member".to_owned(),
                    totp_enabled: false,
                },
                expires_at_unix_ms: None,
            });
            guard.devices = vec![DeviceRecord {
                device_id: "dev-1".to_owned(),
                name: "Studio Mac".to_owned(),
                platform: "macos".to_owned(),
                host_address: Some("198.51.100.14:47821".to_owned()),
                pairing_code: Some("FXTR-CODE-1234".to_owned()),
                sharing: true,
                view_only: false,
                display_label: "2560x1440".to_owned(),
                last_seen_unix_ms: 0,
                online: true,
                iroh_endpoint_id: Some("ep-fixture".to_owned()),
                iroh_relay_url: Some("https://relay.example.invalid".to_owned()),
                iroh_direct_addrs: vec!["198.51.100.14:47821".to_owned()],
                ..DeviceRecord::default()
            }];
        }

        let (relay, code) = svc
            .connection_hints_for_device("dev-1")
            .expect("hints when signed in");
        assert_eq!(relay.server_url, "https://tower.example.invalid");
        assert_eq!(relay.token, "tok-fixture");
        assert_eq!(relay.device_id, "dev-1");
        assert_eq!(relay.iroh_endpoint_id.as_deref(), Some("ep-fixture"));
        assert_eq!(
            relay.iroh_relay_url.as_deref(),
            Some("https://relay.example.invalid")
        );
        assert_eq!(relay.iroh_direct_addrs, vec!["198.51.100.14:47821"]);
        assert_eq!(code.as_deref(), Some("FXTR-CODE-1234"));

        let _ = std::fs::remove_dir_all(tmp);
    }
}
