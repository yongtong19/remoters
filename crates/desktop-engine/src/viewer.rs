use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use remoters_core::{
    Button, CoherenceViewerCommand, GamepadState, HostDisplayDescriptor, Input, Point,
    kvm::{KvmControlMessage, SidecarDisplaySpec},
    network::Pairing,
    replay::ReplayDurationPreset,
    session::{
        ClipboardData, ClipboardImageFormat, CodecPreference, CursorShape, DisplayPreference,
        MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES, MAX_DROP_FILES_COUNT,
        StreamPreference, sanitize_relative_path,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{runtime::Handle, sync::Notify};

use crate::{
    coherence::{CoherenceSessionState, CoherenceSnapshotDto, HostOs},
    events::{EngineEventKind, EventBus},
    kvm_sidecar::SidecarPhaseDto,
    replay::{ReplayController, ReplayStatusDto},
    replay_dvr::RewindController,
    settings::{CodecPref, FramePacingMode},
    static_overlay::EngineStaticOverlayState,
    video::{
        EngineGpuContext, FrameSource, StaticOverlayMailbox, StaticOverlaySnapshot,
        VideoFrameSnapshot, VideoMailbox,
    },
    viewer_session::{
        Connection, DirectFrameSink, Event as SessionEvent, FramePacingMode as SessionPacingMode,
        RelayFallbackContext,
    },
};

fn plan_text_input_keys(utf8_text: &str) -> Option<Vec<Input>> {
    if crate::mcp::input::should_use_clipboard_paste(utf8_text) {
        return None;
    }
    let mut keys = Vec::with_capacity(utf8_text.len() * 2);
    for ch in utf8_text.chars() {
        let (code, shift) = crate::mcp::input::ascii_char_to_vk(ch)?;
        if shift {
            keys.push(Input::Key {
                code: crate::mcp::input::VK_SHIFT,
                down: true,
            });
        }
        keys.push(Input::Key { code, down: true });
        keys.push(Input::Key { code, down: false });
        if shift {
            keys.push(Input::Key {
                code: crate::mcp::input::VK_SHIFT,
                down: false,
            });
        }
    }
    Some(keys)
}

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
    pub encode_p95_ms: f64,
    pub decode_ms: f64,
    pub decode_p95_ms: f64,
    pub queue_ms: f64,
    pub queue_p95_ms: f64,
    pub e2e_ms: f64,
    pub e2e_p95_ms: f64,
    pub jitter_ms: f64,
    pub lost_packets: u64,
    pub dropped_frames: u64,
    pub present_interval_p95_ms: f64,
    pub present_interval_max_ms: f64,
    pub present_stutters: u64,
    pub mailbox_overwrites: u64,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_rgba_base64: Option<String>,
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
            custom_rgba_base64: None,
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
    params: ConnectParams,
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

/// Thread-safe handle for one live viewer session.
///
struct RewindWakeForwarder {
    stop: Arc<AtomicBool>,
    wake: Arc<Notify>,
    handle: tokio::task::JoinHandle<()>,
}

impl RewindWakeForwarder {
    fn stop(self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify_one();
        self.handle.abort();
    }
}

/// Video, rewind, and static-RGB mailboxes are lock-isolated from `meta` and `connection`
/// so 120/144/360 Hz frame presentation never contends with UI settings or network control.
pub struct ViewerSessionSlot {
    pub session_id: u64,
    meta: Mutex<SessionMeta>,
    connection: Mutex<Option<Connection>>,
    rewind_ctrl: Mutex<Option<RewindController>>,
    rewind_wake_task: Mutex<Option<RewindWakeForwarder>>,
    started_at: Instant,
    last_rewind_status_emit_ms: AtomicU64,
    static_state: Mutex<EngineStaticOverlayState>,
    frame_seq_counter: AtomicU64,
    rewind_seq_counter: AtomicU64,
    hdr_active: AtomicBool,
    audio_muted: AtomicBool,
    mic_enabled: AtomicBool,
    remote_privacy: AtomicBool,
    static_rgb_enabled: AtomicBool,
    host_cursor_embedded: AtomicBool,
    bitrate_mbps: AtomicU16,
    frame_pacing: AtomicU8,
    closed: AtomicBool,
    mailbox_overwrites: AtomicU64,
    video_mailbox: VideoMailbox,
    rewind_mailbox: VideoMailbox,
    static_overlay: StaticOverlayMailbox,
    replay: Arc<ReplayController>,
    coherence: CoherenceSessionState,
    next_transfer_id: AtomicU64,
    active_transfers: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    gpu: Arc<EngineGpuContext>,
    events: Arc<EventBus>,
    runtime: Handle,
}

impl ViewerSessionSlot {
    pub fn new(
        session_id: u64,
        params: &ConnectParams,
        events: Arc<EventBus>,
        gpu: Arc<EngineGpuContext>,
        runtime: Handle,
    ) -> Self {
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
                params: params.clone(),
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
            connection: Mutex::new(None),
            rewind_ctrl: Mutex::new(None),
            rewind_wake_task: Mutex::new(None),
            started_at: Instant::now(),
            last_rewind_status_emit_ms: AtomicU64::new(0),
            static_state: Mutex::new(EngineStaticOverlayState::new()),
            frame_seq_counter: AtomicU64::new(0),
            rewind_seq_counter: AtomicU64::new(0),
            hdr_active: AtomicBool::new(params.hdr),
            audio_muted: AtomicBool::new(false),
            mic_enabled: AtomicBool::new(false),
            remote_privacy: AtomicBool::new(false),
            static_rgb_enabled: AtomicBool::new(true),
            host_cursor_embedded: AtomicBool::new(false),
            bitrate_mbps: AtomicU16::new(params.bitrate_mbps.unwrap_or(0)),
            frame_pacing: AtomicU8::new(params.frame_pacing.as_u8()),
            closed: AtomicBool::new(false),
            mailbox_overwrites: AtomicU64::new(0),
            video_mailbox: VideoMailbox::new(),
            rewind_mailbox: VideoMailbox::new(),
            static_overlay: StaticOverlayMailbox::new(),
            replay: Arc::new(ReplayController::default()),
            coherence: CoherenceSessionState::new(host_os),
            next_transfer_id: AtomicU64::new(1),
            active_transfers: Mutex::new(HashMap::new()),
            gpu,
            events,
            runtime,
        }
    }

    pub fn start_live_connection(self: &Arc<Self>) -> Result<()> {
        let params = self
            .meta
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .params
            .clone();
        let addr = params
            .address
            .trim()
            .parse::<SocketAddrV4>()
            .unwrap_or_else(|_| SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
        let pairing =
            Pairing::parse(params.pairing_code.trim()).context("Invalid pairing code.")?;
        let pref = build_stream_preference(&params);
        let relay = params.relay_fallback.map(|r| RelayFallbackContext {
            server_url: r.server_url,
            token: r.token,
            device_id: r.device_id,
            iroh_endpoint_id: r.iroh_endpoint_id,
            iroh_relay_url: r.iroh_relay_url,
            iroh_direct_addrs: r.iroh_direct_addrs,
        });

        let wake = Arc::new(Notify::new());
        let weak_for_video = Arc::downgrade(self);
        let direct_sink: DirectFrameSink = Arc::new(move |frame, encoded_bytes, ts_us| {
            if let Some(slot) = weak_for_video.upgrade() {
                slot.on_decoded_platform_frame(frame, encoded_bytes, ts_us);
            }
        });

        #[cfg(target_os = "windows")]
        let device = self.gpu.ensure_d3d11_device()?;

        let conn = Connection::start_with_direct_sink(
            addr,
            pairing,
            pref,
            relay,
            Arc::clone(&wake),
            Some(direct_sink),
            #[cfg(target_os = "windows")]
            device,
        )?;
        conn.set_audio_muted(self.audio_muted.load(Ordering::Acquire));
        conn.set_frame_pacing(to_session_pacing(FramePacingMode::from_u8(
            self.frame_pacing.load(Ordering::Acquire),
        )));

        *self.connection.lock().unwrap_or_else(|p| p.into_inner()) = Some(conn);

        // Spawn lightweight async event-pump waking on `wake` (0 busy polling).
        let weak_slot = Arc::downgrade(self);
        self.runtime.spawn(async move {
            loop {
                wake.notified().await;
                let Some(slot) = weak_slot.upgrade() else {
                    break;
                };
                if slot.closed.load(Ordering::Acquire) {
                    break;
                }
                if !slot.drain_connection_events() {
                    break;
                }
            }
        });
        Ok(())
    }

    fn on_decoded_platform_frame(
        &self,
        frame: crate::platform::VideoFrame,
        encoded_bytes: usize,
        timestamp_us: u64,
    ) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let seq = self.frame_seq_counter.fetch_add(1, Ordering::AcqRel) + 1;
        let is_hdr = self.hdr_active.load(Ordering::Acquire);
        if let Some(snap) = VideoFrameSnapshot::from_platform_frame(
            self.session_id,
            seq,
            FrameSource::Live,
            timestamp_us,
            is_hdr,
            &frame,
        ) {
            self.publish_video_frame(snap);
        }
        // Automatically clear static RGB overlay on motion / resolution change (0 bytes resident).
        let cleared = self
            .static_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .on_video_frame(
                seq,
                frame.width,
                frame.height,
                encoded_bytes,
                Instant::now(),
            );
        if cleared {
            self.clear_static_overlay();
        }
    }

    fn drain_connection_events(&self) -> bool {
        let drained: Vec<SessionEvent> = {
            let guard = self.connection.lock().unwrap_or_else(|p| p.into_inner());
            let Some(conn) = guard.as_ref() else {
                return false;
            };
            let mut out = Vec::new();
            while let Ok(ev) = conn.events.try_recv() {
                out.push(ev);
            }
            out
        };

        let mut alive = true;
        for ev in drained {
            match ev {
                SessionEvent::Ready(can_control) => {
                    {
                        let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
                        meta.status = SessionStatus::Live;
                        meta.can_control = can_control;
                        meta.error = None;
                    }
                    self.emit_state();
                }
                SessionEvent::Cursor(update) => {
                    let dto = CursorStateDto {
                        shape: cursor_shape_name(update.shape).to_owned(),
                        host_cursor_embedded: self.host_cursor_embedded.load(Ordering::Acquire),
                        custom_width: update.custom.as_ref().map(|i| i.width),
                        custom_height: update.custom.as_ref().map(|i| i.height),
                        hotspot_x: update.custom.as_ref().map(|i| i.hotspot_x),
                        hotspot_y: update.custom.as_ref().map(|i| i.hotspot_y),
                        custom_rgba_base64: update.custom.as_ref().map(|i| encode_base64(&i.rgba)),
                    };
                    self.meta.lock().unwrap_or_else(|p| p.into_inner()).cursor = dto.clone();
                    self.events.emit_json(
                        EngineEventKind::SessionCursorUpdated,
                        self.session_id,
                        &dto,
                    );
                }
                SessionEvent::StaticFrame(batch) => {
                    if self.static_rgb_enabled.load(Ordering::Acquire) {
                        let cur_seq = self.frame_seq_counter.load(Ordering::Acquire);
                        let applied = self
                            .static_state
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .apply_batch(self.session_id, &batch, cur_seq);
                        if let Ok(Some(snap)) = applied {
                            self.publish_static_overlay(snap);
                        }
                    }
                }
                SessionEvent::Clipboard(data) => match data {
                    ClipboardData::Text(text) => {
                        self.events.emit_json(
                            EngineEventKind::SessionClipboardReceived,
                            self.session_id,
                            &serde_json::json!({ "kind": "text", "text": text }),
                        );
                    }
                    ClipboardData::Image { format, bytes } => {
                        let payload = clipboard_image_event_payload(format, &bytes);
                        self.events.emit_json(
                            EngineEventKind::SessionClipboardReceived,
                            self.session_id,
                            &payload,
                        );
                    }
                },
                SessionEvent::ClipboardFiles(paths) => {
                    let list: Vec<String> = paths
                        .into_iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    self.events.emit_json(
                        EngineEventKind::SessionClipboardFiles,
                        self.session_id,
                        &list,
                    );
                }
                SessionEvent::HostDisplays {
                    displays,
                    active_id,
                } => {
                    {
                        let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
                        meta.host_displays = displays.clone();
                        meta.active_display_id = Some(active_id.clone());
                    }
                    self.events.emit_json(
                        EngineEventKind::SessionHostDisplays,
                        self.session_id,
                        &serde_json::json!({ "displays": displays, "active_id": active_id }),
                    );
                }
                SessionEvent::Kvm(msg) => {
                    if let KvmControlMessage::SidecarAck {
                        ok,
                        display_id,
                        message,
                    } = msg
                    {
                        let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
                        if let SidecarPhaseDto::Requesting { spec } = meta.sidecar.clone() {
                            meta.sidecar = if ok {
                                SidecarPhaseDto::Active {
                                    display_id: display_id.unwrap_or_else(|| "virtual".to_owned()),
                                    spec,
                                }
                            } else {
                                SidecarPhaseDto::Rejected {
                                    reason: message
                                        .unwrap_or_else(|| "Host rejected Sidecar.".to_owned()),
                                }
                            };
                            self.events.emit_json(
                                EngineEventKind::SidecarStateChanged,
                                self.session_id,
                                &meta.sidecar,
                            );
                        }
                    }
                }
                SessionEvent::MicStatus { enabled, error } => {
                    self.mic_enabled.store(enabled, Ordering::Release);
                    self.events.emit_json(
                        EngineEventKind::SessionMicStatusChanged,
                        self.session_id,
                        &serde_json::json!({
                            "enabled": enabled,
                            "error": error.map(|e| format!("{e:?}")),
                        }),
                    );
                }
                SessionEvent::Coherence(ev) => {
                    let is_apps = matches!(ev, remoters_core::CoherenceHostEvent::AppsList { .. });
                    let snap = self.coherence.apply_host_event(ev);
                    if is_apps {
                        self.events.emit_json(
                            EngineEventKind::CoherenceAppsListUpdated,
                            self.session_id,
                            &snap.apps,
                        );
                    } else {
                        self.events.emit_json(
                            EngineEventKind::CoherenceWindowsUpdated,
                            self.session_id,
                            &snap,
                        );
                    }
                }
                SessionEvent::Transfer {
                    message,
                    error,
                    active,
                } => {
                    self.events.emit_json(
                        EngineEventKind::SessionTransferProgress,
                        self.session_id,
                        &serde_json::json!({
                            "message": message,
                            "error": error,
                            "active": active,
                        }),
                    );
                }
                SessionEvent::TransferProgress(p) => {
                    self.events.emit_json(
                        EngineEventKind::SessionTransferProgress,
                        self.session_id,
                        &serde_json::json!({
                            "transfer_id": p.transfer_id,
                            "file_name": p.file_name,
                            "file_index": p.file_index,
                            "total_files": p.total_files,
                            "bytes_sent": p.bytes_sent,
                            "total_bytes": p.total_bytes,
                            "speed_bytes_per_sec": p.speed_bytes_per_sec,
                            "percent": p.percent(),
                            "is_clipboard": p.is_clipboard,
                        }),
                    );
                }
                SessionEvent::TransferFinished {
                    transfer_id,
                    message,
                    error,
                } => {
                    self.active_transfers
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&transfer_id);
                    self.events.emit_json(
                        EngineEventKind::SessionTransferFinished,
                        self.session_id,
                        &serde_json::json!({
                            "transfer_id": transfer_id,
                            "message": message,
                            "error": error,
                        }),
                    );
                }
                SessionEvent::Closed(res) => {
                    alive = false;
                    {
                        let mut meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
                        meta.status = SessionStatus::Closed;
                        meta.error = res.err().map(|e| format!("{e:#}"));
                    }
                    self.emit_state();
                }
            }
        }
        alive
    }

    pub fn state_dto(&self) -> SessionStateDto {
        let meta = self.meta.lock().unwrap_or_else(|p| p.into_inner());
        let bitrate = self.bitrate_mbps.load(Ordering::Acquire);
        let replay_secs = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|c| c.replay_dvr().preset().as_secs())
            .unwrap_or_else(|| self.replay.preset_secs());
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
            replay_preset_secs: replay_secs,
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
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            let t = conn.telemetry();
            return SessionTelemetryDto {
                width: t.width,
                height: t.height,
                target_fps: t.target_fps,
                codec: t.codec.to_owned(),
                hdr: t.hdr,
                fps: t.fps,
                video_bps: t.video_bps,
                net_rx_bytes_per_sec: t.net_rx_bytes_per_sec,
                net_tx_bytes_per_sec: t.net_tx_bytes_per_sec,
                rtt_ms: t.rtt_ms,
                rtt_p95_ms: t.rtt_p95_ms,
                encode_ms: t.encode_ms,
                encode_p95_ms: t.encode_p95_ms,
                decode_ms: t.decode_ms,
                decode_p95_ms: t.decode_p95_ms,
                queue_ms: t.queue_ms,
                queue_p95_ms: t.queue_p95_ms,
                e2e_ms: t.e2e_ms,
                e2e_p95_ms: t.e2e_p95_ms,
                jitter_ms: t.jitter_ms,
                lost_packets: t.lost_packets,
                dropped_frames: t.total_dropped_frames(),
                present_interval_p95_ms: t.present_interval_p95_ms,
                present_interval_max_ms: t.present_interval_max_ms,
                present_stutters: t.present_stutters,
                mailbox_overwrites: self.mailbox_overwrites.load(Ordering::Relaxed),
                present_queue_depth: t.present_queue_depth,
            };
        }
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

    pub fn publish_video_frame(&self, frame: VideoFrameSnapshot) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let cap = match FramePacingMode::from_u8(self.frame_pacing.load(Ordering::Acquire)) {
            FramePacingMode::Balanced => 4,
            FramePacingMode::LowLatency => 1,
        };
        if self.video_mailbox.publish_with_capacity(frame, cap) {
            self.mailbox_overwrites.fetch_add(1, Ordering::Relaxed);
        }
        self.events
            .notify_video_frame(self.session_id, FrameSource::Live as u32);
    }

    pub fn publish_rewind_frame(&self, frame: VideoFrameSnapshot) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let _ = self.rewind_mailbox.publish(frame);
        self.events
            .notify_video_frame(self.session_id, FrameSource::Rewind as u32);
    }

    pub fn acquire_video_frame(&self, last_seen_seq: u64) -> Option<VideoFrameSnapshot> {
        match FramePacingMode::from_u8(self.frame_pacing.load(Ordering::Acquire)) {
            FramePacingMode::Balanced => self.video_mailbox.acquire_next_after(last_seen_seq),
            FramePacingMode::LowLatency => self.video_mailbox.acquire_if_newer(last_seen_seq),
        }
    }

    pub fn acquire_rewind_frame(&self, last_seen_seq: u64) -> Option<VideoFrameSnapshot> {
        // Also pull any freshly decoded frame from live RewindController if active.
        let mut should_emit_status = false;
        let maybe_frame = {
            let mut rguard = self.rewind_ctrl.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(ctrl) = rguard.as_mut() {
                let prev_playing = ctrl.playing;
                if ctrl.poll_output() {
                    let playing_changed = ctrl.playing != prev_playing;
                    let now_ms = self.started_at.elapsed().as_millis() as u64;
                    let prev_ms = self.last_rewind_status_emit_ms.load(Ordering::Relaxed);
                    if playing_changed || now_ms.saturating_sub(prev_ms) >= 100 {
                        self.last_rewind_status_emit_ms
                            .store(now_ms, Ordering::Relaxed);
                        should_emit_status = true;
                    }
                    let pos_us = ctrl.position_us;
                    ctrl.current_frame.as_ref().and_then(|f| {
                        let seq = self.rewind_seq_counter.fetch_add(1, Ordering::AcqRel) + 1;
                        VideoFrameSnapshot::from_platform_frame(
                            self.session_id,
                            seq,
                            FrameSource::Rewind,
                            pos_us,
                            self.hdr_active.load(Ordering::Acquire),
                            f,
                        )
                    })
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(snap) = maybe_frame {
            let _ = self.rewind_mailbox.publish(snap);
        }
        if should_emit_status {
            let status = self.replay_status();
            self.events.emit_json(
                EngineEventKind::ReplayStatusUpdated,
                self.session_id,
                &status,
            );
        }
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
        if !matches!(input, Input::Move(_)) {
            self.static_state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .note_local_input(Instant::now());
            self.clear_static_overlay();
        }
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            let _ = conn.input(input);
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
            self.static_state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .note_local_input(Instant::now());
            self.clear_static_overlay();
            let host_os = self.meta.lock().unwrap_or_else(|p| p.into_inner()).host_os;
            if let Some(conn) = self
                .connection
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
            {
                if let Some(keys) = plan_text_input_keys(utf8_text) {
                    for key in keys {
                        let _ = conn.input(key);
                    }
                } else {
                    let paste_mod = if host_os == HostOs::Macos {
                        crate::mcp::input::VK_COMMAND
                    } else {
                        crate::mcp::input::VK_CONTROL
                    };
                    conn.send_clipboard_and_paste(utf8_text.to_owned(), paste_mod, &self.runtime);
                }
            }
        }
        Ok(())
    }

    pub fn set_host_cursor_embedded(&self, embedded: bool) {
        self.host_cursor_embedded.store(embedded, Ordering::Release);
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.set_host_cursor_embedded(embedded);
        }
    }

    pub fn set_audio_muted(&self, muted: bool) {
        self.audio_muted.store(muted, Ordering::Release);
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.set_audio_muted(muted);
        }
        self.emit_state();
    }

    pub fn set_mic_enabled(&self, enabled: bool) {
        self.mic_enabled.store(enabled, Ordering::Release);
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.set_mic_enabled(enabled);
        }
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
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.set_bitrate_mbps((normalized > 0).then_some(normalized));
        }
        self.emit_state();
    }

    pub fn set_frame_pacing(&self, pacing: FramePacingMode) {
        self.frame_pacing.store(pacing.as_u8(), Ordering::Release);
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.set_frame_pacing(to_session_pacing(pacing));
        }
        self.emit_state();
    }

    pub fn apply_quality_patch(&self, patch: StreamQualityPatch) {
        if let Some(hdr) = patch.hdr {
            self.hdr_active.store(hdr, Ordering::Release);
        }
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
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.switch_display(trimmed.to_owned());
        }
        self.emit_state();
        Ok(())
    }

    pub fn set_static_rgb_enabled(&self, enabled: bool) {
        self.static_rgb_enabled.store(enabled, Ordering::Release);
        if !enabled {
            let _ = self
                .static_state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear_active();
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
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.send_clipboard(ClipboardData::Text(text.to_owned()));
        }
        Ok(())
    }

    pub fn send_clipboard_image(&self, format: ClipboardImageFormat, bytes: &[u8]) -> Result<()> {
        ensure!(!self.closed.load(Ordering::Acquire), "Session is closed.");
        ensure!(!bytes.is_empty(), "Clipboard image payload is empty.");
        ensure!(
            bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES,
            "Clipboard image exceeds maximum limit."
        );
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.send_clipboard(ClipboardData::Image {
                format,
                bytes: bytes.to_vec(),
            });
        }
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
                x.is_finite()
                    && y.is_finite()
                    && (0.0..=1.0).contains(&x)
                    && (0.0..=1.0).contains(&y),
                "Drop point coordinates must be finite and within [0.0, 1.0]."
            );
        }
        let mut entries = Vec::with_capacity(paths.len());
        for raw in paths {
            let p = Path::new(raw);
            let file_name = p
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("Invalid file path: {raw}"))?;
            sanitize_relative_path(file_name)
                .with_context(|| format!("Unsafe file name in path: {raw}"))?;
            entries.push((file_name.to_owned(), p.to_path_buf()));
        }
        let _ = coherence_window_id;
        let transfer_id = {
            let guard = self.connection.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(conn) = guard.as_ref() {
                if is_clipboard {
                    conn.send_clipboard_files(entries)
                } else {
                    conn.send_files(entries, drop_point)
                }
            } else {
                self.next_transfer_id.fetch_add(1, Ordering::Relaxed)
            }
        };
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_transfers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(transfer_id, cancel_flag);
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
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            let _ = conn.cancel_active_transfer();
        }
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
        let preset = ReplayDurationPreset::from_secs(preset_secs);
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.replay_dvr().set_preset(preset);
            if preset.is_enabled() {
                conn.request_keyframe();
            }
        }
        let status = self.replay.set_preset_secs(preset_secs);
        if !preset.is_enabled() {
            self.stop_rewind_wake_forwarder();
            *self.rewind_ctrl.lock().unwrap_or_else(|p| p.into_inner()) = None;
            self.rewind_mailbox.clear();
        }
        let live_status = self.replay_status();
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &live_status,
        );
        self.emit_state();
        let _ = status;
        live_status
    }

    pub fn replay_status(&self) -> ReplayStatusDto {
        let live_dvr = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|c| c.replay_dvr().status());
        let mut dto = self.replay.status();
        if let Some(st) = live_dvr {
            dto.enabled = st.preset.is_enabled();
            dto.preset_secs = st.preset.as_secs();
            dto.buffered_ms = st.buffered_ms;
            dto.gop_count = st.gop_count;
            dto.frame_count = st.frame_count;
            dto.total_bytes = st.total_bytes;
        }
        if let Some(ctrl) = self
            .rewind_ctrl
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            dto.rewind_active = true;
            dto.rewind_playing = ctrl.playing;
            dto.rewind_position_us = ctrl.position_us;
            dto.rewind_duration_us = ctrl.duration_us;
            dto.keyframe_fractions = ctrl.keyframe_fractions.clone();
        }
        dto
    }

    pub fn save_replay_clip_async(&self, output_dir: Option<PathBuf>, runtime: &Handle) {
        let live_dvr = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|c| Arc::clone(c.replay_dvr()));
        let fallback_replay = Arc::clone(&self.replay);
        let events = Arc::clone(&self.events);
        let session_id = self.session_id;
        runtime.spawn_blocking(move || {
            let result = if let Some(dvr) = live_dvr {
                let target_dir = output_dir.unwrap_or_else(crate::replay_dvr::default_replay_dir);
                let secs = dvr.preset().as_secs();
                dvr.save_last_seconds(secs, &target_dir).map(|saved| {
                    crate::replay::SavedReplayClipDto {
                        path: saved.path.to_string_lossy().into_owned(),
                        duration_secs: saved.duration_secs,
                        size_bytes: saved.size_bytes,
                        video_frames: saved.video_frames,
                        audio_packets: saved.audio_packets,
                    }
                })
            } else {
                fallback_replay.save_clip_to_dir(output_dir.as_deref())
            };
            match result {
                Ok(saved) => {
                    events.emit_json(EngineEventKind::ReplayClipSaved, session_id, &saved);
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::ReplayClipSaveFailed,
                        session_id,
                        &serde_json::json!({ "error": format!("{err:#}") }),
                    );
                }
            }
        });
    }

    fn spawn_rewind_wake_forwarder(&self, wake: Arc<Notify>) {
        self.stop_rewind_wake_forwarder();
        let stop = Arc::new(AtomicBool::new(false));
        let task_stop = Arc::clone(&stop);
        let task_wake = Arc::clone(&wake);
        let events = Arc::clone(&self.events);
        let session_id = self.session_id;
        let handle = self.runtime.spawn(async move {
            loop {
                if task_stop.load(Ordering::Acquire) {
                    break;
                }
                task_wake.notified().await;
                if task_stop.load(Ordering::Acquire) {
                    break;
                }
                events.notify_video_frame(session_id, FrameSource::Rewind as u32);
            }
        });
        *self
            .rewind_wake_task
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(RewindWakeForwarder { stop, wake, handle });
    }

    fn stop_rewind_wake_forwarder(&self) {
        if let Some(prev) = self
            .rewind_wake_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            prev.stop();
        }
    }

    pub fn rewind_enter(&self) -> Result<ReplayStatusDto> {
        let snapshot_and_fmt = {
            let guard = self.connection.lock().unwrap_or_else(|p| p.into_inner());
            guard.as_ref().and_then(|c| {
                let dvr = c.replay_dvr();
                let fmt = dvr.format()?;
                let snap = dvr.snapshot_all();
                (!snap.is_empty()).then_some((snap, fmt))
            })
        };
        if let Some((snap, fmt)) = snapshot_and_fmt {
            let wake = Arc::new(Notify::new());
            #[cfg(target_os = "windows")]
            let device = self.gpu.ensure_d3d11_device()?;
            let ctrl = RewindController::enter(
                snap,
                fmt,
                self.audio_muted.load(Ordering::Acquire),
                Arc::clone(&wake),
                #[cfg(target_os = "windows")]
                device,
            )?;
            *self.rewind_ctrl.lock().unwrap_or_else(|p| p.into_inner()) = Some(ctrl);
            self.spawn_rewind_wake_forwarder(wake);
            let status = self.replay_status();
            self.events.emit_json(
                EngineEventKind::ReplayStatusUpdated,
                self.session_id,
                &status,
            );
            return Ok(status);
        }
        let status = self.replay.enter_rewind()?;
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        Ok(status)
    }

    pub fn rewind_exit(&self) -> ReplayStatusDto {
        self.stop_rewind_wake_forwarder();
        *self.rewind_ctrl.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.rewind_mailbox.clear();
        let _ = self.replay.exit_rewind();
        let status = self.replay_status();
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        status
    }

    pub fn rewind_seek(&self, position_us: u64) -> Result<ReplayStatusDto> {
        let handled_live = {
            let mut guard = self.rewind_ctrl.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(ctrl) = guard.as_mut() {
                ctrl.seek_to_us(position_us);
                true
            } else {
                false
            }
        };
        if handled_live {
            let status = self.replay_status();
            self.events.emit_json(
                EngineEventKind::ReplayStatusUpdated,
                self.session_id,
                &status,
            );
            return Ok(status);
        }
        let status = self.replay.seek_rewind(position_us)?;
        self.events.emit_json(
            EngineEventKind::ReplayStatusUpdated,
            self.session_id,
            &status,
        );
        Ok(status)
    }

    pub fn rewind_set_playing(&self, playing: bool) -> Result<ReplayStatusDto> {
        let handled_live = {
            let mut guard = self.rewind_ctrl.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(ctrl) = guard.as_mut() {
                if ctrl.playing != playing {
                    ctrl.toggle_playing();
                }
                true
            } else {
                false
            }
        };
        if handled_live {
            let status = self.replay_status();
            self.events.emit_json(
                EngineEventKind::ReplayStatusUpdated,
                self.session_id,
                &status,
            );
            return Ok(status);
        }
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
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.send_coherence_command(CoherenceViewerCommand::SetMode { enabled });
            if enabled {
                conn.send_coherence_command(CoherenceViewerCommand::ListApps);
            }
        }
        self.events.emit_json(
            EngineEventKind::CoherenceModeChanged,
            self.session_id,
            &snap,
        );
        self.emit_state();
        snap
    }

    pub fn coherence_snapshot(&self) -> CoherenceSnapshotDto {
        self.coherence.snapshot()
    }

    pub fn coherence_list_apps(&self) {
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.send_coherence_command(CoherenceViewerCommand::ListApps);
        }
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
            return Ok(());
        }
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.send_coherence_command(cmd);
        }
        Ok(())
    }

    pub fn sidecar_request(&self, spec: SidecarDisplaySpec) -> Result<SidecarPhaseDto> {
        spec.validate()?;
        if let Some(conn) = self
            .connection
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            conn.send_kvm(KvmControlMessage::SidecarRequest(spec));
        }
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
        self.stop_rewind_wake_forwarder();
        *self.rewind_ctrl.lock().unwrap_or_else(|p| p.into_inner()) = None;
        *self.connection.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.video_mailbox.clear();
        self.rewind_mailbox.clear();
        let _ = self
            .static_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear_active();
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
    gpu: Arc<EngineGpuContext>,
    runtime: Handle,
}

