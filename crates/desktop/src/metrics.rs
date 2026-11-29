use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use remoters_core::{
    session::TransportStats,
    video::{Codec, Format},
};

const REPORT_INTERVAL: Duration = Duration::from_secs(2);
const LIVE_WINDOW: Duration = Duration::from_secs(1);
const WARMUP_WINDOW: Duration = Duration::from_millis(250);
const ROLLING_SAMPLE_CAPACITY: usize = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionTelemetry {
    pub width: u16,
    pub height: u16,
    pub target_fps: u16,
    pub codec: &'static str,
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
    pub dropped_decode_queue: u64,
    pub dropped_pacer: u64,
    pub dropped_slot_overwrite: u64,
    pub present_interval_p95_ms: f64,
    pub present_interval_max_ms: f64,
    pub present_stutters: u64,
    pub present_queue_depth: u8,
    pub jitter_buffer_target_frames: u8,
}

impl SessionTelemetry {
    pub fn total_dropped_frames(&self) -> u64 {
        self.dropped_decode_queue
            .saturating_add(self.dropped_pacer)
            .saturating_add(self.dropped_slot_overwrite)
    }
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

    fn max_ms(&self) -> f64 {
        if self.len == 0 {
            return 0.0;
        }
        self.samples[..self.len]
            .iter()
            .copied()
            .max()
            .unwrap_or(0) as f64
            / 1000.0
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

struct TelemetryWindow {
    window_start: Instant,
    has_window_sample: bool,
    has_transport_baseline: bool,
    prev_rx_bytes: u64,
    prev_tx_bytes: u64,
    last_transport: TransportStats,
    last_present_at: Option<Instant>,
    encode_ring: SampleRing,
    decode_ring: SampleRing,
    queue_ring: SampleRing,
    rtt_ring: SampleRing,
    e2e_ring: SampleRing,
    present_interval_ring: SampleRing,
    published: SessionTelemetry,
}

pub struct LiveViewerMetrics {
    present_frames: AtomicU64,
    video_bytes: AtomicU64,
    encode_us_sum: AtomicU64,
    encode_samples: AtomicU64,
    decode_us_sum: AtomicU64,
    decode_samples: AtomicU64,
    queue_us_sum: AtomicU64,
    queue_samples: AtomicU64,
    e2e_us_sum: AtomicU64,
    e2e_samples: AtomicU64,
    dropped_decode_queue: AtomicU64,
    dropped_pacer: AtomicU64,
    dropped_slot_overwrite: AtomicU64,
    present_stutters: AtomicU64,
    present_queue_depth: AtomicU8,
    jitter_buffer_target_frames: AtomicU8,
    window: Mutex<TelemetryWindow>,
}

impl LiveViewerMetrics {
    pub fn new() -> Self {
        Self::new_at(Instant::now())
    }

    fn new_at(now: Instant) -> Self {
        Self {
            present_frames: AtomicU64::new(0),
            video_bytes: AtomicU64::new(0),
            encode_us_sum: AtomicU64::new(0),
            encode_samples: AtomicU64::new(0),
            decode_us_sum: AtomicU64::new(0),
            decode_samples: AtomicU64::new(0),
            queue_us_sum: AtomicU64::new(0),
            queue_samples: AtomicU64::new(0),
            e2e_us_sum: AtomicU64::new(0),
            e2e_samples: AtomicU64::new(0),
            dropped_decode_queue: AtomicU64::new(0),
            dropped_pacer: AtomicU64::new(0),
            dropped_slot_overwrite: AtomicU64::new(0),
            present_stutters: AtomicU64::new(0),
            present_queue_depth: AtomicU8::new(0),
            jitter_buffer_target_frames: AtomicU8::new(1),
            window: Mutex::new(TelemetryWindow {
                window_start: now,
                has_window_sample: false,
                has_transport_baseline: false,
                prev_rx_bytes: 0,
                prev_tx_bytes: 0,
                last_transport: TransportStats::default(),
                last_present_at: None,
                encode_ring: SampleRing::new(),
                decode_ring: SampleRing::new(),
                queue_ring: SampleRing::new(),
                rtt_ring: SampleRing::new(),
                e2e_ring: SampleRing::new(),
                present_interval_ring: SampleRing::new(),
                published: SessionTelemetry {
                    codec: "—",
                    ..SessionTelemetry::default()
                },
            }),
        }
    }

    pub fn set_format(&self, format: Format) {
        let mut window = self.window.lock().unwrap();
        window.published.width = format.width;
        window.published.height = format.height;
        window.published.target_fps = format.frames_per_second;
        window.published.codec = match format.codec {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Av1 => "AV1",
        };
        window.published.hdr = format.hdr;
    }

    pub fn set_dimensions(&self, width: u16, height: u16) {
        let mut window = self.window.lock().unwrap();
        if window.published.width != width || window.published.height != height {
            window.published.width = width;
            window.published.height = height;
        }
    }

    pub fn record_video_frame(&self, bytes: usize) {
        self.video_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn record_decode(&self, elapsed: Duration) {
        let us = elapsed.as_micros() as u64;
        self.decode_us_sum.fetch_add(us, Ordering::Relaxed);
        self.decode_samples.fetch_add(1, Ordering::Relaxed);
        self.window.lock().unwrap().decode_ring.push(us);
    }

    pub fn record_queue_wait(&self, elapsed: Duration) {
        let us = elapsed.as_micros() as u64;
        self.queue_us_sum.fetch_add(us, Ordering::Relaxed);
        self.queue_samples.fetch_add(1, Ordering::Relaxed);
        self.window.lock().unwrap().queue_ring.push(us);
    }

    pub fn record_e2e(&self, host_us: u32, rtt: Duration, viewer_elapsed: Duration) {
        let host = u64::from(host_us);
        if host > 0 {
            self.encode_us_sum.fetch_add(host, Ordering::Relaxed);
            self.encode_samples.fetch_add(1, Ordering::Relaxed);
        }
        let one_way_us = (rtt.as_micros() as u64) / 2;
        let total_us = host
            .saturating_add(one_way_us)
            .saturating_add(viewer_elapsed.as_micros() as u64);
        self.e2e_us_sum.fetch_add(total_us, Ordering::Relaxed);
        self.e2e_samples.fetch_add(1, Ordering::Relaxed);
        let mut window = self.window.lock().unwrap();
        if host > 0 {
            window.encode_ring.push(host);
        }
        window.e2e_ring.push(total_us);
    }

    pub fn record_present(&self) {
        self.present_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_decode_queue_drop(&self, count: u64) {
        if count > 0 {
            self.dropped_decode_queue
                .fetch_add(count, Ordering::Relaxed);
        }
    }

    pub fn record_pacer_drop(&self, count: u64) {
        if count > 0 {
            self.dropped_pacer.fetch_add(count, Ordering::Relaxed);
        }
    }

    #[allow(dead_code)]
    pub fn record_slot_overwrite(&self) {
        self.dropped_slot_overwrite.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_present_queue_state(&self, depth: usize, target_frames: usize) {
        self.present_queue_depth
            .store(depth.min(u8::MAX as usize) as u8, Ordering::Relaxed);
        self.jitter_buffer_target_frames
            .store(target_frames.min(u8::MAX as usize) as u8, Ordering::Relaxed);
    }

    pub fn record_present_interval(&self, now: Instant, target_fps: u16) {
        let mut window = self.window.lock().unwrap();
        let prev = window.last_present_at.replace(now);
        let Some(prev) = prev else {
            return;
        };
        let dt = now.saturating_duration_since(prev);
        if dt.is_zero() || dt > Duration::from_millis(250) {
            return;
        }
        let dt_us = dt.as_micros() as u64;
        window.present_interval_ring.push(dt_us);
        let fps = u64::from(target_fps.clamp(1, 120));
        let nominal_us = 1_000_000 / fps;
        let stutter_threshold_us = (nominal_us * 7 / 4).max(15_000);
        if dt_us > stutter_threshold_us {
            self.present_stutters.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_transport(&self, stats: TransportStats) {
        let mut window = self.window.lock().unwrap();
        window.rtt_ring.push(stats.rtt.as_micros() as u64);
        if !window.has_transport_baseline {
            window.has_transport_baseline = true;
            window.prev_rx_bytes = stats.rx_bytes;
            window.prev_tx_bytes = stats.tx_bytes;
            window.published.rtt_ms = stats.rtt.as_secs_f64() * 1000.0;
            window.published.rtt_p95_ms = window.published.rtt_ms;
            window.published.lost_packets = stats.lost_packets;
        }
        window.last_transport = stats;
    }

    pub fn snapshot(&self) -> SessionTelemetry {
        self.snapshot_at(Instant::now())
    }

    fn snapshot_at(&self, now: Instant) -> SessionTelemetry {
        let mut window = self.window.lock().unwrap();
        let elapsed = now.saturating_duration_since(window.window_start);
        let roll = elapsed >= LIVE_WINDOW;
        let warmup = !window.has_window_sample && elapsed >= WARMUP_WINDOW;
        if (roll || warmup) && !elapsed.is_zero() {
            let (
                frames,
                bytes,
                encode_us,
                encode_samples,
                decode_us,
                decode_samples,
                queue_us,
                queue_samples,
                e2e_us,
                e2e_samples,
            ) = if roll {
                (
                    self.present_frames.swap(0, Ordering::Relaxed),
                    self.video_bytes.swap(0, Ordering::Relaxed),
                    self.encode_us_sum.swap(0, Ordering::Relaxed),
                    self.encode_samples.swap(0, Ordering::Relaxed),
                    self.decode_us_sum.swap(0, Ordering::Relaxed),
                    self.decode_samples.swap(0, Ordering::Relaxed),
                    self.queue_us_sum.swap(0, Ordering::Relaxed),
                    self.queue_samples.swap(0, Ordering::Relaxed),
                    self.e2e_us_sum.swap(0, Ordering::Relaxed),
                    self.e2e_samples.swap(0, Ordering::Relaxed),
                )
            } else {
                (
                    self.present_frames.load(Ordering::Relaxed),
                    self.video_bytes.load(Ordering::Relaxed),
                    self.encode_us_sum.load(Ordering::Relaxed),
                    self.encode_samples.load(Ordering::Relaxed),
                    self.decode_us_sum.load(Ordering::Relaxed),
                    self.decode_samples.load(Ordering::Relaxed),
                    self.queue_us_sum.load(Ordering::Relaxed),
                    self.queue_samples.load(Ordering::Relaxed),
                    self.e2e_us_sum.load(Ordering::Relaxed),
                    self.e2e_samples.load(Ordering::Relaxed),
                )
            };

            let secs = elapsed.as_secs_f64();
            window.published.fps = frames as f64 / secs;
            window.published.video_bps = (bytes as f64 * 8.0) / secs;
            if window.has_transport_baseline {
                let rx_delta = window
                    .last_transport
                    .rx_bytes
                    .saturating_sub(window.prev_rx_bytes);
                let tx_delta = window
                    .last_transport
                    .tx_bytes
                    .saturating_sub(window.prev_tx_bytes);
                window.published.net_rx_bytes_per_sec = rx_delta as f64 / secs;
                window.published.net_tx_bytes_per_sec = tx_delta as f64 / secs;
            }
            if encode_samples > 0 {
                window.published.encode_ms = (encode_us as f64 / encode_samples as f64) / 1000.0;
            }
            if !window.encode_ring.is_empty() {
                window.published.encode_p95_ms = window.encode_ring.p95_ms();
            }
            if decode_samples > 0 {
                window.published.decode_ms = (decode_us as f64 / decode_samples as f64) / 1000.0;
            }
            if !window.decode_ring.is_empty() {
                window.published.decode_p95_ms = window.decode_ring.p95_ms();
            }
            if queue_samples > 0 {
                window.published.queue_ms = (queue_us as f64 / queue_samples as f64) / 1000.0;
            }
            if !window.queue_ring.is_empty() {
                window.published.queue_p95_ms = window.queue_ring.p95_ms();
            }
            if e2e_samples > 0 {
                window.published.e2e_ms = (e2e_us as f64 / e2e_samples as f64) / 1000.0;
            }
            if !window.e2e_ring.is_empty() {
                window.published.e2e_p95_ms = window.e2e_ring.p95_ms();
                window.published.jitter_ms = window.e2e_ring.jitter_ms();
            }
            window.published.rtt_ms = window.last_transport.rtt.as_secs_f64() * 1000.0;
            if !window.rtt_ring.is_empty() {
                window.published.rtt_p95_ms = window.rtt_ring.p95_ms();
            }
            window.published.lost_packets = window.last_transport.lost_packets;
            window.published.dropped_decode_queue =
                self.dropped_decode_queue.load(Ordering::Relaxed);
            window.published.dropped_pacer = self.dropped_pacer.load(Ordering::Relaxed);
            window.published.dropped_slot_overwrite =
                self.dropped_slot_overwrite.load(Ordering::Relaxed);
            if !window.present_interval_ring.is_empty() {
                window.published.present_interval_p95_ms = window.present_interval_ring.p95_ms();
                window.published.present_interval_max_ms = window.present_interval_ring.max_ms();
            }
            window.published.present_stutters = self.present_stutters.load(Ordering::Relaxed);
            window.published.present_queue_depth =
                self.present_queue_depth.load(Ordering::Relaxed);
            window.published.jitter_buffer_target_frames =
                self.jitter_buffer_target_frames.load(Ordering::Relaxed);

            if roll {
                window.has_window_sample = true;
                window.window_start = now;
                if window.has_transport_baseline {
                    window.prev_rx_bytes = window.last_transport.rx_bytes;
                    window.prev_tx_bytes = window.last_transport.tx_bytes;
                }
            }
        }
        window.published
    }
}

pub fn format_bitrate(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        return "0 kbps".into();
    }
    if bps >= 1_000_000.0 {
        format!("{:.1} Mbps", bps / 1_000_000.0)
    } else if bps >= 1_000.0 {
        format!("{:.0} kbps", bps / 1_000.0)
    } else {
        format!("{bps:.0} bps")
    }
}

pub fn format_byte_rate(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0 B/s".into();
    }
    if bytes_per_sec >= 1_048_576.0 {
        format!("{:.1} MB/s", bytes_per_sec / 1_048_576.0)
    } else if bytes_per_sec >= 1_024.0 {
        format!("{:.1} KB/s", bytes_per_sec / 1_024.0)
    } else {
        format!("{bytes_per_sec:.0} B/s")
    }
}

pub fn format_latency(ms: f64) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        return "—".into();
    }
    if ms < 1.0 {
        "< 1 ms".into()
    } else {
        format!("{ms:.1} ms")
    }
}

pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("REMOTERS_LATENCY_LOG")
            .ok()
            .is_some_and(|value| matches!(value.trim(), "1" | "true" | "TRUE" | "yes" | "on"))
    })
}

