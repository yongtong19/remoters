use std::{
    collections::HashMap,
    net::SocketAddrV4,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use remoters_core::{
    Button, CoherenceViewerCommand, GamepadState, HostDisplayDescriptor, Input, Point,
    kvm::SidecarDisplaySpec,
    network::Pairing,
    session::{
        ClipboardImageFormat, CursorShape, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
        MAX_DROP_FILES_COUNT, sanitize_relative_path,
    },
};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use crate::{
    coherence::{CoherenceSessionState, CoherenceSnapshotDto, HostOs},
    events::{EngineEventKind, EventBus},
    kvm_sidecar::SidecarPhaseDto,
    replay::{ReplayController, ReplayStatusDto},
    settings::{CodecPref, FramePacingMode},
    video::{
        FrameSource, StaticOverlayMailbox, StaticOverlaySnapshot, VideoFrameSnapshot, VideoMailbox,
    },
};

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayFallbackParams {
    pub server_url: String,
    pub token: String,
    pub device_id: String,
    pub iroh_endpoint_id: Option<String>,
    pub iroh_relay_url: Option<String>,
    pub iroh_direct_addrs: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolutionRequest {
    pub mode: String,
    pub width: Option<u16>,
    pub height: Option<u16>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectParams {
    pub address: String,
    pub pairing_code: String,
    pub title: Option<String>,
    pub codec_preference: CodecPref,
    pub hdr: bool,
    pub resolution: ResolutionRequest,
    pub fps_cap: Option<u16>,
    pub bitrate_mbps: Option<u16>,
    pub frame_pacing: FramePacingMode,
    pub relay_fallback: Option<RelayFallbackParams>,
    pub remote_control_device_id: Option<String>,
    pub host_os: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct StreamQualityPatch {
    pub codec_preference: Option<CodecPref>,
    pub hdr: Option<bool>,
    pub resolution: Option<ResolutionRequest>,
    pub fps_cap: Option<Option<u16>>,
    pub bitrate_mbps: Option<Option<u16>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    #[default]
    Connecting,
    Reconnecting,
    Live,
    Closed,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SessionTelemetryDto {
    pub width: u16,
    pub height: u16,
    pub target_fps: u16,
    pub codec: String,
    pub hdr: bool,
    pub fps: f64,
    pub video_bps: f64,
    pub net_rx_bytes_per_sec: f64,
    pub net_tx_bytes_per_sec: f64,
    pub rtt_ms: f64,
    pub rtt_p95_ms: f64,
    pub encode_ms: f64,
    pub decode_ms: f64,
    pub queue_ms: f64,
    pub e2e_ms: f64,
    pub jitter_ms: f64,
    pub lost_packets: u64,
    pub dropped_frames: u64,
    pub present_queue_depth: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorStateDto {
    pub shape: String,
    pub host_cursor_embedded: bool,
    pub custom_width: Option<u16>,
    pub custom_height: Option<u16>,
    pub hotspot_x: Option<u16>,
    pub hotspot_y: Option<u16>,
}

impl Default for CursorStateDto {
    fn default() -> Self {
        Self {
            shape: "arrow".to_owned(),
            host_cursor_embedded: false,
            custom_width: None,
            custom_height: None,
            hotspot_x: None,
            hotspot_y: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionStateDto {
    pub session_id: u64,
    pub title: String,
    pub address: String,
    pub status: SessionStatus,
    pub can_control: bool,
    pub host_os: HostOs,
    pub audio_muted: bool,
    pub mic_enabled: bool,
    pub remote_privacy: bool,
    pub static_rgb_enabled: bool,
    pub replay_preset_secs: u32,
    pub coherence_enabled: bool,
    pub active_display_id: Option<String>,
    pub host_displays: Vec<HostDisplayDescriptor>,
    pub bitrate_mbps: Option<u16>,
    pub frame_pacing: FramePacingMode,
    pub error: Option<String>,
}

struct SessionMeta {
    title: String,
    address: String,
    status: SessionStatus,
    can_control: bool,
    host_os: HostOs,
    active_display_id: Option<String>,
    host_displays: Vec<HostDisplayDescriptor>,
    cursor: CursorStateDto,
    telemetry: SessionTelemetryDto,
    sidecar: SidecarPhaseDto,
    error: Option<String>,
}

/// Thread-safe handle for one viewer session.
///
/// Video, rewind, and static-RGB mailboxes are lock-isolated from `meta` so 120/144/360 Hz
/// frame presentation never contends with UI settings, control commands, or telemetry reads.
pub struct ViewerSessionSlot {
    pub session_id: u64,
    meta: Mutex<SessionMeta>,
    audio_muted: AtomicBool,
    mic_enabled: AtomicBool,
    remote_privacy: AtomicBool,
    static_rgb_enabled: AtomicBool,
    host_cursor_embedded: AtomicBool,
    bitrate_mbps: AtomicU16,
    frame_pacing: AtomicU8,
    closed: AtomicBool,
    video_mailbox: VideoMailbox,
    rewind_mailbox: VideoMailbox,
    static_overlay: StaticOverlayMailbox,
    replay: Arc<ReplayController>,
    coherence: CoherenceSessionState,
    next_transfer_id: AtomicU64,
    active_transfers: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    events: Arc<EventBus>,
}

impl ViewerSessionSlot {
    pub fn new(session_id: u64, params: &ConnectParams, events: Arc<EventBus>) -> Self {
        let host_os = params
            .host_os
            .as_deref()
            .map(HostOs::parse)
            .unwrap_or(HostOs::Unknown);
        let title = params
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| params.address.clone());
        Self {
            session_id,
            meta: Mutex::new(SessionMeta {
                title,
                address: params.address.clone(),
                status: SessionStatus::Connecting,
                can_control: true,
                host_os,
                active_display_id: None,
                host_displays: Vec::new(),
                cursor: CursorStateDto::default(),
                telemetry: SessionTelemetryDto::default(),
                sidecar: SidecarPhaseDto::Inactive,
                error: None,
            }),
            audio_muted: AtomicBool::new(false),
            mic_enabled: AtomicBool::new(false),
            remote_privacy: AtomicBool::new(false),
            static_rgb_enabled: AtomicBool::new(true),
            host_cursor_embedded: AtomicBool::new(false),
            bitrate_mbps: AtomicU16::new(params.bitrate_mbps.unwrap_or(0)),
            frame_pacing: AtomicU8::new(params.frame_pacing.as_u8()),
            closed: AtomicBool::new(false),
            video_mailbox: VideoMailbox::new(),
            rewind_mailbox: VideoMailbox::new(),
            static_overlay: StaticOverlayMailbox::new(),
            replay: Arc::new(ReplayController::default()),
            coherence: CoherenceSessionState::new(host_os),
            next_transfer_id: AtomicU64::new(1),
            active_transfers: Mutex::new(HashMap::new()),
            events,
        }
    }

    pub fn state_dto(&self) -> SessionStateDto {
        let meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
        let bitrate = self.bitrate_mbps.load(Ordering::Acquire);
        SessionStateDto {
            session_id: self.session_id,
            title: meta.title.clone(),
            address: meta.address.clone(),
            status: meta.status,
            can_control: meta.can_control,
            host_os: meta.host_os,
            audio_muted: self.audio_muted.load(Ordering::Acquire),
            mic_enabled: self.mic_enabled.load(Ordering::Acquire),
            remote_privacy: self.remote_privacy.load(Ordering::Acquire),
            static_rgb_enabled: self.static_rgb_enabled.load(Ordering::Acquire),
            replay_preset_secs: self.replay.preset_secs(),
            coherence_enabled: self.coherence.is_enabled(),
            active_display_id: meta.active_display_id.clone(),
            host_displays: meta.host_displays.clone(),
            bitrate_mbps: (bitrate > 0).then_some(bitrate),
            frame_pacing: FramePacingMode::from_u8(self.frame_pacing.load(Ordering::Acquire)),
            error: meta.error.clone(),
        }
    }

    pub fn emit_state(&self) {
        let dto = self.state_dto();
        self.events
            .emit_json(EngineEventKind::SessionStateChanged, self.session_id, &dto);
    }

    pub fn telemetry_dto(&self) -> SessionTelemetryDto {
        self.meta
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .telemetry
            .clone()
    }

    pub fn cursor_dto(&self) -> CursorStateDto {
        let mut dto = self
            .meta
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cursor
            .clone();
        dto.host_cursor_embedded = self.host_cursor_embedded.load(Ordering::Acquire);
        dto
    }

    /// Publishes a live video frame into the lock-isolated mailbox and fires the direct
    /// high-frequency `video_wake_callback` (0 heap allocations, no EventQueue lock).
    pub fn publish_video_frame(&self, frame: VideoFrameSnapshot) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.video_mailbox.publish(frame);
        self.events
            .notify_video_frame(self.session_id, FrameSource::Live as u32);
    }

    /// Publishes a rewind frame into the rewind mailbox and fires `video_wake_callback`.
    pub fn publish_rewind_frame(&self, frame: VideoFrameSnapshot) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.rewind_mailbox.publish(frame);
        self.events
            .notify_video_frame(self.session_id, FrameSource::Rewind as u32);
    }

    pub fn acquire_video_frame(&self, last_seen_seq: u64) -> Option<VideoFrameSnapshot> {
        self.video_mailbox.acquire_if_newer(last_seen_seq)
    }

    pub fn acquire_rewind_frame(&self, last_seen_seq: u64) -> Option<VideoFrameSnapshot> {
        self.rewind_mailbox.acquire_if_newer(last_seen_seq)
    }

    pub fn publish_static_overlay(&self, overlay: StaticOverlaySnapshot) {
        if !self.static_rgb_enabled.load(Ordering::Acquire) {
            return;
        }
        let generation = overlay.generation;
        self.static_overlay.publish(overlay);
        self.events.emit_json(
            EngineEventKind::SessionStaticOverlay,
            self.session_id,
            &serde_json::json!({ "active": true, "generation": generation }),
        );
    }

    pub fn clear_static_overlay(&self) {
        if self.static_overlay.clear() {
            self.events.emit_json(
                EngineEventKind::SessionStaticOverlay,
                self.session_id,
                &serde_json::json!({ "active": false, "generation": 0 }),
            );
        }
    }

    pub fn acquire_static_overlay(
        &self,
        last_seen_gen: u64,
    ) -> (bool, bool, Option<StaticOverlaySnapshot>) {
        self.static_overlay.acquire(last_seen_gen)
    }

    pub fn send_input(&self, input: Input) -> Result<()> {
        ensure!(!self.closed.load(Ordering::Acquire), "Session is closed.");
        match input {
            Input::Key { code, .. } => {
                ensure!((1..=254).contains(&code), "Key VK code must be in 1..=254.");
            }
            Input::Gamepad(g) => {
                ensure!(g.slot <= 3, "Gamepad slot must be in 0..=3.");
            }
            _ => {}
        }
        // Clear static overlay immediately on local interaction to prevent ghosting.
        if !matches!(input, Input::Move(_)) {
            self.clear_static_overlay();
        }
        Ok(())
    }

    pub fn send_text_input(&self, utf8_text: &str) -> Result<()> {
        ensure!(!self.closed.load(Ordering::Acquire), "Session is closed.");
        ensure!(
            utf8_text.len() <= MAX_CLIPBOARD_TEXT_BYTES,
            "Text input exceeds maximum allowed size."
        );
        if !utf8_text.is_empty() {
            self.clear_static_overlay();
        }
        Ok(())
    }

    pub fn set_host_cursor_embedded(&self, embedded: bool) {
        self.host_cursor_embedded.store(embedded, Ordering::Release);
    }

    pub fn set_audio_muted(&self, muted: bool) {
        self.audio_muted.store(muted, Ordering::Release);
        self.emit_state();
    }

    pub fn set_mic_enabled(&self, enabled: bool) {
        self.mic_enabled.store(enabled, Ordering::Release);
        self.events.emit_json(
            EngineEventKind::SessionMicStatusChanged,
            self.session_id,
            &serde_json::json!({ "enabled": enabled, "error": serde_json::Value::Null }),
        );
        self.emit_state();
    }

    pub fn set_remote_privacy(&self, enabled: bool) {
        self.remote_privacy.store(enabled, Ordering::Release);
        self.events.emit_json(
            EngineEventKind::SessionPrivacyChanged,
            self.session_id,
            &serde_json::json!({ "enabled": enabled }),
        );
        self.emit_state();
    }

    pub fn set_bitrate(&self, bitrate_mbps: u16) {
        let normalized = if bitrate_mbps == 0 {
            0
        } else {
            bitrate_mbps.clamp(5, 150)
        };
        self.bitrate_mbps.store(normalized, Ordering::Release);
        self.emit_state();
    }

    pub fn set_frame_pacing(&self, pacing: FramePacingMode) {
        self.frame_pacing.store(pacing.as_u8(), Ordering::Release);
        self.emit_state();
    }

    pub fn apply_quality_patch(&self, patch: StreamQualityPatch) {
        if let Some(bitrate) = patch.bitrate_mbps {
            self.set_bitrate(bitrate.unwrap_or(0));
            return;
        }
        self.emit_state();
    }

    pub fn switch_display(&self, display_id: &str) -> Result<()> {
        let trimmed = display_id.trim();
        ensure!(!trimmed.is_empty(), "Display ID must not be empty.");
        {
            let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
            meta.active_display_id = Some(trimmed.to_owned());
        }
        self.emit_state();
        Ok(())
    }

    pub fn set_static_rgb_enabled(&self, enabled: bool) {
        self.static_rgb_enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.clear_static_overlay();
        }
        self.emit_state();
    }

    pub fn send_clipboard_text(&self, text: &str) -> Result<()> {
        ensure!(!self.closed.load(Ordering::Acquire), "Session is closed.");
        ensure!(
            text.len() <= MAX_CLIPBOARD_TEXT_BYTES,
            "Clipboard text exceeds maximum limit."
        );
        Ok(())
    }

    pub fn send_clipboard_image(&self, format: ClipboardImageFormat, bytes: &[u8]) -> Result<()> {
        ensure!(!self.closed.load(Ordering::Acquire), "Session is closed.");
        ensure!(!bytes.is_empty(), "Clipboard image payload is empty.");
        ensure!(
            bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES,
            "Clipboard image exceeds maximum limit."
        );
        let _ = format;
        Ok(())
    }

    pub fn send_files(
        &self,
        paths: &[String],
        coherence_window_id: u64,
        drop_point: Option<(f32, f32)>,
        is_clipboard: bool,
    ) -> Result<u64> {
        ensure!(!self.closed.load(Ordering::Acquire), "Session is closed.");
        ensure!(!paths.is_empty(), "File transfer path list is empty.");
        ensure!(
            paths.len() <= MAX_DROP_FILES_COUNT,
            "Too many files in transfer batch (max {MAX_DROP_FILES_COUNT})."
        );
        if let Some((x, y)) = drop_point {
            ensure!(
                x.is_finite() && y.is_finite() && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
                "Drop point coordinates must be finite and within [0.0, 1.0]."
            );
        }
        for raw in paths {
            let p = Path::new(raw);
            let file_name = p
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("Invalid file path: {raw}"))?;
            sanitize_relative_path(file_name)
                .with_context(|| format!("Unsafe file name in path: {raw}"))?;
        }
        let transfer_id = self.next_transfer_id.fetch_add(1, Ordering::Relaxed);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_transfers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(transfer_id, cancel_flag);
        let _ = (coherence_window_id, is_clipboard);
        Ok(transfer_id)
    }

    pub fn cancel_transfer(&self, transfer_id: u64) -> Result<()> {
        let removed = self
            .active_transfers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&transfer_id);
        let Some(flag) = removed else {
            bail!("Transfer {transfer_id} not found.");
        };
        flag.store(true, Ordering::Release);
        self.events.emit_json(
            EngineEventKind::SessionTransferFinished,
            self.session_id,
            &serde_json::json!({
                "transfer_id": transfer_id,
                "cancelled": true,
                "error": false,
                "message": "Transfer cancelled.",
            }),
        );
        Ok(())
    }

    pub fn set_replay_preset(&self, preset_secs: u32) -> ReplayStatusDto {
        let status = self.replay.set_preset_secs(preset_secs);
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        self.emit_state();
        status
    }

    pub fn replay_status(&self) -> ReplayStatusDto {
        self.replay.status()
    }

    pub fn save_replay_clip_async(&self, output_dir: Option<PathBuf>, runtime: &Handle) {
        let replay = Arc::clone(&self.replay);
        let events = Arc::clone(&self.events);
        let session_id = self.session_id;
        runtime.spawn_blocking(move || {
            match replay.save_clip_to_dir(output_dir.as_deref()) {
                Ok(saved) => {
                    events.emit_json(EngineEventKind::ReplayClipSaved, session_id, &saved);
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::ReplayClipSaveFailed,
                        session_id,
                        &serde_json::json!({ "error": err.to_string() }),
                    );
                }
            }
        });
    }

    pub fn rewind_enter(&self) -> Result<ReplayStatusDto> {
        let status = self.replay.enter_rewind()?;
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        Ok(status)
    }

    pub fn rewind_exit(&self) -> ReplayStatusDto {
        self.rewind_mailbox.clear();
        let status = self.replay.exit_rewind();
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        status
    }

    pub fn rewind_seek(&self, position_us: u64) -> Result<ReplayStatusDto> {
        let status = self.replay.seek_rewind(position_us)?;
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        Ok(status)
    }

    pub fn rewind_set_playing(&self, playing: bool) -> Result<ReplayStatusDto> {
        let status = self.replay.set_rewind_playing(playing)?;
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        Ok(status)
    }

    pub fn coherence_set_enabled(&self, enabled: bool) -> CoherenceSnapshotDto {
        let snap = self.coherence.set_enabled(enabled);
        self.events.emit_json(
            EngineEventKind::CoherenceModeChanged,
            self.session_id,
            &serde_json::json!({ "enabled": enabled }),
        );
        self.emit_state();
        snap
    }

    pub fn coherence_snapshot(&self) -> CoherenceSnapshotDto {
        self.coherence.snapshot()
    }

    pub fn coherence_list_apps(&self) {
        let apps = self.coherence.snapshot().apps;
        self.events.emit_json(
            EngineEventKind::CoherenceAppsListUpdated,
            self.session_id,
            &apps,
        );
    }

    pub fn coherence_send_command(&self, cmd: CoherenceViewerCommand) -> Result<()> {
        self.coherence.validate_command(&cmd)?;
        if let CoherenceViewerCommand::SetMode { enabled } = cmd {
            self.coherence_set_enabled(enabled);
        }
        Ok(())
    }

    pub fn sidecar_request(&self, spec: SidecarDisplaySpec) -> Result<SidecarPhaseDto> {
        spec.validate()?;
        let phase = SidecarPhaseDto::Requesting { spec };
        {
            let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
            meta.sidecar = phase.clone();
        }
        self.events.emit_json(
            EngineEventKind::SidecarStateChanged,
            self.session_id,
            &phase,
        );
        Ok(phase)
    }

    pub fn sidecar_stop(&self) -> SidecarPhaseDto {
        let phase = SidecarPhaseDto::Inactive;
        {
            let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
            meta.sidecar = phase.clone();
        }
        self.events.emit_json(
            EngineEventKind::SidecarStateChanged,
            self.session_id,
            &phase,
        );
        phase
    }

    pub fn sidecar_state(&self) -> SidecarPhaseDto {
        self.meta
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sidecar
            .clone()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.video_mailbox.clear();
        self.rewind_mailbox.clear();
        self.static_overlay.clear();
        let _ = self.replay.set_preset_secs(0);
        let _ = self.coherence.set_enabled(false);
        {
            let mut transfers = self
                .active_transfers
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for flag in transfers.values() {
                flag.store(true, Ordering::Release);
            }
            transfers.clear();
        }
        {
            let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
            meta.status = SessionStatus::Closed;
            meta.sidecar = SidecarPhaseDto::Inactive;
        }
        self.emit_state();
    }
}

pub struct SessionManager {
    next_id: AtomicU64,
    sessions: RwLock<HashMap<u64, Arc<ViewerSessionSlot>>>,
    events: Arc<EventBus>,
}

impl SessionManager {
    pub fn new(events: Arc<EventBus>) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: RwLock::new(HashMap::new()),
            events,
        }
    }

    pub fn open(&self, params: ConnectParams) -> Result<u64> {
        let addr_trimmed = params.address.trim();
        let has_direct = addr_trimmed.parse::<SocketAddrV4>().is_ok();
        let has_relay = params.relay_fallback.is_some();
        ensure!(
            has_direct || has_relay,
            "Invalid host address `{}` (expected IPv4:port or relay_fallback).",
            params.address
        );
        Pairing::parse(params.pairing_code.trim()).context("Invalid pairing code.")?;

        let session_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(ViewerSessionSlot::new(
            session_id,
            &params,
            Arc::clone(&self.events),
        ));
        self.sessions
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id, Arc::clone(&slot));
        slot.emit_state();
        Ok(session_id)
    }

    pub fn get(&self, session_id: u64) -> Result<Arc<ViewerSessionSlot>> {
        self.sessions
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(&session_id)
            .cloned()
            .ok_or_else(|| anyhow!("Session {session_id} not found."))
    }

    pub fn close(&self, session_id: u64) -> Result<()> {
        let removed = self
            .sessions
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&session_id);
        let Some(slot) = removed else {
            bail!("Session {session_id} not found.");
        };
        slot.close();
        Ok(())
    }

    pub fn reconnect(&self, session_id: u64) -> Result<()> {
        let slot = self.get(session_id)?;
        {
            let mut meta = slot.meta.lock().unwrap_or_else(|p| p.into_inner());
            meta.status = SessionStatus::Reconnecting;
            meta.error = None;
        }
        slot.emit_state();
        Ok(())
    }

    pub fn list(&self) -> Vec<SessionStateDto> {
        let mut out: Vec<SessionStateDto> = self
            .sessions
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .map(|s| s.state_dto())
            .collect();
        out.sort_by_key(|s| s.session_id);
        out
    }

    pub fn close_all(&self) {
        let drained: Vec<Arc<ViewerSessionSlot>> = self
            .sessions
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
            .map(|(_, v)| v)
            .collect();
        for slot in drained {
            slot.close();
        }
    }
}