impl SessionManager {
    pub fn new(events: Arc<EventBus>, gpu: Arc<EngineGpuContext>, runtime: Handle) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: RwLock::new(HashMap::new()),
            events,
            gpu,
            runtime,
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
            Arc::clone(&self.gpu),
            self.runtime.clone(),
        ));
        slot.start_live_connection()?;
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
        *slot.connection.lock().unwrap_or_else(|p| p.into_inner()) = None;
        {
            let mut meta = slot.meta.lock().unwrap_or_else(|p| p.into_inner());
            meta.status = SessionStatus::Reconnecting;
            meta.error = None;
        }
        slot.emit_state();
        slot.start_live_connection()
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

fn build_stream_preference(params: &ConnectParams) -> StreamPreference {
    let codec_preference = match params.codec_preference {
        CodecPref::Auto => CodecPreference::Auto,
        CodecPref::Av1 => CodecPreference::Av1,
        CodecPref::Hevc => CodecPreference::Hevc,
        CodecPref::H264 => CodecPreference::H264,
    };
    let display = match params.resolution.mode.trim().to_ascii_lowercase().as_str() {
        "custom" => params
            .resolution
            .width
            .zip(params.resolution.height)
            .map(|(w, h)| DisplayPreference {
                width: w,
                height: h,
                frames_per_second: params.fps_cap.unwrap_or(60),
            }),
        "native" | "host_default" => None,
        _ => crate::platform::display::local_display_preference().map(|mut p| {
            if let Some(cap) = params.fps_cap {
                p.frames_per_second = p.frames_per_second.min(cap);
            }
            p
        }),
    };
    StreamPreference {
        display,
        codec: codec_preference,
        max_fps: params.fps_cap,
        target_bitrate_mbps: params.bitrate_mbps,
        supported_codecs: crate::codec::viewer_supported_codec_mask(),
        hdr: params.hdr,
        input_only: false,
    }
}