pub struct HostStats {
    window_start: Instant,
    frames: u64,
    keyframes: u64,
    dropped: u64,
    total_bytes: u64,
    send_us_sum: u64,
    send_us_max: u64,
}

impl HostStats {
    pub fn new() -> Self {
        Self {
            window_start: Instant::now(),
            frames: 0,
            keyframes: 0,
            dropped: 0,
            total_bytes: 0,
            send_us_sum: 0,
            send_us_max: 0,
        }
    }

    pub fn record(
        &mut self,
        bytes: usize,
        keyframe: bool,
        sent: bool,
        send_elapsed: Duration,
        rtt: Duration,
    ) {
        if !enabled() {
            return;
        }
        let us = send_elapsed.as_micros() as u64;
        if sent {
            self.frames += 1;
            if keyframe {
                self.keyframes += 1;
            }
            self.total_bytes += bytes as u64;
            self.send_us_sum += us;
            self.send_us_max = self.send_us_max.max(us);
        } else {
            self.dropped += 1;
        }
        let elapsed = self.window_start.elapsed();
        if elapsed >= REPORT_INTERVAL {
            let secs = elapsed.as_secs_f64();
            let fps = self.frames as f64 / secs;
            let avg_send_ms = if self.frames > 0 {
                (self.send_us_sum as f64 / self.frames as f64) / 1000.0
            } else {
                0.0
            };
            let max_send_ms = self.send_us_max as f64 / 1000.0;
            let avg_kb = if self.frames > 0 {
                (self.total_bytes as f64 / self.frames as f64) / 1024.0
            } else {
                0.0
            };
            let mbps = (self.total_bytes as f64 * 8.0) / (secs * 1_000_000.0);
            eprintln!(
                "[remoters:host] fps={fps:.1} bitrate={mbps:.1}Mbps avg_frame={avg_kb:.1}KB \
                 send_avg={avg_send_ms:.2}ms send_max={max_send_ms:.2}ms kf={} drop={} rtt={:.2}ms",
                self.keyframes,
                self.dropped,
                rtt.as_secs_f64() * 1000.0,
            );
            *self = Self::new();
        }
    }
}

