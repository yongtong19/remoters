use std::{
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, StatusCode, Uri,
    client::conn::http1,
    header::{AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST},
};
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8787";
pub const ONLINE_WINDOW_MS: u64 = 45_000;
pub const CONFIG_DIR_ENV: &str = "REMOTERS_CONFIG_DIR";

pub const ROLE_ADMIN: &str = "admin";
pub const ROLE_MEMBER: &str = "member";
pub const ACCESS_ROLE_OWNER: &str = "owner";
pub const ACCESS_ROLE_SHARED: &str = "shared";
pub const ACCESS_ROLE_GUEST: &str = "guest";
pub const PERM_VIEW_ONLY: &str = "view_only";
pub const PERM_CONTROL: &str = "control";

/// Returns the configuration directory for Remote.rs (`$REMOTERS_CONFIG_DIR` when non-empty,
/// otherwise `<user_config_dir>/remoters`).
pub fn app_config_dir() -> Result<PathBuf> {
    if let Some(override_dir) = std::env::var_os(CONFIG_DIR_ENV) {
        let path = PathBuf::from(override_dir.to_string_y_lossy_trimmed());
        if !path.as_os_str().is_empty() {
            return Ok(path);
        }
    }
    let dir =
        dirs::config_dir().context("Could not determine the user configuration directory.")?;
    Ok(dir.join("remoters"))
}

trait OsStringTrimExt {
    fn to_string_y_lossy_trimmed(&self) -> String;
}

impl OsStringTrimExt for std::ffi::OsString {
    fn to_string_y_lossy_trimmed(&self) -> String {
        self.to_string_lossy().trim().to_owned()
    }
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const JSON_CONTENT_TYPE: &str = "application/json";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn default_member_role() -> String {
    ROLE_MEMBER.to_owned()
}

fn default_owner_access_role() -> String {
    ACCESS_ROLE_OWNER.to_owned()
}

fn default_view_only_perm() -> String {
    PERM_VIEW_ONLY.to_owned()
}

fn default_true() -> bool {
    true
}

fn default_guest_max_uses() -> u32 {
    1
}

fn default_guest_ttl_secs() -> u64 {
    3600
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Authenticated user profile returned by the account server.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AccountUser {
    pub id: String,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub created_at_unix_ms: u64,
    #[serde(default = "default_member_role")]
    pub role: String,
    #[serde(default)]
    pub totp_enabled: bool,
}

impl AccountUser {
    pub fn is_admin(&self) -> bool {
        self.role == ROLE_ADMIN
    }
}

/// Active bearer session returned by `/api/v1/auth/register` and `/api/v1/auth/login`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AuthSession {
    pub token: String,
    pub user: AccountUser,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix_ms: Option<u64>,
}

/// Lightweight telemetry reported by a host in heartbeats and control snapshots.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    #[serde(default)]
    pub viewer_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_secs: Option<u64>,
}

/// Device status heartbeat posted to `/api/v1/devices/heartbeat`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceHeartbeat {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub host_address: Option<String>,
    #[serde(default)]
    pub pairing_code: Option<String>,
    pub sharing: bool,
    pub view_only: bool,
    #[serde(default)]
    pub display_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<DeviceMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_approval: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_direct_addrs: Option<Vec<String>>,
}

