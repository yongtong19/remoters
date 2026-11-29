use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{Seek, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use remoters_core::video::{Codec, Format};
use serde::Serialize;

const RING_CAPACITY: usize = 120;
const EVENT_CAPACITY: usize = 200;
const LOG_ROTATE_BYTES: u64 = 10 * 1024 * 1024;
const FPS_WINDOW: Duration = Duration::from_secs(1);
const FPS_WARMUP: Duration = Duration::from_millis(250);
const LOG_SUMMARY_INTERVAL: Duration = Duration::from_secs(2);
const QP_SPIKE_THRESHOLD: u32 = 34;
const QP_SPIKE_COOLDOWN: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DebugFormat {
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub codec: &'static str,
    pub hdr: bool,
}

impl DebugFormat {
    pub fn from_format(format: Format) -> Self {
        Self {
            width: format.width,
            height: format.height,
            fps: format.frames_per_second,
            codec: match format.codec {
                Codec::H264 => "H.264",
                Codec::Hevc => "HEVC",
                Codec::Av1 => "AV1",
            },
            hdr: format.hdr,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct DebugEncoderInfo {
    pub capture_backend: &'static str,
    pub encoder_backend: &'static str,
    pub api_version: Option<String>,
    pub preset: &'static str,
    pub rc_mode: &'static str,
    pub multipass: &'static str,
    pub vbv_kb: u32,
    pub intra_refresh: bool,
    pub p010: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct DebugAbrState {
    pub target_bps: u32,
    pub applied_bps: u32,
    pub ceiling_bps: u32,
    pub floor_bps: u32,
    pub manual_override_mbps: Option<u16>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DebugPeerInfo {
    pub addr: String,
    pub transport: &'static str,
    pub rtt_ms: f64,
    pub min_rtt_ms: f64,
    pub lost_packets: u64,
    pub congestion_events: u64,
    pub datagram_backlog_bytes: usize,
    pub queue_drops: u64,
    pub transport_drops: u64,
    pub awaiting_keyframe: bool,
    pub fec_parity_pct: f32,
    pub fec_recovered_frames: u64,
    pub fec_erased_frames: u64,
    pub cwnd_kb: u64,
    pub udp_video_active: bool,
    pub queuing_delay_ms: f32,
    pub udp_video_packets_sent: u64,
    pub quic_video_datagrams_sent: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct DebugEvent {
    pub uptime_ms: u64,
    pub kind: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct HostDebugStats {
    pub active: bool,
    pub uptime_ms: u64,
    pub format: Option<DebugFormat>,
    pub encoder: Option<DebugEncoderInfo>,
    pub abr: DebugAbrState,
    pub encode_fps: f64,
    pub actual_bitrate_mbps: f64,
    pub frame_kb_avg: f64,
    pub frame_kb_p95: f64,
    pub frame_kb_max: f64,
    pub qp_avg: f64,
    pub qp_p95: f64,
    pub qp_max: u32,
    pub encode_ms_avg: f64,
    pub encode_ms_p95: f64,
    pub cap_age_ms_avg: f64,
    pub conv_ms_avg: f64,
    pub frames_total: u64,
    pub keyframes_total: u64,
    pub keyframes_last_10s: u64,
    pub fanout_drops_total: u64,
    pub peers: Vec<DebugPeerInfo>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct DebugKeyframeReasons {
    pub output_full: u64,
    pub reorder_timeout: u64,
    pub fec_expired: u64,
    pub fec_evicted: u64,
    pub stream_error: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ViewerDebugStats {
    pub active: bool,
    pub uptime_ms: u64,
    pub peer_addr: Option<String>,
    pub format: Option<DebugFormat>,
    pub pacing_mode: &'static str,
    pub fps: f64,
    pub video_mbps: f64,
    pub net_rx_mbps: f64,
    pub rtt_ms: f64,
    pub rtt_p95_ms: f64,
    pub min_rtt_ms: f64,
    pub encode_ms: f64,
    pub decode_ms: f64,
    pub decode_p95_ms: f64,
    pub queue_ms: f64,
    pub queue_p95_ms: f64,
    pub e2e_ms: f64,
    pub e2e_p95_ms: f64,
    pub jitter_ms: f64,
    pub lost_packets: u64,
    pub congestion_events: u64,
    pub dropped_decode_queue: u64,
    pub dropped_pacer: u64,
    pub dropped_slot_overwrite: u64,
    pub present_interval_p95_ms: f64,
    pub present_interval_max_ms: f64,
    pub present_stutters: u64,
    pub present_queue_depth: u8,
    pub jitter_buffer_target_frames: u8,
    pub fec_recovered_frames: u64,
    pub fec_erased_frames: u64,
    pub keyframe_requests: DebugKeyframeReasons,
}

#[derive(Serialize)]
struct HostDebugEventsPayload {
    uptime_ms: u64,
    events: Vec<DebugEvent>,
}

struct DebugRing {
    samples: [f64; RING_CAPACITY],
    len: usize,
    next: usize,
}

impl DebugRing {
    const fn new() -> Self {
        Self {
            samples: [0.0; RING_CAPACITY],
            len: 0,
            next: 0,
        }
    }

    fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
    }

    fn push(&mut self, value: f64) {
        self.samples[self.next] = value;
        self.next = (self.next + 1) % RING_CAPACITY;
        if self.len < RING_CAPACITY {
            self.len += 1;
        }
    }

    fn summary(&self) -> (f64, f64, f64) {
        if self.len == 0 {
            return (0.0, 0.0, 0.0);
        }
        let mut sorted = [0.0f64; RING_CAPACITY];
        let mut sum = 0.0f64;
        for (i, slot) in sorted[..self.len].iter_mut().enumerate() {
            let v = self.samples[i];
            *slot = v;
            sum += v;
        }
        sorted[..self.len].sort_by(|a, b| a.total_cmp(b));
        let idx = (self.len * 95)
            .div_ceil(100)
            .saturating_sub(1)
            .min(self.len - 1);
        (sum / self.len as f64, sorted[idx], sorted[self.len - 1])
    }
}

struct RotatingLogFile {
    path: PathBuf,
    file: File,
    bytes_written: u64,
}

impl RotatingLogFile {
    fn open(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes_written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            file,
            bytes_written,
        })
    }

    fn write_line(&mut self, line: &str) {
        if self.bytes_written >= LOG_ROTATE_BYTES {
            let _ = self.file.set_len(0);
            let _ = self.file.rewind();
            self.bytes_written = 0;
            let header = format!("[debug] rotated log ({})\n", self.path.display());
            if self.file.write_all(header.as_bytes()).is_ok() {
                self.bytes_written += header.len() as u64;
            }
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.bytes_written += line.len() as u64;
        }
        if self.file.write_all(b"\n").is_ok() {
            self.bytes_written += 1;
        }
    }
}

struct HostDebugState {
    active: bool,
    format: Option<DebugFormat>,
    encoder: Option<DebugEncoderInfo>,
    abr: DebugAbrState,
    window_started: Instant,
    window_frames: u64,
    window_bytes: u64,
    has_window_sample: bool,
    encode_fps: f64,
    actual_bitrate_mbps: f64,
    frame_kb_ring: DebugRing,
    qp_ring: DebugRing,
    encode_ms_ring: DebugRing,
    cap_age_ms_ring: DebugRing,
    conv_ms_ring: DebugRing,
    frames_total: u64,
    keyframes_total: u64,
    keyframe_timestamps: VecDeque<Instant>,
    fanout_drops_total: u64,
    peers: Vec<DebugPeerInfo>,
    events: VecDeque<DebugEvent>,
    last_qp_spike_at: Option<Instant>,
    last_summary_log_at: Option<Instant>,
}

impl HostDebugState {
    fn new(now: Instant) -> Self {
        Self {
            active: false,
            format: None,
            encoder: None,
            abr: DebugAbrState::default(),
            window_started: now,
            window_frames: 0,
            window_bytes: 0,
            has_window_sample: false,
            encode_fps: 0.0,
            actual_bitrate_mbps: 0.0,
            frame_kb_ring: DebugRing::new(),
            qp_ring: DebugRing::new(),
            encode_ms_ring: DebugRing::new(),
            cap_age_ms_ring: DebugRing::new(),
            conv_ms_ring: DebugRing::new(),
            frames_total: 0,
            keyframes_total: 0,
            keyframe_timestamps: VecDeque::new(),
            fanout_drops_total: 0,
            peers: Vec::new(),
            events: VecDeque::with_capacity(EVENT_CAPACITY),
            last_qp_spike_at: None,
            last_summary_log_at: None,
        }
    }

    fn reset_broadcast_metrics(&mut self, now: Instant) {
        self.window_started = now;
        self.window_frames = 0;
        self.window_bytes = 0;
        self.has_window_sample = false;
        self.encode_fps = 0.0;
        self.actual_bitrate_mbps = 0.0;
        self.frame_kb_ring.clear();
        self.qp_ring.clear();
        self.encode_ms_ring.clear();
        self.cap_age_ms_ring.clear();
        self.conv_ms_ring.clear();
        self.frames_total = 0;
        self.keyframes_total = 0;
        self.keyframe_timestamps.clear();
        self.fanout_drops_total = 0;
        self.last_qp_spike_at = None;
        self.last_summary_log_at = None;
    }

    fn prune_keyframes(&mut self, now: Instant) {
        while let Some(&front) = self.keyframe_timestamps.front() {
            if now.saturating_duration_since(front) > Duration::from_secs(10) {
                self.keyframe_timestamps.pop_front();
            } else {
                break;
            }
        }
    }

    fn roll_rates(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.window_started);
        if elapsed >= Duration::from_secs(2) && self.window_frames == 0 {
            self.encode_fps = 0.0;
            self.actual_bitrate_mbps = 0.0;
            self.window_started = now;
            return;
        }
        let roll = elapsed >= FPS_WINDOW;
        let warmup = !self.has_window_sample && elapsed >= FPS_WARMUP;
        if (roll || warmup) && !elapsed.is_zero() {
            let secs = elapsed.as_secs_f64();
            self.encode_fps = self.window_frames as f64 / secs;
            self.actual_bitrate_mbps = (self.window_bytes as f64 * 8.0) / (secs * 1_000_000.0);
            if roll {
                self.has_window_sample = true;
                self.window_started = now;
                self.window_frames = 0;
                self.window_bytes = 0;
            }
        }
    }

    fn push_event(&mut self, uptime_ms: u64, kind: &'static str, detail: String) -> DebugEvent {
        let ev = DebugEvent {
            uptime_ms,
            kind,
            detail,
        };
        if self.events.len() >= EVENT_CAPACITY {
            self.events.pop_front();
        }
        self.events.push_back(ev.clone());
        ev
    }

    fn snapshot(&mut self, started_at: Instant, now: Instant) -> HostDebugStats {
        self.roll_rates(now);
        self.prune_keyframes(now);
        let (frame_kb_avg, frame_kb_p95, frame_kb_max) = self.frame_kb_ring.summary();
        let (qp_avg, qp_p95, qp_max_f) = self.qp_ring.summary();
        let (encode_ms_avg, encode_ms_p95, _) = self.encode_ms_ring.summary();
        let (cap_age_ms_avg, _, _) = self.cap_age_ms_ring.summary();
        let (conv_ms_avg, _, _) = self.conv_ms_ring.summary();
        HostDebugStats {
            active: self.active,
            uptime_ms: now.saturating_duration_since(started_at).as_millis() as u64,
            format: self.format.clone(),
            encoder: self.encoder.clone(),
            abr: self.abr,
            encode_fps: round2(self.encode_fps),
            actual_bitrate_mbps: round2(self.actual_bitrate_mbps),
            frame_kb_avg: round2(frame_kb_avg),
            frame_kb_p95: round2(frame_kb_p95),
            frame_kb_max: round2(frame_kb_max),
            qp_avg: round2(qp_avg),
            qp_p95: round2(qp_p95),
            qp_max: qp_max_f.round() as u32,
            encode_ms_avg: round2(encode_ms_avg),
            encode_ms_p95: round2(encode_ms_p95),
            cap_age_ms_avg: round2(cap_age_ms_avg),
            conv_ms_avg: round2(conv_ms_avg),
            frames_total: self.frames_total,
            keyframes_total: self.keyframes_total,
            keyframes_last_10s: self.keyframe_timestamps.len() as u64,
            fanout_drops_total: self.fanout_drops_total,
            peers: self.peers.clone(),
        }
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

struct DebugRegistry {
    started_at: Instant,
    log_file: Mutex<Option<RotatingLogFile>>,
    host: Mutex<HostDebugState>,
    viewer: Mutex<ViewerDebugStats>,
}

impl DebugRegistry {
    fn new() -> Self {
        let now = Instant::now();
        let env_file = std::env::var("REMOTERS_DEBUG_LOG")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .and_then(|p| RotatingLogFile::open(PathBuf::from(p)).ok());
        Self {
            started_at: now,
            log_file: Mutex::new(env_file),
            host: Mutex::new(HostDebugState::new(now)),
            viewer: Mutex::new(ViewerDebugStats {
                pacing_mode: "Low latency",
                ..ViewerDebugStats::default()
            }),
        }
    }

    fn uptime_ms(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started_at).as_millis() as u64
    }

    fn write_log_line(&self, line: &str) {
        if let Ok(mut guard) = self.log_file.lock()
            && let Some(sink) = guard.as_mut()
        {
            sink.write_line(line);
        }
        if crate::metrics::enabled() {
            eprintln!("{line}");
        }
    }

    fn log_event(&self, now: Instant, kind: &'static str, detail: String) {
        let uptime_ms = self.uptime_ms(now);
        let ev = {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            host.push_event(uptime_ms, kind, detail)
        };
        self.write_log_line(&format!(
            "[+{}ms] event kind={} {}",
            ev.uptime_ms, ev.kind, ev.detail
        ));
    }

    fn init_logging(&self, cli_path: Option<&Path>) {
        let chosen = cli_path.map(Path::to_path_buf).or_else(|| {
            std::env::var("REMOTERS_DEBUG_LOG")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        });
        if let Some(path) = chosen {
            match RotatingLogFile::open(path.clone()) {
                Ok(sink) => {
                    *self.log_file.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
                    self.write_log_line(&format!(
                        "[+{}ms] debug_log initialized path={}",
                        self.uptime_ms(Instant::now()),
                        path.display()
                    ));
                }
                Err(err) => {
                    eprintln!("Could not open debug log {}: {err:#}", path.display());
                }
            }
        }
    }

    fn set_host_broadcast_started(
        &self,
        now: Instant,
        format: Format,
        applied_bps: u32,
        ceiling_bps: u32,
        floor_bps: u32,
        manual_override_mbps: Option<u16>,
    ) {
        let dbg_fmt = DebugFormat::from_format(format);
        {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            host.active = true;
            host.format = Some(dbg_fmt.clone());
            host.abr = DebugAbrState {
                target_bps: applied_bps,
                applied_bps,
                ceiling_bps,
                floor_bps,
                manual_override_mbps,
            };
            host.reset_broadcast_metrics(now);
        }
        self.log_event(
            now,
            "broadcast_start",
            format!(
                "{}x{}@{} {} hdr={} bitrate={:.1}Mbps",
                dbg_fmt.width,
                dbg_fmt.height,
                dbg_fmt.fps,
                dbg_fmt.codec,
                dbg_fmt.hdr,
                applied_bps as f64 / 1_000_000.0
            ),
        );
    }

    fn set_host_encoder_info(&self, now: Instant, info: DebugEncoderInfo) {
        let detail = format!(
            "cap={} enc={} api={} preset={} rc={} mp={} vbv_kb={} ir={} p010={}",
            info.capture_backend,
            info.encoder_backend,
            info.api_version.as_deref().unwrap_or("-"),
            info.preset,
            info.rc_mode,
            info.multipass,
            info.vbv_kb,
            info.intra_refresh,
            info.p010,
        );
        {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            host.encoder = Some(info);
        }
        self.log_event(now, "encoder_init", detail);
    }

    fn update_host_vbv_kb(&self, vbv_kb: u32) {
        let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = host.encoder.as_mut() {
            enc.vbv_kb = vbv_kb;
        }
    }

    fn set_host_abr(
        &self,
        now: Instant,
        applied_bps: u32,
        ceiling_bps: u32,
        floor_bps: u32,
        manual_override_mbps: Option<u16>,
    ) {
        {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            host.abr = DebugAbrState {
                target_bps: applied_bps,
                applied_bps,
                ceiling_bps,
                floor_bps,
                manual_override_mbps,
            };
        }
        self.log_event(
            now,
            "abr_change",
            format!(
                "applied={:.2}Mbps ceiling={:.2}Mbps floor={:.2}Mbps manual={manual_override_mbps:?}",
                applied_bps as f64 / 1_000_000.0,
                ceiling_bps as f64 / 1_000_000.0,
                floor_bps as f64 / 1_000_000.0,
            ),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn record_encoder_frame(
        &self,
        now: Instant,
        bytes: usize,
        is_keyframe: bool,
        avg_qp: Option<u32>,
        encode_ms: f64,
        cap_age_ms: f64,
        conv_ms: f64,
        is_keepalive: bool,
    ) {
        let spike_detail = {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            host.frames_total = host.frames_total.saturating_add(1);
            host.window_frames = host.window_frames.saturating_add(1);
            host.window_bytes = host.window_bytes.saturating_add(bytes as u64);
            host.roll_rates(now);
            if !is_keepalive {
                let kb = bytes as f64 / 1024.0;
                host.frame_kb_ring.push(kb);
                host.encode_ms_ring.push(encode_ms);
                host.cap_age_ms_ring.push(cap_age_ms);
                host.conv_ms_ring.push(conv_ms);
                if let Some(qp) = avg_qp.filter(|&q| q > 0) {
                    host.qp_ring.push(f64::from(qp));
                    if qp >= QP_SPIKE_THRESHOLD
                        && host
                            .last_qp_spike_at
                            .is_none_or(|t| now.saturating_duration_since(t) >= QP_SPIKE_COOLDOWN)
                    {
                        host.last_qp_spike_at = Some(now);
                        Some(format!("avg_qp={qp} frame_kb={kb:.1} kf={is_keyframe}"))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(detail) = spike_detail {
            self.log_event(now, "qp_spike", detail);
        }
    }

    fn record_host_frame_fanout(
        &self,
        now: Instant,
        bytes: usize,
        is_keyframe: bool,
        dropped_peers: usize,
    ) {
        let mut drop_detail = None;
        {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            let record_encode_metrics = host
                .encoder
                .as_ref()
                .is_none_or(|e| e.encoder_backend != "nvenc");
            if record_encode_metrics {
                host.frames_total = host.frames_total.saturating_add(1);
                host.window_frames = host.window_frames.saturating_add(1);
                host.window_bytes = host.window_bytes.saturating_add(bytes as u64);
                host.roll_rates(now);
                host.frame_kb_ring.push(bytes as f64 / 1024.0);
            }
            if is_keyframe {
                host.keyframes_total = host.keyframes_total.saturating_add(1);
                host.keyframe_timestamps.push_back(now);
                host.prune_keyframes(now);
            }
            if dropped_peers > 0 {
                host.fanout_drops_total =
                    host.fanout_drops_total.saturating_add(dropped_peers as u64);
                drop_detail = Some(format!(
                    "dropped_peers={dropped_peers} kf={is_keyframe} frame_kb={:.1}",
                    bytes as f64 / 1024.0
                ));
            }
        }
        if let Some(detail) = drop_detail {
            self.log_event(now, "frame_drop", detail);
        }
    }

    fn update_host_peers(&self, now: Instant, peers: Vec<DebugPeerInfo>) {
        let summary_line = {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            host.peers = peers;
            let should_log = host.active
                && host
                    .last_summary_log_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= LOG_SUMMARY_INTERVAL);
            if should_log {
                host.last_summary_log_at = Some(now);
                let snap = host.snapshot(self.started_at, now);
                Some(format!(
                    "[+{}ms] summary fps={:.1} actual={:.1}Mbps target={:.1}Mbps kb={:.1}/{:.1}/{:.1} qp={:.1}/{:.1}/{} idr10s={} enc={:.2}/{:.2}ms drops={}",
                    snap.uptime_ms,
                    snap.encode_fps,
                    snap.actual_bitrate_mbps,
                    snap.abr.applied_bps as f64 / 1_000_000.0,
                    snap.frame_kb_avg,
                    snap.frame_kb_p95,
                    snap.frame_kb_max,
                    snap.qp_avg,
                    snap.qp_p95,
                    snap.qp_max,
                    snap.keyframes_last_10s,
                    snap.encode_ms_avg,
                    snap.encode_ms_p95,
                    snap.fanout_drops_total,
                ))
            } else {
                None
            }
        };
        if let Some(line) = summary_line {
            self.write_log_line(&line);
        }
    }

    fn clear_host_broadcast(&self, now: Instant) {
        self.log_event(now, "broadcast_stop", "host broadcast stopped".into());
        let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
        host.active = false;
        host.peers.clear();
        host.encoder = None;
        host.format = None;
        host.reset_broadcast_metrics(now);
    }

    fn host_stats_json(&self) -> Vec<u8> {
        let now = Instant::now();
        let snap = {
            let mut host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            host.snapshot(self.started_at, now)
        };
        serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec())
    }

    fn host_events_json(&self) -> Vec<u8> {
        let now = Instant::now();
        let payload = {
            let host = self.host.lock().unwrap_or_else(|e| e.into_inner());
            HostDebugEventsPayload {
                uptime_ms: self.uptime_ms(now),
                events: host.events.iter().cloned().collect(),
            }
        };
        serde_json::to_vec(&payload).unwrap_or_else(|_| b"{\"events\":[]}".to_vec())
    }

    fn update_viewer_stats(&self, now: Instant, mut stats: ViewerDebugStats) {
        stats.uptime_ms = self.uptime_ms(now);
        *self.viewer.lock().unwrap_or_else(|e| e.into_inner()) = stats;
    }

    fn clear_viewer_session(&self, now: Instant) {
        let mut viewer = self.viewer.lock().unwrap_or_else(|e| e.into_inner());
        *viewer = ViewerDebugStats {
            uptime_ms: self.uptime_ms(now),
            pacing_mode: "Low latency",
            ..ViewerDebugStats::default()
        };
    }

    fn viewer_stats_json(&self) -> Vec<u8> {
        let now = Instant::now();
        let mut snap = self
            .viewer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        snap.uptime_ms = self.uptime_ms(now);
        serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec())
    }
}

fn registry() -> &'static DebugRegistry {
    static REGISTRY: OnceLock<DebugRegistry> = OnceLock::new();
    REGISTRY.get_or_init(DebugRegistry::new)
}

pub fn init_logging(cli_path: Option<&Path>) {
    registry().init_logging(cli_path);
}

pub fn set_host_broadcast_started(
    format: Format,
    applied_bps: u32,
    ceiling_bps: u32,
    floor_bps: u32,
    manual_override_mbps: Option<u16>,
) {
    registry().set_host_broadcast_started(
        Instant::now(),
        format,
        applied_bps,
        ceiling_bps,
        floor_bps,
        manual_override_mbps,
    );
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn set_host_encoder_info(info: DebugEncoderInfo) {
    registry().set_host_encoder_info(Instant::now(), info);
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn update_host_vbv_kb(vbv_kb: u32) {
    registry().update_host_vbv_kb(vbv_kb);
}

pub fn set_host_abr(
    applied_bps: u32,
    ceiling_bps: u32,
    floor_bps: u32,
    manual_override_mbps: Option<u16>,
) {
    registry().set_host_abr(
        Instant::now(),
        applied_bps,
        ceiling_bps,
        floor_bps,
        manual_override_mbps,
    );
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn record_encoder_frame(
    bytes: usize,
    is_keyframe: bool,
    avg_qp: Option<u32>,
    encode_ms: f64,
    cap_age_ms: f64,
    conv_ms: f64,
    is_keepalive: bool,
) {
    registry().record_encoder_frame(
        Instant::now(),
        bytes,
        is_keyframe,
        avg_qp,
        encode_ms,
        cap_age_ms,
        conv_ms,
        is_keepalive,
    );
}

pub fn record_host_frame_fanout(bytes: usize, is_keyframe: bool, dropped_peers: usize) {
    registry().record_host_frame_fanout(Instant::now(), bytes, is_keyframe, dropped_peers);
}

pub fn update_host_peers(peers: Vec<DebugPeerInfo>) {
    registry().update_host_peers(Instant::now(), peers);
}

pub fn record_event(kind: &'static str, detail: impl Into<String>) {
    registry().log_event(Instant::now(), kind, detail.into());
}

pub fn clear_host_broadcast() {
    registry().clear_host_broadcast(Instant::now());
}

pub fn host_stats_json() -> Vec<u8> {
    registry().host_stats_json()
}

pub fn host_events_json() -> Vec<u8> {
    registry().host_events_json()
}

pub fn update_viewer_stats(stats: ViewerDebugStats) {
    registry().update_viewer_stats(Instant::now(), stats);
}

pub fn clear_viewer_session() {
    registry().clear_viewer_session(Instant::now());
}

pub fn viewer_stats_json() -> Vec<u8> {
    registry().viewer_stats_json()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use remoters_core::video::{Codec, Format};

    use super::{DebugEncoderInfo, DebugPeerInfo, DebugRegistry, EVENT_CAPACITY};

    #[test]
    fn debug_registry_tracks_rings_qp_spikes_keyframes_and_event_cap() {
        let reg = DebugRegistry::new();
        let t0 = reg.started_at;
        let fmt = Format {
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            frames_per_second: 120,
            hdr: false,
        };
        reg.set_host_broadcast_started(t0, fmt, 72_500_000, 72_500_000, 15_000_000, None);
        reg.set_host_encoder_info(
            t0,
            DebugEncoderInfo {
                capture_backend: "dda",
                encoder_backend: "nvenc",
                api_version: Some("12.1".into()),
                preset: "p2",
                rc_mode: "vbr",
                multipass: "quarter",
                vbv_kb: 512,
                intra_refresh: false,
                p010: false,
            },
        );

        // Push 20 frames across 1 second: 19 normal QP 22 (60 KiB) + 1 spike QP 36 (180 KiB IDR).
        for i in 0..20 {
            let now = t0 + Duration::from_millis((i + 1) * 50);
            let is_idr = i == 19;
            let qp = if is_idr { 36 } else { 22 };
            let bytes = if is_idr { 180 * 1024 } else { 60 * 1024 };
            reg.record_encoder_frame(now, bytes, is_idr, Some(qp), 1.8, 0.4, 0.3, false);
            reg.record_host_frame_fanout(now, bytes, is_idr, 0);
        }

        let snap = {
            let mut host = reg.host.lock().unwrap();
            host.snapshot(t0, t0 + Duration::from_secs(1))
        };
        assert!(snap.active);
        assert_eq!(snap.frames_total, 20);
        assert_eq!(snap.keyframes_total, 1);
        assert_eq!(snap.keyframes_last_10s, 1);
        assert_eq!(snap.qp_max, 36);
        assert!(snap.qp_p95 >= 22.0);
        assert!((snap.frame_kb_max - 180.0).abs() < 0.01);
        assert!((snap.encode_fps - 20.0).abs() < 0.5);
        assert!(snap.actual_bitrate_mbps > 9.0);

        // Exceed EVENT_CAPACITY -> ring stays strictly bounded to 200.
        for i in 0..250 {
            reg.log_event(
                t0 + Duration::from_secs(2),
                "test_event",
                format!("seq={i}"),
            );
        }
        let events_bytes = reg.host_events_json();
        let parsed: serde_json::Value = serde_json::from_slice(&events_bytes).unwrap();
        let events = parsed["events"].as_array().unwrap();
        assert_eq!(events.len(), EVENT_CAPACITY);
        assert_eq!(events.last().unwrap()["detail"], "seq=249");

        reg.update_host_peers(
            t0 + Duration::from_secs(3),
            vec![DebugPeerInfo {
                addr: "192.168.1.21:55555".into(),
                transport: "quic",
                rtt_ms: 2.5,
                min_rtt_ms: 1.8,
                lost_packets: 1,
                congestion_events: 0,
                datagram_backlog_bytes: 0,
                queue_drops: 0,
                transport_drops: 0,
                awaiting_keyframe: false,
                fec_parity_pct: 10.0,
                fec_recovered_frames: 2,
                fec_erased_frames: 0,
                cwnd_kb: 512,
                udp_video_active: true,
                queuing_delay_ms: 3.25,
                udp_video_packets_sent: 4200,
                quic_video_datagrams_sent: 0,
            }],
        );
        let stats_json = String::from_utf8(reg.host_stats_json()).unwrap();
        assert!(stats_json.contains("\"encoder_backend\":\"nvenc\""));
        assert!(stats_json.contains("\"vbv_kb\":512"));
        assert!(stats_json.contains("\"cwnd_kb\":512"));
        assert!(stats_json.contains("\"udp_video_active\":true"));
        assert!(stats_json.contains("\"queuing_delay_ms\":3.25"));
        assert!(stats_json.contains("\"udp_video_packets_sent\":4200"));
        assert!(stats_json.contains("\"quic_video_datagrams_sent\":0"));
        assert!(!stats_json.contains("pairing"));

        reg.clear_host_broadcast(t0 + Duration::from_secs(4));
        let stopped: serde_json::Value = serde_json::from_slice(&reg.host_stats_json()).unwrap();
        assert_eq!(stopped["active"], false);
    }

    #[test]
    fn debug_registry_writes_and_rotates_log_file() {
        let temp_dir =
            std::env::temp_dir().join(format!("remoters-debug-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let log_path = temp_dir.join("host.log");

        let reg = DebugRegistry::new();
        reg.init_logging(Some(&log_path));
        reg.log_event(Instant::now(), "probe", "ok=true".into());
        drop(reg);

        let contents = std::fs::read_to_string(&log_path).unwrap();
        assert!(contents.contains("debug_log initialized"));
        assert!(contents.contains("event kind=probe ok=true"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn debug_registry_tracks_and_clears_viewer_stats() {
        let reg = DebugRegistry::new();
        let t0 = reg.started_at;
        let fmt = super::DebugFormat {
            width: 3840,
            height: 2160,
            fps: 120,
            codec: "HEVC",
            hdr: false,
        };
        reg.update_viewer_stats(
            t0 + Duration::from_millis(250),
            super::ViewerDebugStats {
                active: true,
                uptime_ms: 0,
                peer_addr: Some("192.168.1.20:47821".into()),
                format: Some(fmt),
                pacing_mode: "Low latency",
                fps: 119.8,
                video_mbps: 68.4,
                net_rx_mbps: 75.1,
                rtt_ms: 8.2,
                rtt_p95_ms: 12.1,
                min_rtt_ms: 5.9,
                encode_ms: 3.4,
                decode_ms: 1.9,
                decode_p95_ms: 2.6,
                queue_ms: 0.5,
                queue_p95_ms: 1.1,
                e2e_ms: 14.0,
                e2e_p95_ms: 19.4,
                jitter_ms: 1.2,
                lost_packets: 12,
                congestion_events: 2,
                dropped_decode_queue: 0,
                dropped_pacer: 0,
                dropped_slot_overwrite: 1,
                present_interval_p95_ms: 8.5,
                present_interval_max_ms: 11.2,
                present_stutters: 0,
                present_queue_depth: 2,
                jitter_buffer_target_frames: 2,
                fec_recovered_frames: 4,
                fec_erased_frames: 0,
                keyframe_requests: super::DebugKeyframeReasons {
                    output_full: 0,
                    reorder_timeout: 1,
                    fec_expired: 0,
                    fec_evicted: 0,
                    stream_error: 0,
                },
            },
        );
        let json: serde_json::Value = serde_json::from_slice(&reg.viewer_stats_json()).unwrap();
        assert_eq!(json["active"], true);
        assert_eq!(json["peer_addr"], "192.168.1.20:47821");
        assert_eq!(json["keyframe_requests"]["reorder_timeout"], 1);
        assert_eq!(json["dropped_slot_overwrite"], 1);

        reg.clear_viewer_session(t0 + Duration::from_millis(500));
        let cleared: serde_json::Value = serde_json::from_slice(&reg.viewer_stats_json()).unwrap();
        assert_eq!(cleared["active"], false);
        assert_eq!(cleared["peer_addr"], serde_json::Value::Null);
    }
}
