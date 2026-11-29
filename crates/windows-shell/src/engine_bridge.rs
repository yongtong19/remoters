//! Pure-Rust engine bridge between `crates/windows-shell` and `crates/desktop-engine`.
//!
//! Because `crates/windows-shell` is 100% pure Rust (`windows = "0.61"`), on Windows it links
//! directly against `crates/desktop-engine` with **zero C-ABI marshaling overhead** and
//! zero `gpui` dependencies.
//!
//! - [`LiveEngineBridge`] wraps `remoters_desktop_engine::DesktopEngine` for live sessions,
//!   host sharing, LAN discovery, account devices, Instant Replay DVR + Rewind, Coherence Mode,
//!   Soft KVM, Sidecar, and settings persistence.
//! - [`FixtureEngineBridge`] implements the exact same trait as a lightweight no-op for
//!   `--ui-fixture` visual verification and unit tests.

use std::{
    ffi::c_void,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use remoters_core::{
    Button, CoherenceViewerCommand, Input,
    kvm::{ScreenEdge, SidecarDisplaySpec},
};
use remoters_desktop_engine::{
    DesktopEngine, EngineConfig,
    events::EngineEventKind as RawEngineEventKind,
    host::HostStartConfig,
    host_service::unix_now_ms,
    kvm_sidecar::SidecarPhaseDto,
    settings::{FramePacingMode, Locale, ThemePreference},
    video::VideoSurfacePayload,
    viewer::{ConnectParams, SessionStatus as EngineSessionStatus, make_point},
};

use crate::{
    app_state::{
        AppState, ApprovalModalState, CoherenceWindowItem, DeviceItem, ReplayState, ServiceStatus,
        SessionStatus, SessionTab, SessionTelemetry,
    },
    cli::{CliOptions, LocaleId, ThemeMode},
    video_math::CoherenceRect,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameSource {
    Live,
    Rewind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EngineEventKind {
    SessionVideoFrameReady,
    ReplayRewindFrameReady,
    SessionStateChanged,
    CoherenceWindowsUpdated,
    SessionTelemetryUpdated,
    HostApprovalsChanged,
    HostStateChanged,
    ServiceSnapshotUpdated,
    ReplayStatusUpdated,
    DiscoveryHostsUpdated,
    AccountUpdated,
    KvmOrSidecarUpdated,
    Other(u32),
}

#[derive(Clone, Debug)]
pub struct EngineEvent {
    pub seq: u64,
    pub kind: EngineEventKind,
    pub session_id: u64,
    pub payload_json: Option<String>,
}

/// Zero-copy GPU or CPU video frame acquired from `desktop-engine`.
/// On Windows hardware decode, `d3d11_texture` holds a COM-retained `ID3D11Texture2D`
/// directly on the shell's shared `ID3D11Device` (zero copies, zero cross-device sync).
pub struct AcquiredVideoFrame {
    pub session_id: u64,
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    pub is_hdr: bool,
    pub source: FrameSource,
    #[cfg(target_os = "windows")]
    pub d3d11_texture: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    pub cpu_bgra: Option<(Arc<Vec<u8>>, u32)>,
}

#[derive(Clone, Debug, Default)]
pub struct LiveConnectRequest {
    pub address: String,
    pub pairing_code: String,
    pub title: Option<String>,
    pub pacing: Option<String>,
    pub bitrate_mbps: Option<u16>,
    pub fps_cap: Option<u16>,
}

#[derive(Clone, Debug, Default)]
pub struct LiveHostRequest {
    pub bind: Option<String>,
    pub display: Option<String>,
    pub view_only: bool,
    pub control_mode: Option<String>,
    pub privacy_screen: bool,
}

pub type UiWakeCallback = Box<dyn Fn() + Send + Sync + 'static>;
pub type VideoWakeCallback = Box<dyn Fn(u64, FrameSource) + Send + Sync + 'static>;

/// Pure-Rust boundary consumed by `MainWindow`, `VideoLayer`, and `CoherenceWindowManager`.
pub trait EngineBridge: Send + Sync {
    fn is_live_engine(&self) -> bool {
        false
    }

    /// Registers caller's `ID3D11Device*` + separate UI wake & zero-alloc direct video wake callbacks.
    fn start(
        &self,
        _config_dir: Option<&str>,
        _d3d11_device_raw: *mut c_void,
        _ui_wake: UiWakeCallback,
        _video_wake: VideoWakeCallback,
    ) {
    }

    /// Starts the engine using parsed CLI options (config dir, account server, debug log).
    fn start_with_options(
        &self,
        opts: &CliOptions,
        d3d11_device_raw: *mut c_void,
        ui_wake: UiWakeCallback,
        video_wake: VideoWakeCallback,
    ) {
        self.start(
            opts.config_dir.as_deref(),
            d3d11_device_raw,
            ui_wake,
            video_wake,
        );
    }

    /// Silences callbacks and shuts down Tokio runtime / workers cleanly.
    fn shutdown(&self) {}

    /// Non-blocking UI event poll (drained on Win32 UI thread).
    fn poll_event(&self) -> Option<EngineEvent> {
        None
    }

    /// Zero-copy latest video/rewind frame acquisition (called directly from dedicated `VideoPresentThread`).
    fn acquire_video_frame(
        &self,
        _session_id: u64,
        _last_seen_seq: u64,
        _source: FrameSource,
    ) -> Option<AcquiredVideoFrame> {
        None
    }

    fn initial_settings(&self) -> Option<(ThemeMode, LocaleId)> {
        None
    }

    fn sync_app_state(&self, _state: &mut AppState) {}

    fn connect_session(&self, _req: LiveConnectRequest) -> Result<u64, String> {
        Err("Live engine is not active.".to_owned())
    }

    fn close_session(&self, _session_id: u64) {}

    fn start_host(&self, _req: LiveHostRequest) -> Result<(), String> {
        Err("Live engine is not active.".to_owned())
    }

    fn stop_host(&self) {}

    fn set_kvm_enabled(&self, _enabled: bool) {}

    fn sidecar_request(&self, _session_id: u64, _edge_idx: usize) {}

    fn sidecar_stop(&self, _session_id: u64) {}

    fn refresh_discovery(&self) {}

    fn set_theme(&self, _theme: ThemeMode) {}
    fn set_locale(&self, _locale: LocaleId) {}

    // Input (x, y normalized 0..=65535; vk_code = Win32 VK_*)
    fn send_pointer_move(&self, _session_id: u64, _x: u16, _y: u16) {}
    fn send_pointer_button(
        &self,
        _session_id: u64,
        _x: u16,
        _y: u16,
        _button: MouseButton,
        _down: bool,
    ) {
    }
    fn send_key(&self, _session_id: u64, _vk_code: u16, _down: bool) {}
    fn send_text_input(&self, _session_id: u64, _utf8: &str) {}
    fn send_scroll(&self, _session_id: u64, _x: u16, _y: u16, _vertical: i16, _horizontal: i16) {}
    fn send_release_all(&self, _session_id: u64) {}
    fn send_files(
        &self,
        _session_id: u64,
        _paths: &[String],
        _coherence_window_id: u64,
        _drop_point: Option<(f32, f32)>,
    ) {
    }

    // Session Control Center toggles
    fn set_audio_muted(&self, _session_id: u64, _muted: bool) {}
    fn set_mic_enabled(&self, _session_id: u64, _enabled: bool) {}
    fn set_remote_privacy(&self, _session_id: u64, _enabled: bool) {}
    fn set_static_rgb_enabled(&self, _session_id: u64, _enabled: bool) {}
    fn set_coherence_enabled(&self, _session_id: u64, _enabled: bool) {}
    fn coherence_close_window(&self, _session_id: u64, _window_id: u64) {}
    fn rewind_enter(&self, _session_id: u64) {}
    fn rewind_exit(&self, _session_id: u64) {}
    fn rewind_set_playing(&self, _session_id: u64, _playing: bool) {}
    fn rewind_seek(&self, _session_id: u64, _position_us: u64) {}
    fn set_replay_preset(&self, _session_id: u64, _preset_secs: u32) {}
    fn save_replay_clip(&self, _session_id: u64) {}
    fn respond_approval(&self, _request_id: &str, _approved: bool, _view_only: bool) {}
}

/// Standalone no-op/fixture implementation used during `--ui-fixture` preview and UI unit tests.
#[derive(Default)]
pub struct FixtureEngineBridge;

impl EngineBridge for FixtureEngineBridge {}

/// Live bridge directly wrapping `remoters_desktop_engine::DesktopEngine` without C-ABI overhead.
#[derive(Default)]
pub struct LiveEngineBridge {
    engine: Mutex<Option<Arc<DesktopEngine>>>,
}

impl LiveEngineBridge {
    pub fn new() -> Self {
        Self::default()
    }

    fn engine(&self) -> Option<Arc<DesktopEngine>> {
        self.engine
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(Arc::clone)
    }

    fn start_internal(
        &self,
        config_dir: Option<&str>,
        account_server_url: Option<&str>,
        debug_log_path: Option<&str>,
        d3d11_device_raw: *mut c_void,
        ui_wake: UiWakeCallback,
        video_wake: VideoWakeCallback,
    ) {
        self.shutdown();

        let cfg = EngineConfig {
            config_dir: config_dir.map(PathBuf::from),
            account_server_url: account_server_url.map(ToOwned::to_owned),
            debug_log_path: debug_log_path.map(PathBuf::from),
            d3d11_device: d3d11_device_raw,
            ..EngineConfig::default()
        };

        let Ok(eng) = DesktopEngine::create(cfg) else {
            return;
        };
        let eng = Arc::new(eng);

        let ui_cb: Arc<dyn Fn() + Send + Sync> = Arc::from(ui_wake);
        eng.events().set_rust_wake(Some(ui_cb));

        let vid_cb_raw: Arc<dyn Fn(u64, FrameSource) + Send + Sync> = Arc::from(video_wake);
        eng.events()
            .set_rust_video_wake(Some(Arc::new(move |sid, src_u32| {
                let src = if src_u32 == 1 {
                    FrameSource::Rewind
                } else {
                    FrameSource::Live
                };
                vid_cb_raw(sid, src);
            })));

        eng.discovery().refresh();
        eng.host().poll_service_status();
        if eng.account().state_dto().signed_in {
            let _ = eng.account().refresh_devices();
        }

        *self.engine.lock().unwrap_or_else(|p| p.into_inner()) = Some(eng);
    }
}

impl Drop for LiveEngineBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl EngineBridge for LiveEngineBridge {
    fn is_live_engine(&self) -> bool {
        true
    }

    fn start(
        &self,
        config_dir: Option<&str>,
        d3d11_device_raw: *mut c_void,
        ui_wake: UiWakeCallback,
        video_wake: VideoWakeCallback,
    ) {
        self.start_internal(
            config_dir,
            None,
            None,
            d3d11_device_raw,
            ui_wake,
            video_wake,
        );
    }

    fn start_with_options(
        &self,
        opts: &CliOptions,
        d3d11_device_raw: *mut c_void,
        ui_wake: UiWakeCallback,
        video_wake: VideoWakeCallback,
    ) {
        self.start_internal(
            opts.config_dir.as_deref(),
            opts.account_server.as_deref(),
            opts.debug_log.as_deref(),
            d3d11_device_raw,
            ui_wake,
            video_wake,
        );
    }

    fn shutdown(&self) {
        if let Some(eng) = self.engine.lock().unwrap_or_else(|p| p.into_inner()).take() {
            eng.shutdown();
        }
    }

    fn poll_event(&self) -> Option<EngineEvent> {
        let eng = self.engine()?;
        let ev = eng.poll_event()?;
        let kind = match ev.kind {
            RawEngineEventKind::SessionVideoFrameReady => EngineEventKind::SessionVideoFrameReady,
            RawEngineEventKind::ReplayRewindFrameReady => EngineEventKind::ReplayRewindFrameReady,
            RawEngineEventKind::SessionStateChanged => EngineEventKind::SessionStateChanged,
            RawEngineEventKind::CoherenceWindowsUpdated
            | RawEngineEventKind::CoherenceModeChanged => EngineEventKind::CoherenceWindowsUpdated,
            RawEngineEventKind::SessionTelemetryUpdated
            | RawEngineEventKind::SessionTransferProgress
            | RawEngineEventKind::SessionTransferFinished => {
                EngineEventKind::SessionTelemetryUpdated
            }
            RawEngineEventKind::HostApprovalsChanged => EngineEventKind::HostApprovalsChanged,
            RawEngineEventKind::HostStateChanged | RawEngineEventKind::HostPeersChanged => {
                EngineEventKind::HostStateChanged
            }
            RawEngineEventKind::ServiceSnapshotUpdated
            | RawEngineEventKind::ServiceActionFinished => EngineEventKind::ServiceSnapshotUpdated,
            RawEngineEventKind::ReplayStatusUpdated => EngineEventKind::ReplayStatusUpdated,
            RawEngineEventKind::DiscoveryHostsUpdated => EngineEventKind::DiscoveryHostsUpdated,
            RawEngineEventKind::AccountSignedIn
            | RawEngineEventKind::AccountSignedOut
            | RawEngineEventKind::AccountDevicesUpdated
            | RawEngineEventKind::AccountDeviceRemoved
            | RawEngineEventKind::AccountRelayInfoUpdated => EngineEventKind::AccountUpdated,
            RawEngineEventKind::KvmStateChanged | RawEngineEventKind::SidecarStateChanged => {
                EngineEventKind::KvmOrSidecarUpdated
            }
            other => EngineEventKind::Other(other as u32),
        };
        Some(EngineEvent {
            seq: ev.seq,
            kind,
            session_id: ev.session_id,
            payload_json: ev.payload_json,
        })
    }

    fn acquire_video_frame(
        &self,
        session_id: u64,
        last_seen_seq: u64,
        source: FrameSource,
    ) -> Option<AcquiredVideoFrame> {
        let eng = self.engine()?;
        let slot = eng.sessions().get(session_id).ok()?;
        let snap = match source {
            FrameSource::Live => slot.acquire_video_frame(last_seen_seq)?,
            FrameSource::Rewind => slot.acquire_rewind_frame(last_seen_seq)?,
        };
        #[cfg(target_os = "windows")]
        let d3d11_texture = match &snap.payload {
            VideoSurfacePayload::WindowsD3d11Texture { texture, .. } => Some(texture.clone()),
            _ => None,
        };
        let cpu_bgra = match &snap.payload {
            VideoSurfacePayload::CpuBgra8 { data, stride } => Some((Arc::clone(data), *stride)),
            _ => None,
        };
        Some(AcquiredVideoFrame {
            session_id: snap.session_id,
            frame_seq: snap.frame_seq,
            width: snap.width,
            height: snap.height,
            is_hdr: snap.is_hdr,
            source,
            #[cfg(target_os = "windows")]
            d3d11_texture,
            cpu_bgra,
        })
    }

    fn initial_settings(&self) -> Option<(ThemeMode, LocaleId)> {
        let eng = self.engine()?;
        let theme = from_engine_theme(eng.settings().theme());
        let locale = from_engine_locale(eng.settings().locale());
        Some((theme, locale))
    }

    fn sync_app_state(&self, state: &mut AppState) {
        let Some(eng) = self.engine() else {
            return;
        };

        let acc = eng.account().state_dto();
        state.signed_in = acc.signed_in;
        if let Some(user) = &acc.user {
            state.account_name = user
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&user.username)
                .to_owned();
            state.account_handle = format!("@{}", user.username);
        } else {
            state.account_name.clear();
            state.account_handle.clear();
        }
        state.my_devices = acc
            .devices
            .iter()
            .map(|d| {
                let r = &d.record;
                DeviceItem {
                    id: r.device_id.clone(),
                    name: r.name.clone(),
                    platform: r.platform.clone(),
                    address: r.host_address.clone().unwrap_or_default(),
                    masked_code: r
                        .pairing_code
                        .as_deref()
                        .map(mask_pairing_code)
                        .unwrap_or_default(),
                    display_label: r.display_label.clone(),
                    group_name: r
                        .group_name
                        .clone()
                        .unwrap_or_else(|| "My Devices".to_owned()),
                    encoder: String::new(),
                    online: r.online,
                    sharing: r.sharing,
                    view_only: r.view_only,
                    is_nearby: false,
                }
            })
            .collect();

        state.nearby_devices = eng
            .discovery()
            .hosts()
            .into_iter()
            .map(|h| DeviceItem {
                id: format!("lan-{}", h.instance_id),
                name: h.host_name,
                platform: h.platform,
                address: h.address,
                masked_code: String::new(),
                display_label: h.display_label,
                group_name: "LAN".to_owned(),
                encoder: String::new(),
                online: true,
                sharing: true,
                view_only: h.view_only,
                is_nearby: true,
            })
            .collect();

        if state.selected_device_id.is_empty()
            && let Some(first) = state.my_devices.first().or(state.nearby_devices.first())
        {
            state.selected_device_id = first.id.clone();
        }

        let host = eng.host().state_dto();
        state.sharing_active = host.sharing;
        state.share_masked_code = host
            .pairing_code
            .as_deref()
            .map(mask_pairing_code)
            .unwrap_or_default();
        if let Some(bind) = &host.bind_addr
            && let Some((ip, port)) = bind.split_once(':')
        {
            state.share_ip = ip.to_owned();
            state.share_port = port.to_owned();
        }
        state.service_status = if host.service_running {
            ServiceStatus::Running
        } else if host.service_installed {
            ServiceStatus::Stopped
        } else {
            ServiceStatus::NotInstalled
        };
        if let Some(req) = host.pending_approvals.first() {
            let now = unix_now_ms();
            state.approval = ApprovalModalState {
                open: true,
                request_id: req.request_id.clone(),
                requester: req.requester.clone(),
                source_ip: req.source_ip.clone().unwrap_or_default(),
                view_only_requested: req.requested_view_only,
                remaining_secs: req.remaining_secs_at(now) as u32,
                total_secs: 30,
            };
        } else {
            state.approval.open = false;
        }

        state.soft_kvm_enabled = eng.kvm().state_dto().enabled;

        let prev_tabs = std::mem::take(&mut state.sessions);
        let mut next_tabs = Vec::new();
        let mut any_sidecar_active = false;

        for dto in eng.sessions().list() {
            let prev = prev_tabs.iter().find(|t| t.id == dto.session_id);
            let mut tab = SessionTab::new(dto.session_id, dto.title, dto.address);
            tab.status = match dto.status {
                EngineSessionStatus::Connecting => SessionStatus::Connecting,
                EngineSessionStatus::Reconnecting => SessionStatus::Reconnecting,
                EngineSessionStatus::Live => SessionStatus::Live,
                EngineSessionStatus::Closed => SessionStatus::Closed,
            };
            tab.can_control = dto.can_control;
            tab.controlling = dto.can_control;
            tab.audio_muted = dto.audio_muted;
            tab.mic_enabled = dto.mic_enabled;
            tab.privacy_screen = dto.remote_privacy;
            tab.static_rgb_enabled = dto.static_rgb_enabled;
            tab.coherence_enabled = dto.coherence_enabled;
            tab.replay_preset_secs = dto.replay_preset_secs;
            if let Some(p) = prev {
                tab.control_center_open = p.control_center_open;
                tab.stats_hud_pinned = p.stats_hud_pinned;
                tab.transfer = p.transfer.clone();
            }

            if let Ok(slot) = eng.sessions().get(dto.session_id) {
                let telem = slot.telemetry_dto();
                tab.telemetry = SessionTelemetry {
                    width: u32::from(telem.width.max(1)),
                    height: u32::from(telem.height.max(1)),
                    target_fps: u32::from(telem.target_fps),
                    codec: telem.codec,
                    fps: telem.fps as f32,
                    video_mbps: (telem.video_bps / 1_000_000.0) as f32,
                    e2e_ms: telem.e2e_ms as f32,
                    encode_ms: telem.encode_ms as f32,
                    decode_ms: telem.decode_ms as f32,
                    rtt_ms: telem.rtt_ms as f32,
                };

                let r = slot.replay_status();
                let dur = r.rewind_duration_us.max(1) as f32;
                tab.replay = ReplayState {
                    active: r.rewind_active,
                    playing: r.rewind_playing,
                    behind_live_secs: (r.rewind_duration_us.saturating_sub(r.rewind_position_us))
                        as f32
                        / 1_000_000.0,
                    window_secs: (r.buffered_ms as f32 / 1000.0).max(1.0),
                    progress: (r.rewind_position_us as f32 / dur).clamp(0.0, 1.0),
                    keyframe_ticks: Vec::new(),
                };

                let coh = slot.coherence_snapshot();
                tab.coherence_windows = coh
                    .windows
                    .into_iter()
                    .map(|w| CoherenceWindowItem {
                        window_id: w.window_id,
                        title: w.title,
                        app_name: w.app_name,
                        bounds: CoherenceRect {
                            x: w.bounds.x,
                            y: w.bounds.y,
                            width: w.bounds.width,
                            height: w.bounds.height,
                        },
                        is_popup: w.is_popup,
                        is_focused: w.is_focused,
                    })
                    .collect();

                if !matches!(slot.sidecar_state(), SidecarPhaseDto::Inactive) {
                    any_sidecar_active = true;
                }
            }

            next_tabs.push(tab);
        }

        state.sidecar_active = any_sidecar_active;
        state.sessions = next_tabs;
        if state.active_tab_id != 0 && !state.sessions.iter().any(|s| s.id == state.active_tab_id) {
            state.active_tab_id = state.sessions.last().map(|s| s.id).unwrap_or(0);
        }
    }

    fn connect_session(&self, req: LiveConnectRequest) -> Result<u64, String> {
        let eng = self
            .engine()
            .ok_or_else(|| "Engine is not running.".to_owned())?;
        let frame_pacing = match req
            .pacing
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "balanced" => FramePacingMode::Balanced,
            _ => FramePacingMode::LowLatency,
        };
        let params = ConnectParams {
            address: req.address,
            pairing_code: req.pairing_code,
            title: req.title,
            frame_pacing,
            bitrate_mbps: req.bitrate_mbps,
            fps_cap: req.fps_cap,
            ..ConnectParams::default()
        };
        eng.sessions().open(params).map_err(|e| format!("{e:#}"))
    }

    fn close_session(&self, session_id: u64) {
        if let Some(eng) = self.engine() {
            let _ = eng.sessions().close(session_id);
        }
    }

    fn start_host(&self, req: LiveHostRequest) -> Result<(), String> {
        let eng = self
            .engine()
            .ok_or_else(|| "Engine is not running.".to_owned())?;
        let cfg = HostStartConfig {
            bind: req.bind,
            display: req.display,
            view_only: req.view_only,
            control_mode: req.control_mode,
            privacy_screen: req.privacy_screen,
        };
        eng.host().start_host(cfg).map_err(|e| format!("{e:#}"))
    }

    fn stop_host(&self) {
        if let Some(eng) = self.engine() {
            eng.host().stop_host();
        }
    }

    fn set_kvm_enabled(&self, enabled: bool) {
        if let Some(eng) = self.engine() {
            eng.kvm().set_enabled(enabled);
        }
    }

    fn sidecar_request(&self, session_id: u64, edge_idx: usize) {
        let Some(eng) = self.engine() else { return };
        let Ok(slot) = eng.sessions().get(session_id) else {
            return;
        };
        let placement = match edge_idx % 4 {
            0 => ScreenEdge::Left,
            1 => ScreenEdge::Right,
            2 => ScreenEdge::Top,
            _ => ScreenEdge::Bottom,
        };
        let spec = SidecarDisplaySpec {
            width: 1920,
            height: 1080,
            scale_factor_x100: 100,
            refresh_hz: 60,
            placement,
        };
        let _ = slot.sidecar_request(spec);
    }

    fn sidecar_stop(&self, session_id: u64) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.sidecar_stop();
        }
    }

    fn refresh_discovery(&self) {
        if let Some(eng) = self.engine() {
            eng.discovery().refresh();
        }
    }

    fn set_theme(&self, theme: ThemeMode) {
        if let Some(eng) = self.engine() {
            let _ = eng.settings().set_theme(to_engine_theme(theme));
        }
    }

    fn set_locale(&self, locale: LocaleId) {
        if let Some(eng) = self.engine() {
            let _ = eng.settings().set_locale(locale.as_code());
        }
    }

    fn send_pointer_move(&self, session_id: u64, x: u16, y: u16) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.send_input(Input::Move(make_point(x, y)));
        }
    }

    fn send_pointer_button(
        &self,
        session_id: u64,
        x: u16,
        y: u16,
        button: MouseButton,
        down: bool,
    ) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.send_input(Input::Button {
                at: make_point(x, y),
                button: to_core_button(button),
                down,
            });
        }
    }

    fn send_key(&self, session_id: u64, vk_code: u16, down: bool) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.send_input(Input::Key {
                code: vk_code,
                down,
            });
        }
    }

    fn send_text_input(&self, session_id: u64, utf8: &str) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.send_text_input(utf8);
        }
    }

    fn send_scroll(&self, session_id: u64, x: u16, y: u16, vertical: i16, horizontal: i16) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.send_input(Input::Scroll {
                at: make_point(x, y),
                vertical,
                horizontal,
            });
        }
    }

    fn send_release_all(&self, session_id: u64) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.send_input(Input::Release);
        }
    }

    fn send_files(
        &self,
        session_id: u64,
        paths: &[String],
        coherence_window_id: u64,
        drop_point: Option<(f32, f32)>,
    ) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.send_files(paths, coherence_window_id, drop_point, false);
        }
    }

    fn set_audio_muted(&self, session_id: u64, muted: bool) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            slot.set_audio_muted(muted);
        }
    }

    fn set_mic_enabled(&self, session_id: u64, enabled: bool) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            slot.set_mic_enabled(enabled);
        }
    }

    fn set_remote_privacy(&self, session_id: u64, enabled: bool) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            slot.set_remote_privacy(enabled);
        }
    }

    fn set_static_rgb_enabled(&self, session_id: u64, enabled: bool) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            slot.set_static_rgb_enabled(enabled);
        }
    }

    fn set_coherence_enabled(&self, session_id: u64, enabled: bool) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.coherence_set_enabled(enabled);
        }
    }

    fn coherence_close_window(&self, session_id: u64, window_id: u64) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.coherence_send_command(CoherenceViewerCommand::CloseWindow { window_id });
        }
    }

    fn rewind_enter(&self, session_id: u64) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.rewind_enter();
        }
    }

    fn rewind_exit(&self, session_id: u64) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.rewind_exit();
        }
    }

    fn rewind_set_playing(&self, session_id: u64, playing: bool) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.rewind_set_playing(playing);
        }
    }

    fn rewind_seek(&self, session_id: u64, position_us: u64) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.rewind_seek(position_us);
        }
    }

    fn set_replay_preset(&self, session_id: u64, preset_secs: u32) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
        {
            let _ = slot.set_replay_preset(preset_secs);
        }
    }

    fn save_replay_clip(&self, session_id: u64) {
        if let Some(eng) = self.engine()
            && let Ok(slot) = eng.sessions().get(session_id)
            && let Ok(rt) = eng.runtime_handle()
        {
            slot.save_replay_clip_async(None, &rt);
        }
    }

    fn respond_approval(&self, request_id: &str, approved: bool, view_only: bool) {
        if let Some(eng) = self.engine() {
            let _ = eng.host().respond_approval(request_id, approved, view_only);
        }
    }
}