/// Device record returned by `/api/v1/devices/heartbeat` and `/api/v1/devices`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub host_address: Option<String>,
    #[serde(default)]
    pub pairing_code: Option<String>,
    pub sharing: bool,
    pub view_only: bool,
    #[serde(default)]
    pub display_label: String,
    pub last_seen_unix_ms: u64,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<DeviceMetrics>,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default = "default_owner_access_role")]
    pub access_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_username: Option<String>,
    #[serde(default = "default_true")]
    pub allow_file_transfer: bool,
    #[serde(default)]
    pub control_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub iroh_direct_addrs: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_mode: Option<String>,
    #[serde(default)]
    pub relay_enabled: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub totp_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MeResponse {
    pub user: AccountUser,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceResponse {
    pub device: DeviceRecord,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevicesResponse {
    pub devices: Vec<DeviceRecord>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ApiErrorResponse {
    pub error: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub totp_required: bool,
}

// --- Auth / Security / Admin DTOs ---

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UserSessionRecord {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    pub created_at_unix_ms: u64,
    pub last_used_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionsResponse {
    pub sessions: Vec<UserSessionRecord>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TotpSetupResponse {
    pub secret: String,
    pub otpauth_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_code_data_url: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TotpCodeRequest {
    pub code: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TotpDisableRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RegistrationInviteRecord {
    pub id: String,
    pub code: String,
    pub created_by_user_id: String,
    pub max_uses: u32,
    pub uses_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_unix_ms: Option<u64>,
    pub created_at_unix_ms: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreateRegistrationInviteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RegistrationInviteResponse {
    pub invite: RegistrationInviteRecord,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RegistrationInvitesResponse {
    pub invites: Vec<RegistrationInviteRecord>,
}

// --- Devices / Shares / Guest Invites / Audit DTOs ---

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct UpdateDeviceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_approval: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceShareRecord {
    pub device_id: String,
    pub owner_user_id: String,
    pub grantee_user_id: String,
    pub grantee_username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grantee_display_name: Option<String>,
    pub permission: String,
    pub allow_file_transfer: bool,
    pub require_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix_ms: Option<u64>,
    pub created_at_unix_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreateDeviceShareRequest {
    pub username: String,
    #[serde(default = "default_view_only_perm")]
    pub permission: String,
    #[serde(default)]
    pub allow_file_transfer: bool,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceShareResponse {
    pub share: DeviceShareRecord,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceSharesResponse {
    pub shares: Vec<DeviceShareRecord>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestInviteRecord {
    pub id: String,
    pub code: String,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub permission: String,
    pub max_uses: u32,
    pub uses_count: u32,
    pub expires_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_unix_ms: Option<u64>,
    pub created_at_unix_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CreateGuestInviteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default = "default_view_only_perm")]
    pub permission: String,
    #[serde(default = "default_guest_max_uses")]
    pub max_uses: u32,
    #[serde(default = "default_guest_ttl_secs")]
    pub expires_in_secs: u64,
}

impl Default for CreateGuestInviteRequest {
    fn default() -> Self {
        Self {
            label: None,
            permission: default_view_only_perm(),
            max_uses: default_guest_max_uses(),
            expires_in_secs: default_guest_ttl_secs(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestInviteResponse {
    pub invite: GuestInviteRecord,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestInvitesResponse {
    pub invites: Vec<GuestInviteRecord>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestInvitePublicInfo {
    pub code: String,
    pub device_name: String,
    pub platform: String,
    pub online: bool,
    pub sharing: bool,
    pub permission: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub require_approval: bool,
    pub expires_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses_remaining: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GuestRedeemResponse {
    pub guest_token: String,
    pub device_id: String,
    pub device_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<String>,
    pub permission: String,
    pub view_only: bool,
    pub require_approval: bool,
    pub expires_at_unix_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AuditLogRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    pub created_at_unix_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecordAuditEventRequest {
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AuditLogsResponse {
    pub logs: Vec<AuditLogRecord>,
}

// --- Track A: Host Control Channel, Remote Commands, WOL, Approval DTOs ---

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostControlSnapshot {
    pub device_id: String,
    pub sharing: bool,
    pub view_only: bool,
    #[serde(default)]
    pub privacy_screen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<String>,
    #[serde(default)]
    pub display_label: String,
    #[serde(default)]
    pub active_viewers: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<DeviceMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub iroh_direct_addrs: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerToHostCommand {
    StartShare {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view_only: Option<bool>,
    },
    StopShare,
    #[serde(alias = "rotate_code")]
    RotatePairingCode,
    SetControlMode {
        view_only: bool,
    },
    SetPrivacyScreen {
        enabled: bool,
    },
    DisconnectPeer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    GetSnapshot,
    SendWol {
        mac_address: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        broadcast_addr: Option<String>,
    },
    RequestApproval {
        request_id: String,
        viewer_label: String,
        permission: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_ip: Option<String>,
    },
    RequestRelaySession {
        session_id: String,
        relay_addr: String,
        host_ticket: String,
        #[serde(default)]
        peer_candidates: Vec<String>,
        expires_at_unix_ms: u64,
    },
    #[serde(rename = "webrtc_offer", alias = "web_rtc_offer")]
    WebRtcOffer {
        offer_sdp: String,
        pairing_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_fps: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bitrate_mbps: Option<u16>,
        #[serde(default)]
        view_only: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ice_servers: Vec<IceServerConfig>,
    },
}

/// WebRTC ICE server entry (STUN or TURN) compatible with browser `RTCIceServer`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Response returned by `GET /api/v1/webrtc/ice-servers`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WebRtcIceServersResponse {
    pub ice_servers: Vec<IceServerConfig>,
}

/// Structured result of a WS-relayed WebRTC offer handled by a Host.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostWebRtcAnswer {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_sdp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_control: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Envelope sent from Server -> Host over `/api/v1/host/control/ws`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ServerControlEnvelope {
    pub request_id: String,
    pub command: ServerToHostCommand,
}

/// Event sent from Host -> Server over `/api/v1/host/control/ws`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostToServerEvent {
    Hello {
        device_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<HostControlSnapshot>,
    },
    CommandResult {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<HostControlSnapshot>,
    },
    ApprovalDecision {
        request_id: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    #[serde(rename = "webrtc_answer", alias = "web_rtc_answer")]
    WebRtcAnswer {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer_sdp: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fps: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hdr: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        can_control: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_code: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    SnapshotUpdate {
        snapshot: HostControlSnapshot,
    },
    Pong {
        #[serde(default)]
        ts_unix_ms: u64,
    },
}

/// Alias enum grouping both directions of the host control WebSocket protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HostControlMessage {
    ServerToHost(ServerControlEnvelope),
    HostToServer(HostToServerEvent),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceCommandResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<HostControlSnapshot>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WolRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broadcast_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_via_device_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WolResponse {
    pub sent: bool,
    pub mac_address: String,
    pub via: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostApprovalRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_token: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostApprovalResponse {
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// --- Track B: NAT / Relay DTOs ---

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayInfoResponse {
    pub enabled: bool,
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_relay_url: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayTicketRequest {
    #[serde(default)]
    pub viewer_candidates: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_token: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayTicketResponse {
    pub session_id: String,
    pub device_id: String,
    #[serde(default)]
    pub relay_addr: String,
    #[serde(default)]
    pub viewer_ticket: String,
    #[serde(default)]
    pub host_notified: bool,
    #[serde(default)]
    pub host_candidates: Vec<String>,
    #[serde(default)]
    pub expires_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iroh_relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_addrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<String>,
    #[serde(default)]
    pub view_only: bool,
}

/// Structured error returned inside `anyhow::Error` by `AccountClient`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountError {
    Api { status: u16, message: String },
    TotpRequired(String),
    Transport(String),
    InvalidUrl(String),
    InvalidResponse(String),
}

impl AccountError {
    /// Returns `true` when the server rejected authentication with HTTP 401.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Api { status: 401, .. })
    }

    /// Returns `true` when the server requires a 6-digit TOTP 2FA code to complete login.
    pub fn is_totp_required(&self) -> bool {
        matches!(self, Self::TotpRequired(_))
    }
}

impl fmt::Display for AccountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api { message, .. }
            | Self::TotpRequired(message)
            | Self::Transport(message)
            | Self::InvalidUrl(message)
            | Self::InvalidResponse(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for AccountError {}

/// Persistent client-side account state stored in `account.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AccountStorage {
    #[serde(default = "default_server_url")]
    pub server_url: String,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<AuthSession>,
}

fn default_server_url() -> String {
    DEFAULT_SERVER_URL.to_owned()
}

impl AccountStorage {
    /// Returns the default `account.json` path under [`app_config_dir`].
    pub fn default_path() -> Result<PathBuf> {
        Ok(app_config_dir()?.join("account.json"))
    }

    /// Loads `account.json` from the default user configuration directory, initializing a persistent `device_id` if absent.
    pub fn load() -> Result<Self> {
        let path = Self::default_path()?;
        Self::load_from(&path)
    }

    /// Loads `account.json` from `path`, initializing and saving a persistent `device_id` if the file does not exist yet.
    pub fn load_from(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let mut storage: Self = serde_json::from_str(&raw).with_context(|| {
                    format!("Could not parse account storage at {}.", path.display())
                })?;
                let mut changed = false;
                if storage.device_id.trim().is_empty() {
                    storage.device_id = Self::generate_device_id()?;
                    changed = true;
                }
                if storage.server_url.trim().is_empty() {
                    storage.server_url = DEFAULT_SERVER_URL.to_owned();
                    changed = true;
                }
                if changed {
                    storage.save_to(path)?;
                }
                Ok(storage)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let storage = Self {
                    server_url: DEFAULT_SERVER_URL.to_owned(),
                    device_id: Self::generate_device_id()?,
                    session: None,
                };
                storage.save_to(path)?;
                Ok(storage)
            }
            Err(error) => Err(error)
                .with_context(|| format!("Could not read account storage at {}.", path.display())),
        }
    }

    /// Saves `account.json` to the default user configuration directory with `0600` permissions on Unix.
    pub fn save(&self) -> Result<()> {
        let path = Self::default_path()?;
        self.save_to(&path)
    }

    /// Atomically writes `account.json` to `path` with `0600` permissions on Unix.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "Could not create account config directory {}.",
                parent.display()
            )
        })?;
        #[cfg(unix)]
        let file_mode: u32 = {
            use std::os::unix::fs::PermissionsExt;
            let shared_service_dir = fs::metadata(parent).ok().is_some_and(|meta| {
                let mode = meta.permissions().mode() & 0o777;
                (mode & 0o020) != 0 && (mode & 0o007) == 0
            });
            if shared_service_dir {
                0o660
            } else {
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                0o600
            }
        };

        let payload =
            serde_json::to_vec_pretty(self).context("Could not serialize account storage.")?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("account.json");
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let write_result = (|| -> Result<()> {
            let mut options = fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(file_mode);
            }
            let mut file = options.open(&temp_path).with_context(|| {
                format!(
                    "Could not create temp account file {}.",
                    temp_path.display()
                )
            })?;
            file.write_all(&payload)?;
            file.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&temp_path, fs::Permissions::from_mode(file_mode))?;
            }
            fs::rename(&temp_path, path).with_context(|| {
                format!("Could not replace account storage file {}.", path.display())
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(file_mode))?;
            }
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }

    /// Clears any cached authentication session without modifying `device_id` or `server_url`.
    pub fn clear_session(&mut self) {
        self.session = None;
    }

    /// Generates a random UUIDv4-formatted per-machine device identifier.
    pub fn generate_device_id() -> Result<String> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)
            .map_err(|error| anyhow!("Device ID randomness unavailable: {error}"))?;
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Ok(format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15],
        ))
    }
}

/// Async byte stream used for HTTP and WebSocket connections to an account server.
pub enum AccountStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for AccountStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for AccountStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

fn account_tls_client_config() -> Result<Arc<ClientConfig>> {
    static TLS_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(cached) = TLS_CONFIG.get() {
        return Ok(Arc::clone(cached));
    }

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .context("Failed to configure TLS protocol versions for account client.")?
            .with_root_certificates(roots)
            .with_no_client_auth();
    // Both REST JSON calls and RFC 6455 host-control WebSockets use HTTP/1.1.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let arc = Arc::new(config);
    let _ = TLS_CONFIG.set(Arc::clone(&arc));
    Ok(TLS_CONFIG.get().map(Arc::clone).unwrap_or(arc))
}

/// Async HTTP/1.1 client for the remoters account & device directory server.
#[derive(Clone, Debug)]
pub struct AccountClient {
    base_url: String,
    connect_target: String,
    host_header: String,
    base_path: String,
    use_tls: bool,
    server_name: String,
}

impl AccountClient {
    /// Creates a new `AccountClient` targeting `base_url` (for example `http://127.0.0.1:8787` or
    /// `https://remoters.example.com`).
    pub fn new(base_url: impl AsRef<str>) -> Result<Self> {
        let trimmed = base_url.as_ref().trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(AccountError::InvalidUrl(
                "Enter an account server URL (for example http://127.0.0.1:8787).".to_owned(),
            )
            .into());
        }
        let with_scheme = if trimmed.contains("://") {
            trimmed.to_owned()
        } else {
            format!("http://{trimmed}")
        };
        let uri: Uri = with_scheme.parse().map_err(|error| {
            AccountError::InvalidUrl(format!("Invalid account server URL `{trimmed}`: {error}"))
        })?;
        let (scheme, default_port, use_tls) = match uri.scheme_str() {
            Some("http") => ("http", 80, false),
            Some("https") => ("https", 443, true),
            Some(scheme) => {
                return Err(AccountError::InvalidUrl(format!(
                    "Unsupported account server scheme `{scheme}://`; only `http://` and `https://` URLs are supported."
                ))
                .into());
            }
            None => {
                return Err(AccountError::InvalidUrl(
                    "Account server URL must include a scheme (`http://` or `https://`)."
                        .to_owned(),
                )
                .into());
            }
        };
        if uri.query().is_some() {
            return Err(AccountError::InvalidUrl(
                "Account server URL must not include a query string.".to_owned(),
            )
            .into());
        }
        let authority = uri.authority().ok_or_else(|| {
            AccountError::InvalidUrl("Account server URL must include a host.".to_owned())
        })?;
        if authority.as_str().contains('@') {
            return Err(AccountError::InvalidUrl(
                "Account server URL must not include userinfo.".to_owned(),
            )
            .into());
        }
        let host = authority.host();
        if host.is_empty() {
            return Err(AccountError::InvalidUrl(
                "Account server URL must include a host.".to_owned(),
            )
            .into());
        }
        let port = authority.port_u16().unwrap_or(default_port);
        let formatted_host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let server_name = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        if use_tls {
            ServerName::try_from(server_name.clone()).map_err(|_| {
                AccountError::InvalidUrl(format!(
                    "Invalid TLS server name `{server_name}` in account server URL."
                ))
            })?;
        }
        let connect_target = format!("{formatted_host}:{port}");
        let host_header = authority.as_str().to_owned();
        let base_path = uri.path().trim_end_matches('/').to_owned();
        let normalized_url = if base_path.is_empty() {
            format!("{scheme}://{host_header}")
        } else {
            format!("{scheme}://{host_header}{base_path}")
        };

        Ok(Self {
            base_url: normalized_url,
            connect_target,
            host_header,
            base_path,
            use_tls,
            server_name,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn is_https(&self) -> bool {
        self.use_tls
    }

    pub fn connect_target(&self) -> &str {
        &self.connect_target
    }

    pub fn host_header(&self) -> &str {
        &self.host_header
    }

    pub fn base_path(&self) -> &str {
        &self.base_path
    }

    /// Opens a TCP (or TLS over TCP for `https://`) stream to this account server.
    pub async fn connect_stream(&self) -> Result<AccountStream> {
        let base_url = &self.base_url;
        let tcp = TcpStream::connect(&self.connect_target)
            .await
            .map_err(|error| {
                AccountError::Transport(format!(
                    "Could not reach account server at {base_url}: {error}"
                ))
            })?;
        let _ = tcp.set_nodelay(true);
        if !self.use_tls {
            return Ok(AccountStream::Plain(tcp));
        }

        let tls_config = account_tls_client_config()?;
        let server_name = ServerName::try_from(self.server_name.clone()).map_err(|_| {
            AccountError::InvalidUrl(format!(
                "Invalid TLS server name `{}` in account server URL.",
                self.server_name
            ))
        })?;
        let tls = TlsConnector::from(tls_config)
            .connect(server_name, tcp)
            .await
            .map_err(|error| {
                AccountError::Transport(format!(
                    "TLS handshake failed for account server at {base_url}: {error}"
                ))
            })?;
        Ok(AccountStream::Tls(Box::new(tls)))
    }

    /// Returns the request path (including `base_path`) for the host WebSocket control channel.
    pub fn host_control_ws_path(&self, device_id: &str) -> String {
        let encoded = encode_path_segment(device_id);
        if self.base_path.is_empty() {
            format!("/api/v1/host/control/ws?device_id={encoded}")
        } else {
            format!(
                "{}/api/v1/host/control/ws?device_id={encoded}",
                self.base_path
            )
        }
    }

    pub async fn health(&self) -> Result<HealthResponse> {
        self.request_json::<(), HealthResponse>(Method::GET, "/health", None, None)
            .await
    }

    pub async fn register(
        &self,
        username: &str,
        password: &str,
        display_name: Option<&str>,
    ) -> Result<AuthSession> {
        let body = RegisterRequest {
            username: username.to_owned(),
            password: password.to_owned(),
            display_name: display_name.map(ToOwned::to_owned),
            invite_code: None,
            device_label: None,
        };
        self.register_with_options(&body).await
    }

    pub async fn register_with_options(&self, req: &RegisterRequest) -> Result<AuthSession> {
        self.request_json(Method::POST, "/api/v1/auth/register", None, Some(req))
            .await
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<AuthSession> {
        let body = LoginRequest {
            username: username.to_owned(),
            password: password.to_owned(),
            totp_code: None,
            device_label: None,
        };
        self.login_with_options(&body).await
    }

    pub async fn login_with_options(&self, req: &LoginRequest) -> Result<AuthSession> {
        self.request_json(Method::POST, "/api/v1/auth/login", None, Some(req))
            .await
    }

    pub async fn logout(&self, token: &str) -> Result<()> {
        self.request_empty(Method::POST, "/api/v1/auth/logout", Some(token))
            .await
    }

    pub async fn me(&self, token: &str) -> Result<AccountUser> {
        let response: MeResponse = self
            .request_json::<(), MeResponse>(Method::GET, "/api/v1/auth/me", Some(token), None)
            .await?;
        Ok(response.user)
    }

    pub async fn change_password(
        &self,
        token: &str,
        current_password: &str,
        new_password: &str,
    ) -> Result<()> {
        let body = ChangePasswordRequest {
            current_password: current_password.to_owned(),
            new_password: new_password.to_owned(),
        };
        self.request_empty_with_body(Method::POST, "/api/v1/auth/password", Some(token), &body)
            .await
    }

    pub async fn list_sessions(&self, token: &str) -> Result<Vec<UserSessionRecord>> {
        let response: SessionsResponse = self
            .request_json::<(), SessionsResponse>(
                Method::GET,
                "/api/v1/auth/sessions",
                Some(token),
                None,
            )
            .await?;
        Ok(response.sessions)
    }

    pub async fn revoke_session(&self, token: &str, session_id: &str) -> Result<()> {
        let encoded = encode_path_segment(session_id);
        let path = format!("/api/v1/auth/sessions/{encoded}");
        self.request_empty(Method::DELETE, &path, Some(token)).await
    }

    pub async fn setup_totp(&self, token: &str) -> Result<TotpSetupResponse> {
        self.request_json::<(), TotpSetupResponse>(
            Method::POST,
            "/api/v1/auth/2fa/setup",
            Some(token),
            None,
        )
        .await
    }

    pub async fn enable_totp(&self, token: &str, code: &str) -> Result<()> {
        let body = TotpCodeRequest {
            code: code.to_owned(),
        };
        self.request_empty_with_body(Method::POST, "/api/v1/auth/2fa/enable", Some(token), &body)
            .await
    }

    pub async fn disable_totp(
        &self,
        token: &str,
        password: Option<&str>,
        code: Option<&str>,
    ) -> Result<()> {
        let body = TotpDisableRequest {
            password: password.map(ToOwned::to_owned),
            code: code.map(ToOwned::to_owned),
        };
        self.request_empty_with_body(Method::POST, "/api/v1/auth/2fa/disable", Some(token), &body)
            .await
    }

    pub async fn list_registration_invites(
        &self,
        token: &str,
    ) -> Result<Vec<RegistrationInviteRecord>> {
        let response: RegistrationInvitesResponse = self
            .request_json::<(), RegistrationInvitesResponse>(
                Method::GET,
                "/api/v1/admin/invites",
                Some(token),
                None,
            )
            .await?;
        Ok(response.invites)
    }

    pub async fn create_registration_invite(
        &self,
        token: &str,
        req: &CreateRegistrationInviteRequest,
    ) -> Result<RegistrationInviteRecord> {
        let response: RegistrationInviteResponse = self
            .request_json(
                Method::POST,
                "/api/v1/admin/invites",
                Some(token),
                Some(req),
            )
            .await?;
        Ok(response.invite)
    }

    pub async fn revoke_registration_invite(&self, token: &str, invite_id: &str) -> Result<()> {
        let encoded = encode_path_segment(invite_id);
        let path = format!("/api/v1/admin/invites/{encoded}");
        self.request_empty(Method::DELETE, &path, Some(token)).await
    }

    pub async fn heartbeat(
        &self,
        token: &str,
        heartbeat: &DeviceHeartbeat,
    ) -> Result<DeviceRecord> {
        let response: DeviceResponse = self
            .request_json(
                Method::POST,
                "/api/v1/devices/heartbeat",
                Some(token),
                Some(heartbeat),
            )
            .await?;
        Ok(response.device)
    }

    pub async fn list_devices(&self, token: &str) -> Result<Vec<DeviceRecord>> {
        let response: DevicesResponse = self
            .request_json::<(), DevicesResponse>(Method::GET, "/api/v1/devices", Some(token), None)
            .await?;
        Ok(response.devices)
    }

    pub async fn update_device(
        &self,
        token: &str,
        device_id: &str,
        req: &UpdateDeviceRequest,
    ) -> Result<DeviceRecord> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}");
        let response: DeviceResponse = self
            .request_json(Method::PATCH, &path, Some(token), Some(req))
            .await?;
        Ok(response.device)
    }

    pub async fn delete_device(&self, token: &str, device_id: &str) -> Result<()> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}");
        self.request_empty(Method::DELETE, &path, Some(token)).await
    }

    pub async fn send_device_command(
        &self,
        token: &str,
        device_id: &str,
        command: &ServerToHostCommand,
    ) -> Result<DeviceCommandResponse> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/commands");
        self.request_json(Method::POST, &path, Some(token), Some(command))
            .await
    }

    pub async fn send_wol(
        &self,
        token: &str,
        device_id: &str,
        req: &WolRequest,
    ) -> Result<WolResponse> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/wol");
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn request_host_approval(
        &self,
        token: Option<&str>,
        device_id: &str,
        req: &HostApprovalRequest,
    ) -> Result<HostApprovalResponse> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/approval");
        self.request_json(Method::POST, &path, token, Some(req))
            .await
    }

    pub async fn list_device_shares(
        &self,
        token: &str,
        device_id: &str,
    ) -> Result<Vec<DeviceShareRecord>> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/shares");
        let response: DeviceSharesResponse = self
            .request_json::<(), DeviceSharesResponse>(Method::GET, &path, Some(token), None)
            .await?;
        Ok(response.shares)
    }

    pub async fn create_device_share(
        &self,
        token: &str,
        device_id: &str,
        req: &CreateDeviceShareRequest,
    ) -> Result<DeviceShareRecord> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/shares");
        let response: DeviceShareResponse = self
            .request_json(Method::POST, &path, Some(token), Some(req))
            .await?;
        Ok(response.share)
    }

    pub async fn revoke_device_share(
        &self,
        token: &str,
        device_id: &str,
        grantee_user_id: &str,
    ) -> Result<()> {
        let encoded_dev = encode_path_segment(device_id);
        let encoded_grantee = encode_path_segment(grantee_user_id);
        let path = format!("/api/v1/devices/{encoded_dev}/shares/{encoded_grantee}");
        self.request_empty(Method::DELETE, &path, Some(token)).await
    }

    pub async fn list_guest_invites(
        &self,
        token: &str,
        device_id: &str,
    ) -> Result<Vec<GuestInviteRecord>> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/guest-invites");
        let response: GuestInvitesResponse = self
            .request_json::<(), GuestInvitesResponse>(Method::GET, &path, Some(token), None)
            .await?;
        Ok(response.invites)
    }

    pub async fn create_guest_invite(
        &self,
        token: &str,
        device_id: &str,
        req: &CreateGuestInviteRequest,
    ) -> Result<GuestInviteRecord> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/guest-invites");
        let response: GuestInviteResponse = self
            .request_json(Method::POST, &path, Some(token), Some(req))
            .await?;
        Ok(response.invite)
    }

    pub async fn revoke_guest_invite(
        &self,
        token: &str,
        device_id: &str,
        invite_id: &str,
    ) -> Result<()> {
        let encoded_dev = encode_path_segment(device_id);
        let encoded_invite = encode_path_segment(invite_id);
        let path = format!("/api/v1/devices/{encoded_dev}/guest-invites/{encoded_invite}");
        self.request_empty(Method::DELETE, &path, Some(token)).await
    }

    pub async fn get_guest_invite_public(&self, code: &str) -> Result<GuestInvitePublicInfo> {
        let encoded = encode_path_segment(code);
        let path = format!("/api/v1/guest/{encoded}");
        self.request_json::<(), GuestInvitePublicInfo>(Method::GET, &path, None, None)
            .await
    }

    pub async fn redeem_guest_invite(&self, code: &str) -> Result<GuestRedeemResponse> {
        let encoded = encode_path_segment(code);
        let path = format!("/api/v1/guest/{encoded}/redeem");
        self.request_json::<(), GuestRedeemResponse>(Method::POST, &path, None, None)
            .await
    }

    pub async fn list_audit_logs(
        &self,
        token: &str,
        device_id: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuditLogRecord>> {
        let mut path = "/api/v1/audit".to_owned();
        let mut params = Vec::new();
        if let Some(dev) = device_id.filter(|d| !d.trim().is_empty()) {
            params.push(format!("device_id={}", encode_path_segment(dev.trim())));
        }
        if let Some(lim) = limit {
            params.push(format!("limit={lim}"));
        }
        if !params.is_empty() {
            path.push('?');
            path.push_str(&params.join("&"));
        }
        let response: AuditLogsResponse = self
            .request_json::<(), AuditLogsResponse>(Method::GET, &path, Some(token), None)
            .await?;
        Ok(response.logs)
    }

    pub async fn record_device_audit(
        &self,
        token: &str,
        device_id: &str,
        req: &RecordAuditEventRequest,
    ) -> Result<AuditLogRecord> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/audit");
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    pub async fn relay_info(&self) -> Result<RelayInfoResponse> {
        self.request_json::<(), RelayInfoResponse>(Method::GET, "/api/v1/relay/info", None, None)
            .await
    }

    pub async fn request_relay_ticket(
        &self,
        token: Option<&str>,
        device_id: &str,
        req: &RelayTicketRequest,
    ) -> Result<RelayTicketResponse> {
        let encoded = encode_path_segment(device_id);
        let path = format!("/api/v1/devices/{encoded}/relay-ticket");
        self.request_json(Method::POST, &path, token, Some(req))
            .await
    }

    async fn request_json<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        body: Option<&Req>,
    ) -> Result<Resp> {
        let payload = match body {
            Some(value) => {
                serde_json::to_vec(value).context("Could not serialize account request payload.")?
            }
            None => Vec::new(),
        };
        let (status, bytes) = self.send_raw(method, path, bearer, payload).await?;
        if !status.is_success() {
            return Err(parse_error_response(status, &bytes).into());
        }
        serde_json::from_slice(&bytes).map_err(|error| {
            AccountError::InvalidResponse(format!(
                "Account server returned an unexpected response: {error}"
            ))
            .into()
        })
    }

    async fn request_empty(&self, method: Method, path: &str, bearer: Option<&str>) -> Result<()> {
        let (status, bytes) = self.send_raw(method, path, bearer, Vec::new()).await?;
        if !status.is_success() {
            return Err(parse_error_response(status, &bytes).into());
        }
        Ok(())
    }

    async fn request_empty_with_body<Req: Serialize>(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        body: &Req,
    ) -> Result<()> {
        let payload =
            serde_json::to_vec(body).context("Could not serialize account request payload.")?;
        let (status, bytes) = self.send_raw(method, path, bearer, payload).await?;
        if !status.is_success() {
            return Err(parse_error_response(status, &bytes).into());
        }
        Ok(())
    }

    async fn send_raw(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        payload: Vec<u8>,
    ) -> Result<(StatusCode, Bytes)> {
        let full_path = if self.base_path.is_empty() {
            path.to_owned()
        } else {
            format!("{}{}", self.base_path, path)
        };
        let has_body = !payload.is_empty();
        let mut builder = Request::builder()
            .method(method)
            .uri(&full_path)
            .header(HOST, &self.host_header)
            .header(CONNECTION, "close");
        if let Some(token) = bearer {
            builder = builder.header(AUTHORIZATION, format!("Bearer {}", token.trim()));
        }
        if has_body {
            builder = builder.header(CONTENT_TYPE, JSON_CONTENT_TYPE);
        }
        let request = builder
            .body(Full::new(Bytes::from(payload)))
            .context("Could not build account HTTP request.")?;

        let base_url = &self.base_url;

        timeout(REQUEST_TIMEOUT, async {
            let stream = self.connect_stream().await?;
            let (mut sender, connection) =
                http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|error| {
                        AccountError::Transport(format!(
                            "Account server HTTP handshake failed at {base_url}: {error}"
                        ))
                    })?;

            let send = async move {
                let response = sender.send_request(request).await.map_err(|error| {
                    AccountError::Transport(format!(
                        "Account server request failed at {base_url}: {error}"
                    ))
                })?;
                let status = response.status();
                let collected = Limited::new(response.into_body(), MAX_RESPONSE_BYTES)
                    .collect()
                    .await
                    .map_err(|error| {
                        AccountError::InvalidResponse(format!(
                            "Could not read account server response: {error}"
                        ))
                    })?;
                Ok::<_, AccountError>((status, collected.to_bytes()))
            };

            let (response_result, conn_result) = tokio::join!(send, connection);
            let outcome = response_result?;
            if let Err(error) = conn_result {
                return Err(AccountError::Transport(format!(
                    "Account server connection error at {base_url}: {error}"
                ))
                .into());
            }
            Ok(outcome)
        })
        .await
        .map_err(|_| {
            anyhow::Error::from(AccountError::Transport(format!(
                "Account server request timed out ({base_url})."
            )))
        })?
    }
}

fn parse_error_response(status: StatusCode, body: &[u8]) -> AccountError {
    if let Ok(parsed) = serde_json::from_slice::<ApiErrorResponse>(body) {
        let trimmed = parsed.error.trim();
        let message = if trimmed.is_empty() {
            let reason = status.canonical_reason().unwrap_or("Request failed");
            format!(
                "Account server returned HTTP {} ({reason}).",
                status.as_u16()
            )
        } else {
            trimmed.to_owned()
        };
        if parsed.totp_required {
            return AccountError::TotpRequired(message);
        }
        if !trimmed.is_empty() {
            return AccountError::Api {
                status: status.as_u16(),
                message,
            };
        }
    }
    let reason = status.canonical_reason().unwrap_or("Request failed");
    AccountError::Api {
        status: status.as_u16(),
        message: format!(
            "Account server returned HTTP {} ({reason}).",
            status.as_u16()
        ),
    }
}

/// Percent-encodes a single URI path segment (RFC 3986 unreserved characters kept raw).
pub fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_char(byte >> 4));
            out.push(hex_char(byte & 0x0f));
        }
    }
    out
}