fn to_session_pacing(mode: FramePacingMode) -> SessionPacingMode {
    match mode {
        FramePacingMode::LowLatency => SessionPacingMode::LowestLatency,
        FramePacingMode::Balanced => SessionPacingMode::Balanced,
    }
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn clipboard_image_event_payload(format: ClipboardImageFormat, bytes: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "kind": "image",
        "format": format as u8,
        "byte_len": bytes.len(),
        "data_b64": encode_base64(bytes),
    })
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

#[cfg(test)]
mod tests {
    use std::{
        ffi::c_void,
        sync::{
            Arc,
            atomic::{AtomicU32, AtomicU64, Ordering},
        },
        time::{Duration, Instant},
    };

    use tokio::sync::Notify;

    use super::*;

    #[test]
    fn live_rewind_seek_play_does_not_deadlock_and_forwards_video_wake() {
        struct WakeCapture {
            count: AtomicU64,
            last_sid: AtomicU64,
            last_source: AtomicU32,
        }

        unsafe extern "C" fn on_video_wake(sid: u64, source: u32, ctx: *mut c_void) {
            let cap = unsafe { &*(ctx.cast::<WakeCapture>()) };
            cap.last_sid.store(sid, Ordering::Relaxed);
            cap.last_source.store(source, Ordering::Relaxed);
            cap.count.fetch_add(1, Ordering::Release);
        }

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");

        let cap = Box::new(WakeCapture {
            count: AtomicU64::new(0),
            last_sid: AtomicU64::new(0),
            last_source: AtomicU32::new(0),
        });
        let events = Arc::new(EventBus::new(
            None,
            std::ptr::null_mut(),
            Some(on_video_wake),
            (&*cap as *const WakeCapture).cast_mut().cast(),
        ));
        let gpu = Arc::new(EngineGpuContext::new());
        let params = ConnectParams {
            address: "198.51.100.10:47821".to_owned(),
            pairing_code: "A".repeat(75),
            ..ConnectParams::default()
        };
        let slot =
            ViewerSessionSlot::new(77, &params, Arc::clone(&events), gpu, rt.handle().clone());

        // Attach a live RewindController fixture + wake forwarder.
        let wake = Arc::new(Notify::new());
        *slot.rewind_ctrl.lock().unwrap() = Some(RewindController::fixture(60, 5_000, false));
        slot.spawn_rewind_wake_forwarder(Arc::clone(&wake));

        // 1. Live rewind_seek and rewind_set_playing must NOT self-deadlock on rewind_ctrl.lock().
        let s1 = slot.rewind_seek(12_000_000).expect("live rewind seek");
        assert!(s1.rewind_active);
        assert_eq!(s1.rewind_position_us, 12_000_000);
        assert!(!s1.rewind_playing);

        let s2 = slot.rewind_set_playing(true).expect("live rewind play");
        assert!(s2.rewind_active);
        assert!(s2.rewind_playing);

        let s3 = slot.rewind_set_playing(false).expect("live rewind pause");
        assert!(s3.rewind_active);
        assert!(!s3.rewind_playing);

        // 2. Notifying the RewindController wake must trigger video_wake_callback with FrameSource::Rewind.
        wake.notify_one();
        let deadline = Instant::now() + Duration::from_secs(2);
        while cap.count.load(Ordering::Acquire) == 0 {
            assert!(
                Instant::now() < deadline,
                "rewind wake forwarder did not trigger video_wake_callback"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(cap.last_sid.load(Ordering::Relaxed), 77);
        assert_eq!(
            cap.last_source.load(Ordering::Relaxed),
            FrameSource::Rewind as u32
        );

        // 3. rewind_exit stops the forwarder cleanly and clears live rewind state.
        let exited = slot.rewind_exit();
        assert!(!exited.rewind_active);
        let count_after_exit = cap.count.load(Ordering::Acquire);
        wake.notify_one();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(cap.count.load(Ordering::Acquire), count_after_exit);

        events.silence_wake();
        rt.shutdown_timeout(Duration::from_secs(1));
    }

    fn make_cpu_snapshot(session_id: u64, seq: u64) -> VideoFrameSnapshot {
        use crate::video::{ColorSpace, VideoSurfacePayload};

        VideoFrameSnapshot {
            session_id,
            frame_seq: seq,
            width: 4,
            height: 4,
            frame_source: FrameSource::Live,
            color_space: ColorSpace::SdrSrgbBt709,
            pixel_format: 0,
            is_hdr: false,
            is_sdr_8bit: true,
            timestamp_us: seq * 8_333,
            payload: VideoSurfacePayload::CpuBgra8 {
                data: Arc::new(vec![0u8; 64]),
                stride: 16,
            },
        }
    }

    #[test]
    fn video_mailbox_tracks_unconsumed_overwrites_and_telemetry_json_fields() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let events = Arc::new(EventBus::new(
            None,
            std::ptr::null_mut(),
            None,
            std::ptr::null_mut(),
        ));
        let gpu = Arc::new(EngineGpuContext::new());
        let params = ConnectParams {
            address: "198.51.100.14:47821".to_owned(),
            pairing_code: "A".repeat(75),
            ..ConnectParams::default()
        };
        let slot =
            ViewerSessionSlot::new(88, &params, Arc::clone(&events), gpu, rt.handle().clone());

        // First publish is fresh (not an overwrite).
        slot.publish_video_frame(make_cpu_snapshot(88, 1));
        assert_eq!(slot.mailbox_overwrites.load(Ordering::Relaxed), 0);

        // Acquiring seq 1, then publishing seq 2 is clean (not an overwrite).
        let acquired = slot.acquire_video_frame(0).expect("seq 1");
        assert_eq!(acquired.frame_seq, 1);
        slot.publish_video_frame(make_cpu_snapshot(88, 2));
        assert_eq!(slot.mailbox_overwrites.load(Ordering::Relaxed), 0);

        // Publishing seq 3 before seq 2 was acquired overwrites an unconsumed frame.
        slot.publish_video_frame(make_cpu_snapshot(88, 3));
        assert_eq!(slot.mailbox_overwrites.load(Ordering::Relaxed), 1);
        let latest = slot.acquire_video_frame(1).expect("seq 3");
        assert_eq!(latest.frame_seq, 3);

        // Verify SessionTelemetryDto serializes precision probe fields to JSON.
        let dto = SessionTelemetryDto {
            encode_p95_ms: 3.2,
            decode_p95_ms: 2.1,
            queue_p95_ms: 0.9,
            e2e_p95_ms: 10.4,
            present_interval_p95_ms: 8.6,
            present_interval_max_ms: 15.1,
            present_stutters: 2,
            mailbox_overwrites: 1,
            ..SessionTelemetryDto::default()
        };
        let v = serde_json::to_value(&dto).expect("serialize telemetry dto");
        assert_eq!(v["encode_p95_ms"], 3.2);
        assert_eq!(v["decode_p95_ms"], 2.1);
        assert_eq!(v["queue_p95_ms"], 0.9);
        assert_eq!(v["e2e_p95_ms"], 10.4);
        assert_eq!(v["present_interval_p95_ms"], 8.6);
        assert_eq!(v["present_interval_max_ms"], 15.1);
        assert_eq!(v["present_stutters"], 2);
        assert_eq!(v["mailbox_overwrites"], 1);

        events.silence_wake();
        rt.shutdown_timeout(Duration::from_secs(1));
    }

    #[test]
    fn video_mailbox_balanced_fifo_preserves_burst_order_without_overwrites() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let events = Arc::new(EventBus::new(
            None,
            std::ptr::null_mut(),
            None,
            std::ptr::null_mut(),
        ));
        let gpu = Arc::new(EngineGpuContext::new());
        let params = ConnectParams {
            address: "198.51.100.14:47821".to_owned(),
            pairing_code: "A".repeat(75),
            frame_pacing: FramePacingMode::Balanced,
            ..ConnectParams::default()
        };
        let slot =
            ViewerSessionSlot::new(89, &params, Arc::clone(&events), gpu, rt.handle().clone());

        // Publish a burst of 3 frames before acquiring any: Balanced FIFO (cap=4) causes 0 overwrites.
        slot.publish_video_frame(make_cpu_snapshot(89, 1));
        slot.publish_video_frame(make_cpu_snapshot(89, 2));
        slot.publish_video_frame(make_cpu_snapshot(89, 3));
        assert_eq!(slot.mailbox_overwrites.load(Ordering::Relaxed), 0);

        let f1 = slot.acquire_video_frame(0).expect("seq 1");
        assert_eq!(f1.frame_seq, 1);
        let f2 = slot.acquire_video_frame(1).expect("seq 2");
        assert_eq!(f2.frame_seq, 2);
        let f3 = slot.acquire_video_frame(2).expect("seq 3");
        assert_eq!(f3.frame_seq, 3);
        assert!(slot.acquire_video_frame(3).is_none());

        events.silence_wake();
        rt.shutdown_timeout(Duration::from_secs(1));
    }