fn to_engine_theme(theme: ThemeMode) -> ThemePreference {
    match theme {
        ThemeMode::System => ThemePreference::System,
        ThemeMode::Light => ThemePreference::Light,
        ThemeMode::Dark => ThemePreference::Dark,
    }
}

fn from_engine_theme(theme: ThemePreference) -> ThemeMode {
    match theme {
        ThemePreference::System => ThemeMode::System,
        ThemePreference::Light => ThemeMode::Light,
        ThemePreference::Dark => ThemeMode::Dark,
    }
}

fn from_engine_locale(locale: Locale) -> LocaleId {
    match locale {
        Locale::En => LocaleId::En,
        Locale::ZhCn => LocaleId::ZhCn,
        Locale::Es => LocaleId::Es,
        Locale::Fr => LocaleId::Fr,
        Locale::Ja => LocaleId::Ja,
        Locale::Ko => LocaleId::Ko,
    }
}

fn to_core_button(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

fn mask_pairing_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("••••-{tail}")
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };

    use super::*;

    #[test]
    fn live_engine_bridge_boots_persists_settings_and_shuts_down() {
        let dir = std::env::temp_dir().join(format!(
            "remoters-win-bridge-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let dir_str = dir.to_string_lossy().into_owned();

        let bridge = LiveEngineBridge::new();
        assert!(bridge.is_live_engine());

        let ui_wakes = Arc::new(AtomicUsize::new(0));
        let vid_wakes = Arc::new(AtomicU64::new(0));
        let ui_c = Arc::clone(&ui_wakes);
        let vid_c = Arc::clone(&vid_wakes);

        bridge.start(
            Some(&dir_str),
            std::ptr::null_mut(),
            Box::new(move || {
                ui_c.fetch_add(1, Ordering::Relaxed);
            }),
            Box::new(move |sid, _src| {
                vid_c.store(sid, Ordering::Relaxed);
            }),
        );

        bridge.set_theme(ThemeMode::Dark);
        bridge.set_locale(LocaleId::ZhCn);
        assert_eq!(
            bridge.initial_settings(),
            Some((ThemeMode::Dark, LocaleId::ZhCn))
        );

        bridge.set_kvm_enabled(true);
        let mut st = AppState::default();
        bridge.sync_app_state(&mut st);
        assert!(st.soft_kvm_enabled);
        assert!(ui_wakes.load(Ordering::Relaxed) >= 1);

        bridge.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