/// Percent-decodes a single URI path segment.
pub fn decode_path_segment(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex(bytes[i + 1])?;
            let lo = from_hex(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_char(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => unreachable!(),
    }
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
    use std::path::PathBuf;

    use hyper::StatusCode;

    use super::{
        ACCESS_ROLE_OWNER, AccountClient, AccountError, AccountStorage, AccountUser,
        DeviceHeartbeat, DeviceRecord, HostControlSnapshot, HostToServerEvent, LoginRequest,
        ROLE_MEMBER, RegisterRequest, ServerControlEnvelope, ServerToHostCommand,
        decode_path_segment, encode_path_segment, parse_error_response,
    };

    #[test]
    fn path_segment_round_trip() {
        let raw = "macbook pro/123?a=b#c";
        let encoded = encode_path_segment(raw);
        assert_eq!(decode_path_segment(&encoded).as_deref(), Some(raw));
        assert!(decode_path_segment("%zz").is_none());
    }

    #[test]
    fn account_client_url_normalization_and_validation() {
        let client = AccountClient::new("http://127.0.0.1:8787/").unwrap();
        assert!(!client.is_https());
        assert_eq!(client.base_url(), "http://127.0.0.1:8787");
        assert_eq!(
            client.host_control_ws_path("dev/1"),
            "/api/v1/host/control/ws?device_id=dev%2F1"
        );

        let bare = AccountClient::new("127.0.0.1:8787").unwrap();
        assert!(!bare.is_https());
        assert_eq!(bare.base_url(), "http://127.0.0.1:8787");

        let https = AccountClient::new("https://example.com").unwrap();
        assert!(https.is_https());
        assert_eq!(https.base_url(), "https://example.com");
        assert_eq!(https.connect_target(), "example.com:443");

        let https_custom = AccountClient::new("https://example.com:2083/remoters/").unwrap();
        assert!(https_custom.is_https());
        assert_eq!(https_custom.base_url(), "https://example.com:2083/remoters");
        assert_eq!(https_custom.connect_target(), "example.com:2083");
        assert_eq!(
            https_custom.host_control_ws_path("dev/1"),
            "/remoters/api/v1/host/control/ws?device_id=dev%2F1"
        );

        assert!(AccountClient::new("ftp://example.com").is_err());
        assert!(AccountClient::new("").is_err());
        assert!(AccountClient::new("http://127.0.0.1:8787?foo=1").is_err());
    }

    #[test]
    fn legacy_json_payloads_deserialize_with_defaults() {
        let legacy_user: AccountUser =
            serde_json::from_str(r#"{"id":"usr_1","username":"alice","created_at_unix_ms":1000}"#)
                .unwrap();
        assert_eq!(legacy_user.role, ROLE_MEMBER);
        assert!(!legacy_user.totp_enabled);
        assert!(!legacy_user.is_admin());

        let legacy_hb: DeviceHeartbeat = serde_json::from_str(
            r#"{"device_id":"d1","name":"Mini","platform":"macOS","sharing":true,"view_only":false}"#,
        )
        .unwrap();
        assert!(legacy_hb.mac_address.is_none());
        assert!(legacy_hb.metrics.is_none());

        let legacy_dev: DeviceRecord = serde_json::from_str(
            r#"{"device_id":"d1","name":"Mini","platform":"macOS","sharing":true,"view_only":false,"last_seen_unix_ms":100,"online":true}"#,
        )
        .unwrap();
        assert_eq!(legacy_dev.access_role, ACCESS_ROLE_OWNER);
        assert!(legacy_dev.allow_file_transfer);
        assert!(!legacy_dev.require_approval);
        assert!(!legacy_dev.control_connected);

        let legacy_login: LoginRequest =
            serde_json::from_str(r#"{"username":"alice","password":"secret"}"#).unwrap();
        assert!(legacy_login.totp_code.is_none());

        let legacy_reg: RegisterRequest =
            serde_json::from_str(r#"{"username":"alice","password":"secret"}"#).unwrap();
        assert!(legacy_reg.invite_code.is_none());
    }

    #[test]
    fn control_channel_wire_schema_and_totp_error_parsing() {
        let alias_cmd: ServerToHostCommand =
            serde_json::from_str(r#"{"type":"rotate_code"}"#).unwrap();
        assert_eq!(alias_cmd, ServerToHostCommand::RotatePairingCode);

        let env = ServerControlEnvelope {
            request_id: "req_1".into(),
            command: ServerToHostCommand::SetPrivacyScreen { enabled: true },
        };
        let encoded = serde_json::to_string(&env).unwrap();
        let decoded: ServerControlEnvelope = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, env);

        let evt = HostToServerEvent::CommandResult {
            request_id: "req_1".into(),
            ok: true,
            message: None,
            snapshot: Some(HostControlSnapshot {
                device_id: "d1".into(),
                sharing: true,
                view_only: false,
                privacy_screen: true,
                ..Default::default()
            }),
        };
        let evt_json = serde_json::to_string(&evt).unwrap();
        let evt_back: HostToServerEvent = serde_json::from_str(&evt_json).unwrap();
        assert_eq!(evt_back, evt);

        let err = parse_error_response(
            StatusCode::UNAUTHORIZED,
            br#"{"error":"TOTP required","totp_required":true}"#,
        );
        assert!(err.is_totp_required());
        assert_eq!(err, AccountError::TotpRequired("TOTP required".into()));
    }

    #[test]
    fn account_storage_persists_device_id_and_permissions() {
        let dir = PathBuf::from(format!(
            "{}/remoters-account-test-{}-{}",
            std::env::temp_dir().display(),
            std::process::id(),
            super::TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let path = dir.join("account.json");

        let loaded = AccountStorage::load_from(&path).unwrap();
        assert!(!loaded.device_id.is_empty());
        assert_eq!(loaded.server_url, super::DEFAULT_SERVER_URL);
        assert!(loaded.session.is_none());

        let reloaded = AccountStorage::load_from(&path).unwrap();
        assert_eq!(reloaded.device_id, loaded.device_id);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn account_storage_preserves_group_rw_in_shared_service_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = PathBuf::from(format!(
            "{}/remoters-shared-account-test-{}-{}",
            std::env::temp_dir().display(),
            std::process::id(),
            super::TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();

        let path = dir.join("account.json");
        let storage = AccountStorage {
            server_url: super::DEFAULT_SERVER_URL.to_owned(),
            device_id: "shared-dev-1".to_owned(),
            session: None,
        };
        storage.save_to(&path).unwrap();

        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o770);
        assert_eq!(file_mode, 0o660);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_config_dir_honors_env_override_and_ignores_blank() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var_os(super::CONFIG_DIR_ENV);
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                unsafe {
                    match self.0.take() {
                        Some(val) => std::env::set_var(super::CONFIG_DIR_ENV, val),
                        None => std::env::remove_var(super::CONFIG_DIR_ENV),
                    }
                }
            }
        }
        let _restore = Restore(previous);

        let custom = std::env::temp_dir().join("remoters-custom-config-dir");
        unsafe {
            std::env::set_var(super::CONFIG_DIR_ENV, &custom);
        }
        assert_eq!(super::app_config_dir().unwrap(), custom);
        assert_eq!(
            AccountStorage::default_path().unwrap(),
            custom.join("account.json")
        );

        unsafe {
            std::env::set_var(super::CONFIG_DIR_ENV, "   ");
        }
        let fallback = super::app_config_dir().unwrap();
        assert_ne!(fallback, PathBuf::from("   "));
        assert!(fallback.ends_with("remoters"));
    }
}