pub struct EncodeStats {
    window_start: Instant,
    frames: u64,
    encode_us_sum: u64,
    encode_us_max: u64,
    dropped: u64,
}

impl EncodeStats {
    pub fn new() -> Self {
        Self {
            window_start: Instant::now(),
            frames: 0,
            encode_us_sum: 0,
            encode_us_max: 0,
            dropped: 0,
        }
    }

    pub fn record(&mut self, encode_us: u64, dropped: bool) {
        if !enabled() {
            return;
        }
        self.frames += 1;
        self.encode_us_sum += encode_us;
        self.encode_us_max = self.encode_us_max.max(encode_us);
        if dropped {
            self.dropped += 1;
        }
        let elapsed = self.window_start.elapsed();
        if elapsed >= REPORT_INTERVAL {
            let fps = self.frames as f64 / elapsed.as_secs_f64();
            let avg_ms = (self.encode_us_sum as f64 / self.frames.max(1) as f64) / 1000.0;
            let max_ms = self.encode_us_max as f64 / 1000.0;
            eprintln!(
                "[remoters:encode] fps={fps:.1} enc_avg={avg_ms:.2}ms enc_max={max_ms:.2}ms queue_drop={}",
                self.dropped,
            );
            *self = Self::new();
        }
    }
}

pub struct ViewerStats {
    window_start: Instant,
    frames: u64,
    buffered_none: u64,
    dropped: u64,
    decode_us_sum: u64,
    decode_us_max: u64,
    decode_ring: SampleRing,
    ui_wait_us_sum: u64,
    ui_wait_us_max: u64,
    ui_wait_ring: SampleRing,
    ui_frames: u64,
}