    #[test]
    fn text_input_plans_vk_sequence_for_ascii_and_paste_for_unicode() {
        let keys = plan_text_input_keys("aB1!").expect("ascii should map to direct VK sequence");
        assert_eq!(
            keys,
            vec![
                Input::Key {
                    code: 0x41,
                    down: true
                },
                Input::Key {
                    code: 0x41,
                    down: false
                },
                Input::Key {
                    code: crate::mcp::input::VK_SHIFT,
                    down: true,
                },
                Input::Key {
                    code: 0x42,
                    down: true
                },
                Input::Key {
                    code: 0x42,
                    down: false
                },
                Input::Key {
                    code: crate::mcp::input::VK_SHIFT,
                    down: false,
                },
                Input::Key {
                    code: 0x31,
                    down: true
                },
                Input::Key {
                    code: 0x31,
                    down: false
                },
                Input::Key {
                    code: crate::mcp::input::VK_SHIFT,
                    down: true,
                },
                Input::Key {
                    code: 0x31,
                    down: true
                },
                Input::Key {
                    code: 0x31,
                    down: false
                },
                Input::Key {
                    code: crate::mcp::input::VK_SHIFT,
                    down: false,
                },
            ]
        );

        assert!(plan_text_input_keys("你好").is_none());
        assert!(plan_text_input_keys("，").is_none());
    }