pub fn cursor_shape_name(shape: CursorShape) -> &'static str {
    match shape {
        CursorShape::Arrow => "arrow",
        CursorShape::IBeam => "ibeam",
        CursorShape::PointingHand => "pointing_hand",
        CursorShape::Crosshair => "crosshair",
        CursorShape::ResizeLeft => "resize_w",
        CursorShape::ResizeRight => "resize_e",
        CursorShape::ResizeLeftRight => "resize_ew",
        CursorShape::ResizeUp => "resize_n",
        CursorShape::ResizeDown => "resize_s",
        CursorShape::ResizeUpDown => "resize_ns",
        CursorShape::ResizeUpLeftDownRight => "resize_nwse",
        CursorShape::ResizeUpRightDownLeft => "resize_nesw",
        CursorShape::ResizeColumn => "resize_col",
        CursorShape::ResizeRow => "resize_row",
        CursorShape::IBeamVertical => "ibeam_vertical",
        CursorShape::OpenHand => "open_hand",
        CursorShape::ClosedHand => "closed_hand",
        CursorShape::OperationNotAllowed => "not_allowed",
        CursorShape::DragLink => "drag_link",
        CursorShape::DragCopy => "drag_copy",
        CursorShape::ContextualMenu => "context_menu",
        CursorShape::Hidden => "hidden",
    }
}

pub fn button_from_u8(raw: u8) -> Result<Button> {
    match raw {
        0 => Ok(Button::Left),
        1 => Ok(Button::Right),
        2 => Ok(Button::Middle),
        _ => bail!("Invalid mouse button: {raw}"),
    }
}

pub fn clipboard_image_format_from_u8(raw: u8) -> Result<ClipboardImageFormat> {
    match raw {
        0 => Ok(ClipboardImageFormat::Png),
        1 => Ok(ClipboardImageFormat::Jpeg),
        2 => Ok(ClipboardImageFormat::Webp),
        3 => Ok(ClipboardImageFormat::Gif),
        4 => Ok(ClipboardImageFormat::Bmp),
        5 => Ok(ClipboardImageFormat::Tiff),
        _ => bail!("Invalid clipboard image format: {raw}"),
    }
}

pub fn make_point(x: u16, y: u16) -> Point {
    Point { x, y }
}

pub fn make_gamepad(
    slot: u8,
    connected: bool,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
) -> GamepadState {
    GamepadState {
        slot,
        connected,
        buttons,
        left_trigger,
        right_trigger,
        left_x,
        left_y,
        right_x,
        right_y,
    }
}
