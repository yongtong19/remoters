use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use remoters_core::{
    account::{
        ACCESS_ROLE_SHARED, AccountError, AccountUser, AuditLogRecord, AuthSession,
        DeviceCommandResponse, DeviceRecord, DeviceShareRecord, GuestInviteRecord,
        HostControlSnapshot, PERM_CONTROL, PERM_VIEW_ONLY, RegistrationInviteRecord,
        ServerToHostCommand, TotpSetupResponse, UserSessionRecord, WolResponse,
    },
    video::Format,
};
use serde::{Deserialize, Serialize};

use crate::input::codec_label;

#[derive(Debug, Serialize)]
struct ErrorResponse {
    ok: bool,
    error: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    totp_required: bool,
}

#[derive(Debug, Serialize)]
struct OkResponse {
    ok: bool,
}

#[derive(Debug, Serialize)]
struct AuthUserDto {
    id: String,
    username: String,
    display_name: Option<String>,
    role: String,
    totp_enabled: bool,
}

impl From<AccountUser> for AuthUserDto {
    fn from(user: AccountUser) -> Self {
        Self {
            id: user.id,
            username: user.username,
            display_name: user.display_name,
            role: user.role,
            totp_enabled: user.totp_enabled,
        }
    }
}

#[derive(Debug, Serialize)]
struct AuthResponse {
    ok: bool,
    token: String,
    user: AuthUserDto,
}

#[derive(Debug, Serialize)]
struct UserOkResponse {
    ok: bool,
    user: AuthUserDto,
}

#[derive(Debug, Serialize)]
pub(crate) struct DeviceRecordDto {
    #[serde(flatten)]
    pub(crate) record: DeviceRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) shared_permission: Option<String>,
    pub(crate) relay_available: bool,
}