    #[test]
    fn cursor_state_dto_encodes_custom_rgba_base64_and_omits_when_none() {
        assert_eq!(super::encode_base64(b""), "");
        assert_eq!(super::encode_base64(b"a"), "YQ==");
        assert_eq!(super::encode_base64(b"ab"), "YWI=");
        assert_eq!(super::encode_base64(b"abc"), "YWJj");
        assert_eq!(super::encode_base64(&[255, 0, 128, 255]), "/wCA/w==");

        let standard = CursorStateDto::default();
        let standard_json = serde_json::to_value(&standard).expect("serialize standard cursor");
        assert_eq!(standard_json["shape"], "arrow");
        assert!(standard_json.get("custom_rgba_base64").is_none());

        let rgba = [255u8, 64, 32, 200, 0, 255, 0, 255];
        let custom = CursorStateDto {
            shape: "arrow".to_owned(),
            host_cursor_embedded: false,
            custom_width: Some(2),
            custom_height: Some(1),
            hotspot_x: Some(1),
            hotspot_y: Some(0),
            custom_rgba_base64: Some(super::encode_base64(&rgba)),
        };
        let custom_json = serde_json::to_value(&custom).expect("serialize custom cursor");
        assert_eq!(custom_json["custom_width"], 2);
        assert_eq!(custom_json["custom_height"], 1);
        assert_eq!(
            custom_json["custom_rgba_base64"],
            super::encode_base64(&rgba)
        );
    }

    #[test]
    fn clipboard_image_event_payload_includes_base64_and_byte_len() {
        use remoters_core::session::ClipboardImageFormat;

        let png_bytes = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let payload = super::clipboard_image_event_payload(ClipboardImageFormat::Png, &png_bytes);
        assert_eq!(payload["kind"], "image");
        assert_eq!(payload["format"], ClipboardImageFormat::Png as u8);
        assert_eq!(payload["byte_len"], png_bytes.len());
        assert_eq!(payload["data_b64"], super::encode_base64(&png_bytes));
    }
}