impl ViewerStats {
    pub fn new() -> Self {
        Self {
            window_start: Instant::now(),
            frames: 0,
            buffered_none: 0,
            dropped: 0,
            decode_us_sum: 0,
            decode_us_max: 0,
            decode_ring: SampleRing::new(),
            ui_wait_us_sum: 0,
            ui_wait_us_max: 0,
            ui_wait_ring: SampleRing::new(),
            ui_frames: 0,
        }
    }

    pub fn record_drop(&mut self, count: u64) {
        if !enabled() || count == 0 {
            return;
        }
        self.dropped = self.dropped.saturating_add(count);
    }

    pub fn record_decode(&mut self, decode_elapsed: Duration, produced: bool) {
        if !enabled() {
            return;
        }
        let us = decode_elapsed.as_micros() as u64;
        self.frames += 1;
        self.decode_us_sum += us;
        self.decode_us_max = self.decode_us_max.max(us);
        self.decode_ring.push(us);
        if !produced {
            self.buffered_none += 1;
        }
    }

    pub fn record_present(&mut self, ui_wait: Duration, rtt: Duration) {
        if !enabled() {
            return;
        }
        let us = ui_wait.as_micros() as u64;
        self.ui_frames += 1;
        self.ui_wait_us_sum += us;
        self.ui_wait_us_max = self.ui_wait_us_max.max(us);
        self.ui_wait_ring.push(us);
        let elapsed = self.window_start.elapsed();
        if elapsed >= REPORT_INTERVAL {
            let fps = self.ui_frames as f64 / elapsed.as_secs_f64();
            let dec_avg = (self.decode_us_sum as f64 / self.frames.max(1) as f64) / 1000.0;
            let dec_p95 = self.decode_ring.p95_ms();
            let dec_max = self.decode_us_max as f64 / 1000.0;
            let ui_avg = (self.ui_wait_us_sum as f64 / self.ui_frames.max(1) as f64) / 1000.0;
            let ui_p95 = self.ui_wait_ring.p95_ms();
            let ui_max = self.ui_wait_us_max as f64 / 1000.0;
            eprintln!(
                "[remoters:viewer] fps={fps:.1} dec_avg={dec_avg:.2}ms dec_p95={dec_p95:.2}ms dec_max={dec_max:.2}ms \
                 dec_none={} ui_wait_avg={ui_avg:.2}ms ui_wait_p95={ui_p95:.2}ms ui_wait_max={ui_max:.2}ms \
                 drop={} rtt={:.2}ms",
                self.buffered_none,
                self.dropped,
                rtt.as_secs_f64() * 1000.0,
            );
            *self = Self::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use remoters_core::{
        session::TransportStats,
        video::{Codec, Format},
    };

    use super::{LiveViewerMetrics, SampleRing, format_bitrate, format_byte_rate, format_latency};

    #[test]
    fn live_viewer_metrics_computes_window_rates_and_decays_when_idle() {
        let t0 = Instant::now();
        let metrics = LiveViewerMetrics::new_at(t0);
        metrics.set_format(Format {
            codec: Codec::H264,
            width: 3024,
            height: 1900,
            frames_per_second: 60,
            hdr: false,
        });
        metrics.record_transport(TransportStats {
            rx_bytes: 1_000,
            tx_bytes: 200,
            rtt: Duration::from_millis(8),
            lost_packets: 1,
        });

        for _ in 0..30 {
            metrics.record_video_frame(20_000);
            metrics.record_decode(Duration::from_millis(2));
            metrics.record_queue_wait(Duration::from_millis(1));
            metrics.record_e2e(1_500, Duration::from_millis(8), Duration::from_millis(3));
            metrics.record_present();
        }
        metrics.record_decode_queue_drop(2);
        metrics.record_pacer_drop(1);
        metrics.record_slot_overwrite();
        metrics.record_transport(TransportStats {
            rx_bytes: 601_000,
            tx_bytes: 12_200,
            rtt: Duration::from_millis(12),
            lost_packets: 2,
        });
        // Transport updates wait for the window rollover instead of flickering per sample.
        assert!((metrics.snapshot_at(t0 + Duration::from_millis(50)).rtt_ms - 8.0).abs() < 0.01);

        let warmup = metrics.snapshot_at(t0 + Duration::from_millis(500));
        assert_eq!(warmup.codec, "H.264");
        assert_eq!(warmup.width, 3024);
        assert_eq!(warmup.height, 1900);
        assert!((warmup.fps - 60.0).abs() < 0.01);
        assert!((warmup.video_bps - 9_600_000.0).abs() < 1.0);
        assert!((warmup.net_rx_bytes_per_sec - 1_200_000.0).abs() < 1.0);
        assert!((warmup.net_tx_bytes_per_sec - 24_000.0).abs() < 1.0);
        assert!((warmup.rtt_ms - 12.0).abs() < 0.01);
        assert!((warmup.rtt_p95_ms - 12.0).abs() < 0.01);
        assert!((warmup.encode_ms - 1.5).abs() < 0.01);
        assert!((warmup.encode_p95_ms - 1.5).abs() < 0.01);
        assert!((warmup.decode_ms - 2.0).abs() < 0.01);
        assert!((warmup.decode_p95_ms - 2.0).abs() < 0.01);
        assert!((warmup.queue_ms - 1.0).abs() < 0.01);
        assert!((warmup.queue_p95_ms - 1.0).abs() < 0.01);
        // E2E = 1.5ms host + (8ms RTT / 2) + 3ms viewer = 8.5ms
        assert!((warmup.e2e_ms - 8.5).abs() < 0.01);
        assert!((warmup.e2e_p95_ms - 8.5).abs() < 0.01);
        assert_eq!(warmup.jitter_ms, 0.0);
        assert_eq!(warmup.lost_packets, 2);
        assert_eq!(warmup.dropped_decode_queue, 2);
        assert_eq!(warmup.dropped_pacer, 1);
        assert_eq!(warmup.dropped_slot_overwrite, 1);
        assert_eq!(warmup.total_dropped_frames(), 4);

        let rolled = metrics.snapshot_at(t0 + Duration::from_secs(1));
        assert!((rolled.fps - 30.0).abs() < 0.01);
        assert!((rolled.video_bps - 4_800_000.0).abs() < 1.0);

        metrics.record_transport(TransportStats {
            rx_bytes: 601_000,
            tx_bytes: 12_200,
            rtt: Duration::from_millis(15),
            lost_packets: 3,
        });
        let idle = metrics.snapshot_at(t0 + Duration::from_secs(2));
        assert_eq!(idle.fps, 0.0);
        assert_eq!(idle.video_bps, 0.0);
        assert_eq!(idle.net_rx_bytes_per_sec, 0.0);
        assert!((idle.rtt_ms - 15.0).abs() < 0.01);
        assert_eq!(idle.lost_packets, 3);
        assert_eq!(idle.total_dropped_frames(), 4);
    }

    #[test]
    fn sample_ring_tracks_rolling_p95_and_jitter_across_wraparound() {
        let mut ring = SampleRing::new();
        assert_eq!(ring.p95_ms(), 0.0);
        assert_eq!(ring.jitter_ms(), 0.0);

        // 19 samples at 10ms + 1 spike at 30ms -> p95 is 10ms (19th of 20),
        // then adding a second 30ms spike pushes p95 to 30ms.
        for _ in 0..19 {
            ring.push(10_000);
        }
        ring.push(30_000);
        assert!((ring.p95_ms() - 10.0).abs() < 0.01);
        ring.push(30_000);
        assert!((ring.p95_ms() - 30.0).abs() < 0.01);

        // Alternating 8ms and 12ms after wraparound yields 4.0ms consecutive jitter
        // and 12.0ms p95 without retaining stale 30ms spikes.
        for i in 0..200 {
            ring.push(if i % 2 == 0 { 8_000 } else { 12_000 });
        }
        assert!((ring.p95_ms() - 12.0).abs() < 0.01);
        assert!((ring.jitter_ms() - 4.0).abs() < 0.01);
    }

    #[test]
    fn live_viewer_metrics_reports_per_stage_p95_and_e2e_jitter() {
        let t0 = Instant::now();
        let metrics = LiveViewerMetrics::new_at(t0);
        metrics.record_transport(TransportStats {
            rx_bytes: 0,
            tx_bytes: 0,
            rtt: Duration::from_millis(6),
            lost_packets: 0,
        });

        // 18 steady frames + 2 latency spikes so p95 reflects the spike while avg stays lower.
        for i in 0..20u32 {
            let spike = i >= 18;
            let host_us = if spike { 6_000 } else { 1_000 };
            let decode = Duration::from_millis(if spike { 5 } else { 2 });
            let queue = Duration::from_millis(if spike { 4 } else { 1 });
            let viewer_elapsed = decode + queue;
            metrics.record_decode(decode);
            metrics.record_queue_wait(queue);
            metrics.record_e2e(host_us, Duration::from_millis(6), viewer_elapsed);
            metrics.record_present();
        }
        let snap = metrics.snapshot_at(t0 + Duration::from_secs(1));
        assert!((snap.encode_ms - 1.5).abs() < 0.01);
        assert!((snap.encode_p95_ms - 6.0).abs() < 0.01);
        assert!((snap.decode_ms - 2.3).abs() < 0.01);
        assert!((snap.decode_p95_ms - 5.0).abs() < 0.01);
        assert!((snap.queue_ms - 1.3).abs() < 0.01);
        assert!((snap.queue_p95_ms - 4.0).abs() < 0.01);
        // Steady E2E = 1 + 3 + 3 = 7ms; spike E2E = 6 + 3 + 9 = 18ms -> avg = 8.1ms, p95 = 18ms.
        assert!((snap.e2e_ms - 8.1).abs() < 0.01);
        assert!((snap.e2e_p95_ms - 18.0).abs() < 0.01);
        // Single transition 7ms -> 18ms across 19 intervals = 11 / 19 ms jitter.
        assert!((snap.jitter_ms - (11.0 / 19.0)).abs() < 0.02);
    }

    #[test]
    fn rate_and_latency_formatters_scale_units() {
        assert_eq!(format_bitrate(0.0), "0 kbps");
        assert_eq!(format_bitrate(640_000.0), "640 kbps");
        assert_eq!(format_bitrate(8_400_000.0), "8.4 Mbps");

        assert_eq!(format_byte_rate(0.0), "0 B/s");
        assert_eq!(format_byte_rate(512.0), "512 B/s");
        assert_eq!(format_byte_rate(12_800.0), "12.5 KB/s");
        assert_eq!(format_byte_rate(2_097_152.0), "2.0 MB/s");

        assert_eq!(format_latency(0.0), "—");
        assert_eq!(format_latency(0.4), "< 1 ms");
        assert_eq!(format_latency(8.24), "8.2 ms");
    }

    #[test]
    fn live_viewer_metrics_tracks_present_intervals_and_stutters_ignoring_idle_gaps() {
        let t0 = Instant::now();
        let metrics = LiveViewerMetrics::new_at(t0);
        let mut t = t0;
        // Baseline 120 Hz active frames (~8.33 ms spacing) plus one 24 ms stutter.
        for i in 0..20 {
            let step = if i == 10 {
                Duration::from_millis(24)
            } else {
                Duration::from_micros(8_333)
            };
            t += step;
            metrics.record_present_interval(t, 120);
            metrics.record_present();
        }
        // An idle desktop pause (> 250 ms) must not poison present intervals or stutters.
        t += Duration::from_millis(400);
        metrics.record_present_interval(t, 120);
        metrics.record_present_queue_state(2, 3);

        let snap = metrics.snapshot_at(t0 + Duration::from_secs(1));
        assert_eq!(snap.present_stutters, 1);
        assert_eq!(snap.present_queue_depth, 2);
        assert_eq!(snap.jitter_buffer_target_frames, 3);
        assert!((snap.present_interval_max_ms - 24.0).abs() < 0.05);
        assert!(snap.present_interval_p95_ms >= 8.3 && snap.present_interval_p95_ms <= 24.05);
    }
}