impl DeviceRecordDto {
    pub(crate) fn from_record(record: DeviceRecord, relay_enabled: bool) -> Self {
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

#[derive(Debug, Serialize)]
struct DeviceOkResponse {
    ok: bool,
    device: DeviceRecordDto,
}

#[derive(Debug, Serialize)]
struct DevicesOkResponse {
    ok: bool,
    devices: Vec<DeviceRecordDto>,
}

#[derive(Debug, Serialize)]
struct SessionsOkResponse {
    ok: bool,
    sessions: Vec<UserSessionRecord>,
}

#[derive(Debug, Serialize)]
struct TotpSetupOkResponse {
    ok: bool,
    secret: String,
    otpauth_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    qr_code_data_url: Option<String>,
}

#[derive(Debug, Serialize)]
struct RegistrationInvitesOkResponse {
    ok: bool,
    invites: Vec<RegistrationInviteRecord>,
}

#[derive(Debug, Serialize)]
struct RegistrationInviteOkResponse {
    ok: bool,
    invite: RegistrationInviteRecord,
}

#[derive(Debug, Serialize)]
struct DeviceSharesOkResponse {
    ok: bool,
    shares: Vec<DeviceShareRecord>,
}

#[derive(Debug, Serialize)]
struct DeviceShareOkResponse {
    ok: bool,
    share: DeviceShareRecord,
}

#[derive(Debug, Serialize)]
struct GuestInvitesOkResponse {
    ok: bool,
    invites: Vec<GuestInviteRecord>,
}

#[derive(Debug, Serialize)]
struct GuestInviteOkResponse {
    ok: bool,
    invite: GuestInviteRecord,
}

#[derive(Debug, Serialize)]
struct AuditLogsOkResponse {
    ok: bool,
    logs: Vec<AuditLogRecord>,
}

#[derive(Debug, Serialize)]
struct DeviceCommandOkResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<HostControlSnapshot>,
}

#[derive(Debug, Serialize)]
struct WolOkResponse {
    ok: bool,
    sent: bool,
    mac_address: String,
    via: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct DiscoveredHostDto {
    pub(crate) instance_id: u64,
    pub(crate) address: String,
    pub(crate) host_name: String,
    pub(crate) platform: String,
    pub(crate) display_label: String,
    pub(crate) view_only: bool,
}

#[derive(Debug, Serialize)]
struct DiscoveryOkResponse {
    ok: bool,
    hosts: Vec<DiscoveredHostDto>,
}

#[derive(Debug, Default, Deserialize)]
struct StartSharePayload {
    #[serde(default)]
    view_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct SetPrivacyScreenPayload {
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

pub(crate) fn parse_device_command(
    command_type: &str,
    payload_json: Option<&str>,
) -> Result<ServerToHostCommand> {
    let trimmed_payload = payload_json.map(str::trim).filter(|raw| !raw.is_empty());
    match command_type.trim() {
        "start_share" => {
            let payload = match trimmed_payload {
                Some(raw) => serde_json::from_str::<StartSharePayload>(raw)
                    .context("Invalid start_share payload JSON.")?,
                None => StartSharePayload::default(),
            };
            Ok(ServerToHostCommand::StartShare {
                view_only: payload.view_only,
            })
        }
        "stop_share" => Ok(ServerToHostCommand::StopShare),
        "rotate_code" | "rotate_pairing_code" => Ok(ServerToHostCommand::RotatePairingCode),
        "set_privacy_screen" => {
            let raw = trimmed_payload
                .ok_or_else(|| anyhow!("Missing payload JSON for set_privacy_screen."))?;
            let payload: SetPrivacyScreenPayload =
                serde_json::from_str(raw).context("Invalid set_privacy_screen payload JSON.")?;
            Ok(ServerToHostCommand::SetPrivacyScreen {
                enabled: payload.enabled,
            })
        }
        "set_control_mode" => {
            let raw = trimmed_payload
                .ok_or_else(|| anyhow!("Missing payload JSON for set_control_mode."))?;
            let payload: SetControlModePayload =
                serde_json::from_str(raw).context("Invalid set_control_mode payload JSON.")?;
            Ok(ServerToHostCommand::SetControlMode {
                view_only: payload.view_only,
            })
        }
        "disconnect_peer" => {
            let payload = match trimmed_payload {
                Some(raw) => serde_json::from_str::<DisconnectPeerPayload>(raw)
                    .context("Invalid disconnect_peer payload JSON.")?,
                None => DisconnectPeerPayload::default(),
            };
            Ok(ServerToHostCommand::DisconnectPeer {
                peer_id: payload
                    .peer_id
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            })
        }
        "get_snapshot" => Ok(ServerToHostCommand::GetSnapshot),
        other => Err(anyhow!("Unsupported device command `{other}`.")),
    }
}

const ROLLING_SAMPLE_CAPACITY: usize = 128;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TransportSnapshot {
    pub(crate) rtt: Duration,
    pub(crate) lost_packets: u64,
    pub(crate) udp_video_active: bool,
    pub(crate) supports_rfi: bool,
    pub(crate) fec_recovered_frames: u64,
    pub(crate) fec_erased_frames: u64,
    pub(crate) relayed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionStatsDto {
    ok: bool,
    width: u16,
    height: u16,
    target_fps: u16,
    codec: &'static str,
    hdr: bool,
    fps: f64,
    video_bps: f64,
    rtt_ms: f64,
    rtt_p95_ms: f64,
    encode_ms: f64,
    encode_p95_ms: f64,
    e2e_ms: f64,
    e2e_p95_ms: f64,
    jitter_ms: f64,
    lost_packets: u64,
    udp_video_active: bool,
    supports_rfi: bool,
    rfi_recovery_frames: u64,
    fec_recovered_frames: u64,
    fec_erased_frames: u64,
    relayed: bool,
}

pub(crate) fn error_json(error: impl std::fmt::Display) -> String {
    serde_json::to_string(&ErrorResponse {
        ok: false,
        error: format!("{error:#}"),
        totp_required: false,
    })
    .unwrap_or_else(|_| r#"{"ok":false,"error":"Serialization failed."}"#.to_owned())
}

pub(crate) fn account_error_json(error: &anyhow::Error) -> String {
    let totp_required = error
        .downcast_ref::<AccountError>()
        .is_some_and(AccountError::is_totp_required);
    serde_json::to_string(&ErrorResponse {
        ok: false,
        error: format!("{error:#}"),
        totp_required,
    })
    .unwrap_or_else(|_| r#"{"ok":false,"error":"Serialization failed."}"#.to_owned())
}

pub(crate) fn auth_success_json(session: AuthSession) -> String {
    serde_json::to_string(&AuthResponse {
        ok: true,
        token: session.token,
        user: session.user.into(),
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn user_success_json(user: AccountUser) -> String {
    serde_json::to_string(&UserOkResponse {
        ok: true,
        user: user.into(),
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn device_success_json(device: DeviceRecord, relay_enabled: bool) -> String {
    serde_json::to_string(&DeviceOkResponse {
        ok: true,
        device: DeviceRecordDto::from_record(device, relay_enabled),
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn devices_success_json_with_relay(
    devices: Vec<DeviceRecord>,
    relay_enabled: bool,
) -> String {
    let dtos = devices
        .into_iter()
        .map(|device| DeviceRecordDto::from_record(device, relay_enabled))
        .collect();
    serde_json::to_string(&DevicesOkResponse {
        ok: true,
        devices: dtos,
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn sessions_success_json(sessions: Vec<UserSessionRecord>) -> String {
    serde_json::to_string(&SessionsOkResponse { ok: true, sessions })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn totp_setup_success_json(setup: TotpSetupResponse) -> String {
    serde_json::to_string(&TotpSetupOkResponse {
        ok: true,
        secret: setup.secret,
        otpauth_uri: setup.otpauth_uri,
        qr_code_data_url: setup.qr_code_data_url,
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn registration_invites_success_json(invites: Vec<RegistrationInviteRecord>) -> String {
    serde_json::to_string(&RegistrationInvitesOkResponse { ok: true, invites })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn registration_invite_success_json(invite: RegistrationInviteRecord) -> String {
    serde_json::to_string(&RegistrationInviteOkResponse { ok: true, invite })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn device_shares_success_json(shares: Vec<DeviceShareRecord>) -> String {
    serde_json::to_string(&DeviceSharesOkResponse { ok: true, shares })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn device_share_success_json(share: DeviceShareRecord) -> String {
    serde_json::to_string(&DeviceShareOkResponse { ok: true, share })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn guest_invites_success_json(invites: Vec<GuestInviteRecord>) -> String {
    serde_json::to_string(&GuestInvitesOkResponse { ok: true, invites })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn guest_invite_success_json(invite: GuestInviteRecord) -> String {
    serde_json::to_string(&GuestInviteOkResponse { ok: true, invite })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn audit_logs_success_json(logs: Vec<AuditLogRecord>) -> String {
    serde_json::to_string(&AuditLogsOkResponse { ok: true, logs })
        .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn device_command_success_json(response: DeviceCommandResponse) -> String {
    let error = if response.ok {
        None
    } else {
        Some(
            response
                .message
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| "Remote command failed.".to_owned()),
        )
    };
    serde_json::to_string(&DeviceCommandOkResponse {
        ok: response.ok,
        error,
        message: response.message,
        snapshot: response.snapshot,
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn wol_success_json(response: WolResponse) -> String {
    serde_json::to_string(&WolOkResponse {
        ok: true,
        sent: response.sent,
        mac_address: response.mac_address,
        via: response.via,
    })
    .unwrap_or_else(|error| error_json(error))
}

pub(crate) fn ok_json() -> String {
    serde_json::to_string(&OkResponse { ok: true }).unwrap_or_else(|_| r#"{"ok":true}"#.to_owned())
}

pub(crate) fn discovery_success_json(hosts: Vec<DiscoveredHostDto>) -> String {
    serde_json::to_string(&DiscoveryOkResponse { ok: true, hosts })
        .unwrap_or_else(|error| error_json(error))
}

struct SampleRing {
    samples: [u64; ROLLING_SAMPLE_CAPACITY],
    len: usize,
    next: usize,
}

impl SampleRing {
    const fn new() -> Self {
        Self {
            samples: [0; ROLLING_SAMPLE_CAPACITY],
            len: 0,
            next: 0,
        }
    }

    fn push(&mut self, value_us: u64) {
        self.samples[self.next] = value_us;
        self.next = (self.next + 1) % ROLLING_SAMPLE_CAPACITY;
        if self.len < ROLLING_SAMPLE_CAPACITY {
            self.len += 1;
        }
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn p95_ms(&self) -> f64 {
        if self.len == 0 {
            return 0.0;
        }
        let mut sorted = [0u64; ROLLING_SAMPLE_CAPACITY];
        sorted[..self.len].copy_from_slice(&self.samples[..self.len]);
        sorted[..self.len].sort_unstable();
        let idx = (self.len * 95)
            .div_ceil(100)
            .saturating_sub(1)
            .min(self.len - 1);
        sorted[idx] as f64 / 1000.0
    }

    fn jitter_ms(&self) -> f64 {
        if self.len < 2 {
            return 0.0;
        }
        let start = if self.len == ROLLING_SAMPLE_CAPACITY {
            self.next
        } else {
            0
        };
        let mut diff_sum = 0u64;
        let mut prev = self.samples[start];
        for i in 1..self.len {
            let curr = self.samples[(start + i) % ROLLING_SAMPLE_CAPACITY];
            diff_sum = diff_sum.saturating_add(curr.abs_diff(prev));
            prev = curr;
        }
        (diff_sum as f64 / (self.len - 1) as f64) / 1000.0
    }
}

pub(crate) struct StatsAccumulator {
    format: Format,
    window_start: Instant,
    frames: u64,
    video_bytes: u64,
    rfi_recovery_frames: u64,
    encode_us_sum: u64,
    encode_samples: u64,
    e2e_us_sum: u64,
    e2e_samples: u64,
    encode_ring: SampleRing,
    rtt_ring: SampleRing,
    e2e_ring: SampleRing,
    last_encode_ms: f64,
    last_encode_p95_ms: f64,
    last_rtt_p95_ms: f64,
    last_e2e_ms: f64,
    last_e2e_p95_ms: f64,
    last_jitter_ms: f64,
}

impl StatsAccumulator {
    pub(crate) fn new(format: Format) -> Self {
        Self {
            format,
            window_start: Instant::now(),
            frames: 0,
            video_bytes: 0,
            rfi_recovery_frames: 0,
            encode_us_sum: 0,
            encode_samples: 0,
            e2e_us_sum: 0,
            e2e_samples: 0,
            encode_ring: SampleRing::new(),
            rtt_ring: SampleRing::new(),
            e2e_ring: SampleRing::new(),
            last_encode_ms: 0.0,
            last_encode_p95_ms: 0.0,
            last_rtt_p95_ms: 0.0,
            last_e2e_ms: 0.0,
            last_e2e_p95_ms: 0.0,
            last_jitter_ms: 0.0,
        }
    }

    pub(crate) fn record_frame(
        &mut self,
        bytes: usize,
        host_latency_us: u32,
        rtt: Duration,
        rfi_recovery: bool,
    ) {
        self.frames += 1;
        self.video_bytes += bytes as u64;
        if rfi_recovery {
            self.rfi_recovery_frames = self.rfi_recovery_frames.saturating_add(1);
        }
        let host = u64::from(host_latency_us);
        if host > 0 {
            self.encode_us_sum += host;
            self.encode_samples += 1;
            self.encode_ring.push(host);
        }
        let rtt_us = rtt.as_micros() as u64;
        if rtt_us > 0 {
            self.rtt_ring.push(rtt_us);
        }
        let one_way_us = rtt_us / 2;
        let total_us = host.saturating_add(one_way_us);
        self.e2e_us_sum += total_us;
        self.e2e_samples += 1;
        self.e2e_ring.push(total_us);
    }

    pub(crate) fn flush_json(&mut self, now: Instant, transport: TransportSnapshot) -> String {
        let elapsed = now.saturating_duration_since(self.window_start);
        let secs = elapsed.as_secs_f64().max(0.001);
        let fps = self.frames as f64 / secs;
        let video_bps = (self.video_bytes as f64 * 8.0) / secs;
        let rtt_us = transport.rtt.as_micros() as u64;
        if self.frames == 0 && rtt_us > 0 {
            self.rtt_ring.push(rtt_us);
        }
        if self.encode_samples > 0 {
            self.last_encode_ms = (self.encode_us_sum as f64 / self.encode_samples as f64) / 1000.0;
        }
        if !self.encode_ring.is_empty() {
            self.last_encode_p95_ms = self.encode_ring.p95_ms();
        }
        if !self.rtt_ring.is_empty() {
            self.last_rtt_p95_ms = self.rtt_ring.p95_ms();
        }
        if self.e2e_samples > 0 {
            self.last_e2e_ms = (self.e2e_us_sum as f64 / self.e2e_samples as f64) / 1000.0;
        }
        if !self.e2e_ring.is_empty() {
            self.last_e2e_p95_ms = self.e2e_ring.p95_ms();
            self.last_jitter_ms = self.e2e_ring.jitter_ms();
        }

        self.window_start = now;
        self.frames = 0;
        self.video_bytes = 0;
        self.encode_us_sum = 0;
        self.encode_samples = 0;
        self.e2e_us_sum = 0;
        self.e2e_samples = 0;

        let dto = SessionStatsDto {
            ok: true,
            width: self.format.width,
            height: self.format.height,
            target_fps: self.format.frames_per_second,
            codec: codec_label(self.format.codec),
            hdr: self.format.hdr,
            fps,
            video_bps,
            rtt_ms: transport.rtt.as_secs_f64() * 1000.0,
            rtt_p95_ms: self.last_rtt_p95_ms,
            encode_ms: self.last_encode_ms,
            encode_p95_ms: self.last_encode_p95_ms,
            e2e_ms: self.last_e2e_ms,
            e2e_p95_ms: self.last_e2e_p95_ms,
            jitter_ms: self.last_jitter_ms,
            lost_packets: transport.lost_packets,
            udp_video_active: transport.udp_video_active,
            supports_rfi: transport.supports_rfi,
            rfi_recovery_frames: self.rfi_recovery_frames,
            fec_recovered_frames: transport.fec_recovered_frames,
            fec_erased_frames: transport.fec_erased_frames,
            relayed: transport.relayed,
        };
        serde_json::to_string(&dto).unwrap_or_else(|error| error_json(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoters_core::{
        account::{DeviceMetrics, ROLE_ADMIN},
        video::Codec,
    };
    use serde_json::Value;

    #[test]
    fn account_and_discovery_json_serialization() {
        let err: Value = serde_json::from_str(&error_json("bad password")).unwrap();
        assert_eq!(err["ok"], false);
        assert_eq!(err["error"], "bad password");
        assert!(err.get("totp_required").is_none());

        let totp_err: anyhow::Error =
            AccountError::TotpRequired("2FA code required.".into()).into();
        let totp_err_val: Value = serde_json::from_str(&account_error_json(&totp_err)).unwrap();
        assert_eq!(totp_err_val["ok"], false);
        assert_eq!(totp_err_val["totp_required"], true);
        assert_eq!(totp_err_val["error"], "2FA code required.");

        let normal_err: anyhow::Error = AccountError::Api {
            status: 401,
            message: "Invalid credentials.".into(),
        }
        .into();
        let normal_err_val: Value = serde_json::from_str(&account_error_json(&normal_err)).unwrap();
        assert_eq!(normal_err_val["ok"], false);
        assert!(normal_err_val.get("totp_required").is_none());

        let ok: Value = serde_json::from_str(&ok_json()).unwrap();
        assert_eq!(ok["ok"], true);

        let auth = auth_success_json(AuthSession {
            token: "tok_123".into(),
            user: AccountUser {
                id: "u1".into(),
                username: "alice".into(),
                display_name: Some("Alice".into()),
                created_at_unix_ms: 42,
                role: ROLE_ADMIN.into(),
                totp_enabled: true,
            },
            expires_at_unix_ms: None,
        });
        let auth_val: Value = serde_json::from_str(&auth).unwrap();
        assert_eq!(auth_val["ok"], true);
        assert_eq!(auth_val["token"], "tok_123");
        assert_eq!(auth_val["user"]["id"], "u1");
        assert_eq!(auth_val["user"]["username"], "alice");
        assert_eq!(auth_val["user"]["display_name"], "Alice");
        assert_eq!(auth_val["user"]["role"], "admin");
        assert_eq!(auth_val["user"]["totp_enabled"], true);

        let devices = devices_success_json_with_relay(
            vec![
                DeviceRecord {
                    device_id: "dev1".into(),
                    name: "Studio Mac".into(),
                    platform: "macOS".into(),
                    host_address: Some("192.168.1.50:47821".into()),
                    pairing_code: Some("abc".into()),
                    sharing: true,
                    view_only: false,
                    display_label: "2560x1440".into(),
                    last_seen_unix_ms: 1700000000,
                    online: true,
                    group_name: Some("Workstations".into()),
                    tags: vec!["lab".into(), "gpu".into()],
                    mac_address: Some("AA:BB:CC:DD:EE:FF".into()),
                    metrics: Some(DeviceMetrics {
                        cpu_percent: Some(32.5),
                        memory_mb: Some(8192),
                        encoder: Some("VideoToolbox".into()),
                        viewer_count: 1,
                        service_mode: Some("user".into()),
                        uptime_secs: Some(3600),
                    }),
                    require_approval: true,
                    access_role: "owner".into(),
                    owner_username: None,
                    allow_file_transfer: true,
                    control_connected: true,
                    iroh_endpoint_id: Some("iroh-endpoint-abc123".into()),
                    iroh_relay_url: Some("https://relay.example.invalid".into()),
                    iroh_direct_addrs: vec!["192.0.2.50:47821".into()],
                },
                DeviceRecord {
                    device_id: "dev2".into(),
                    name: "Shared Rig".into(),
                    platform: "Windows".into(),
                    host_address: Some("10.0.0.8:47821".into()),
                    pairing_code: Some("xyz".into()),
                    sharing: true,
                    view_only: true,
                    display_label: "1920x1080".into(),
                    last_seen_unix_ms: 1700000001,
                    online: true,
                    access_role: ACCESS_ROLE_SHARED.into(),
                    owner_username: Some("bob".into()),
                    allow_file_transfer: false,
                    control_connected: false,
                    ..Default::default()
                },
            ],
            true,
        );
        let dev_val: Value = serde_json::from_str(&devices).unwrap();
        assert_eq!(dev_val["ok"], true);
        assert_eq!(dev_val["devices"][0]["device_id"], "dev1");
        assert_eq!(dev_val["devices"][0]["group_name"], "Workstations");
        assert_eq!(dev_val["devices"][0]["tags"][0], "lab");
        assert_eq!(dev_val["devices"][0]["mac_address"], "AA:BB:CC:DD:EE:FF");
        assert_eq!(dev_val["devices"][0]["metrics"]["memory_mb"], 8192);
        assert_eq!(dev_val["devices"][0]["require_approval"], true);
        assert_eq!(dev_val["devices"][0]["control_connected"], true);
        assert_eq!(dev_val["devices"][0]["relay_available"], true);
        assert_eq!(
            dev_val["devices"][0]["iroh_endpoint_id"],
            "iroh-endpoint-abc123"
        );
        assert_eq!(
            dev_val["devices"][0]["iroh_relay_url"],
            "https://relay.example.invalid"
        );
        assert!(dev_val["devices"][0].get("shared_permission").is_none());

        assert_eq!(dev_val["devices"][1]["access_role"], "shared");
        assert_eq!(dev_val["devices"][1]["owner_username"], "bob");
        assert_eq!(dev_val["devices"][1]["shared_permission"], "view_only");
        assert_eq!(dev_val["devices"][1]["allow_file_transfer"], false);
        assert_eq!(dev_val["devices"][1]["relay_available"], false);

        let disc = discovery_success_json(vec![DiscoveredHostDto {
            instance_id: 99,
            address: "192.168.1.20:47821".into(),
            host_name: "Gaming-PC".into(),
            platform: "Windows".into(),
            display_label: "Primary".into(),
            view_only: true,
        }]);
        let disc_val: Value = serde_json::from_str(&disc).unwrap();
        assert_eq!(disc_val["ok"], true);
        assert_eq!(disc_val["hosts"][0]["instance_id"], 99);
        assert_eq!(disc_val["hosts"][0]["view_only"], true);
    }

    #[test]
    fn wave3_control_tower_and_security_dtos_serialize_cleanly() {
        let totp: Value = serde_json::from_str(&totp_setup_success_json(TotpSetupResponse {
            secret: "JBSWY3DPEHPK3PXP".into(),
            otpauth_uri: "otpauth://totp/Remote.rs:alice?secret=JBSWY3DPEHPK3PXP".into(),
            qr_code_data_url: Some("data:image/png;base64,iVBORw0KGgo=".into()),
        }))
        .unwrap();
        assert_eq!(totp["ok"], true);
        assert_eq!(totp["secret"], "JBSWY3DPEHPK3PXP");
        assert_eq!(
            totp["qr_code_data_url"],
            "data:image/png;base64,iVBORw0KGgo="
        );

        let cmd_ok: Value =
            serde_json::from_str(&device_command_success_json(DeviceCommandResponse {
                ok: true,
                message: Some("Rotated pairing code".into()),
                snapshot: Some(HostControlSnapshot {
                    device_id: "dev1".into(),
                    sharing: true,
                    view_only: false,
                    privacy_screen: true,
                    pairing_code: Some("1234-5678".into()),
                    ..Default::default()
                }),
            }))
            .unwrap();
        assert_eq!(cmd_ok["ok"], true);
        assert_eq!(cmd_ok["snapshot"]["privacy_screen"], true);

        let cmd_fail: Value =
            serde_json::from_str(&device_command_success_json(DeviceCommandResponse {
                ok: false,
                message: Some("Host offline".into()),
                snapshot: None,
            }))
            .unwrap();
        assert_eq!(cmd_fail["ok"], false);
        assert_eq!(cmd_fail["error"], "Host offline");

        let wol: Value = serde_json::from_str(&wol_success_json(WolResponse {
            sent: true,
            mac_address: "AA:BB:CC:DD:EE:FF".into(),
            via: "direct".into(),
        }))
        .unwrap();
        assert_eq!(wol["ok"], true);
        assert_eq!(wol["sent"], true);
        assert_eq!(wol["via"], "direct");
    }

    #[test]
    fn parse_device_command_handles_all_supported_commands() {
        assert_eq!(
            parse_device_command("start_share", Some(r#"{"view_only":true}"#)).unwrap(),
            ServerToHostCommand::StartShare {
                view_only: Some(true)
            }
        );
        assert_eq!(
            parse_device_command("start_share", None).unwrap(),
            ServerToHostCommand::StartShare { view_only: None }
        );
        assert_eq!(
            parse_device_command("stop_share", None).unwrap(),
            ServerToHostCommand::StopShare
        );
        assert_eq!(
            parse_device_command("rotate_code", None).unwrap(),
            ServerToHostCommand::RotatePairingCode
        );
        assert_eq!(
            parse_device_command("set_privacy_screen", Some(r#"{"enabled":true}"#)).unwrap(),
            ServerToHostCommand::SetPrivacyScreen { enabled: true }
        );
        assert_eq!(
            parse_device_command("set_control_mode", Some(r#"{"view_only":false}"#)).unwrap(),
            ServerToHostCommand::SetControlMode { view_only: false }
        );
        assert_eq!(
            parse_device_command("disconnect_peer", Some(r#"{"peer_id":"p1"}"#)).unwrap(),
            ServerToHostCommand::DisconnectPeer {
                peer_id: Some("p1".into())
            }
        );
        assert!(parse_device_command("unknown_cmd", None).is_err());
    }

    #[test]
    fn stats_json_uses_expected_camel_case_fields() {
        let mut stats = StatsAccumulator::new(Format {
            codec: Codec::Hevc,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        });
        let t0 = stats.window_start;
        stats.record_frame(125_000, 4_500, Duration::from_millis(12), true);
        let json = stats.flush_json(
            t0 + Duration::from_millis(500),
            TransportSnapshot {
                rtt: Duration::from_millis(12),
                lost_packets: 3,
                udp_video_active: true,
                supports_rfi: true,
                fec_recovered_frames: 4,
                fec_erased_frames: 1,
                relayed: true,
            },
        );
        let parsed: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["width"], 1920);
        assert_eq!(parsed["height"], 1080);
        assert_eq!(parsed["targetFps"], 60);
        assert_eq!(parsed["codec"], "HEVC");
        assert_eq!(parsed["hdr"], false);
        assert_eq!(parsed["lostPackets"], 3);
        assert_eq!(parsed["udpVideoActive"], true);
        assert_eq!(parsed["supportsRfi"], true);
        assert_eq!(parsed["rfiRecoveryFrames"], 1);
        assert_eq!(parsed["fecRecoveredFrames"], 4);
        assert_eq!(parsed["fecErasedFrames"], 1);
        assert_eq!(parsed["relayed"], true);
        assert!((parsed["fps"].as_f64().unwrap() - 2.0).abs() < 0.01);
        assert!((parsed["videoBps"].as_f64().unwrap() - 2_000_000.0).abs() < 1.0);
        assert!((parsed["rttMs"].as_f64().unwrap() - 12.0).abs() < 0.01);
        assert!((parsed["rttP95Ms"].as_f64().unwrap() - 12.0).abs() < 0.01);
        assert!((parsed["encodeMs"].as_f64().unwrap() - 4.5).abs() < 0.01);
        assert!((parsed["encodeP95Ms"].as_f64().unwrap() - 4.5).abs() < 0.01);
        assert!((parsed["e2eMs"].as_f64().unwrap() - 10.5).abs() < 0.01);
        assert!((parsed["e2eP95Ms"].as_f64().unwrap() - 10.5).abs() < 0.01);
        assert!((parsed["jitterMs"].as_f64().unwrap() - 0.0).abs() < 0.01);

        let mut av1_hdr_stats = StatsAccumulator::new(Format {
            codec: Codec::Av1,
            width: 2400,
            height: 1080,
            frames_per_second: 120,
            hdr: true,
        });
        let t1 = av1_hdr_stats.window_start;
        av1_hdr_stats.record_frame(200_000, 2_000, Duration::from_millis(6), false);
        let av1_json = av1_hdr_stats.flush_json(
            t1 + Duration::from_millis(500),
            TransportSnapshot {
                rtt: Duration::from_millis(6),
                lost_packets: 0,
                udp_video_active: false,
                supports_rfi: false,
                fec_recovered_frames: 0,
                fec_erased_frames: 0,
                relayed: false,
            },
        );
        let av1_parsed: Value = serde_json::from_str(&av1_json).unwrap();
        assert_eq!(av1_parsed["codec"], "AV1");
        assert_eq!(av1_parsed["hdr"], true);
        assert_eq!(av1_parsed["udpVideoActive"], false);
        assert_eq!(av1_parsed["supportsRfi"], false);
        assert_eq!(av1_parsed["rfiRecoveryFrames"], 0);
        assert_eq!(av1_parsed["relayed"], false);
    }

    #[test]
    fn sample_ring_and_stats_accumulator_compute_rolling_p95_and_jitter() {
        let mut ring = SampleRing::new();
        assert_eq!(ring.p95_ms(), 0.0);
        assert_eq!(ring.jitter_ms(), 0.0);

        for _ in 0..19 {
            ring.push(10_000);
        }
        ring.push(30_000);
        assert!((ring.p95_ms() - 10.0).abs() < 0.01);
        ring.push(30_000);
        assert!((ring.p95_ms() - 30.0).abs() < 0.01);

        // Wrap around past ROLLING_SAMPLE_CAPACITY with alternating 8ms / 12ms samples.
        for i in 0..200 {
            ring.push(if i % 2 == 0 { 8_000 } else { 12_000 });
        }
        assert!((ring.p95_ms() - 12.0).abs() < 0.01);
        assert!((ring.jitter_ms() - 4.0).abs() < 0.01);

        let mut stats = StatsAccumulator::new(Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        });
        let t0 = stats.window_start;
        for i in 0..20 {
            let spike = i >= 18;
            let host_us = if spike { 8_000 } else { 2_000 };
            let rtt = Duration::from_millis(if spike { 16 } else { 4 });
            stats.record_frame(40_000, host_us, rtt, false);
        }
        let json = stats.flush_json(
            t0 + Duration::from_millis(500),
            TransportSnapshot {
                rtt: Duration::from_millis(4),
                lost_packets: 1,
                ..TransportSnapshot::default()
            },
        );
        let parsed: Value = serde_json::from_str(&json).unwrap();
        assert!((parsed["encodeMs"].as_f64().unwrap() - 2.6).abs() < 0.01);
        assert!((parsed["encodeP95Ms"].as_f64().unwrap() - 8.0).abs() < 0.01);
        assert!((parsed["rttP95Ms"].as_f64().unwrap() - 16.0).abs() < 0.01);
        assert!((parsed["e2eMs"].as_f64().unwrap() - 5.2).abs() < 0.01);
        assert!((parsed["e2eP95Ms"].as_f64().unwrap() - 16.0).abs() < 0.01);
        assert!((parsed["jitterMs"].as_f64().unwrap() - (12.0 / 19.0)).abs() < 0.02);
    }
}
