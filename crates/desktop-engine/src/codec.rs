use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use remoters_core::{
    session::{CODEC_BIT_AV1, CODEC_BIT_H264, CODEC_BIT_HEVC, CodecPreference, negotiate_codec},
    video::{Codec, Format, MAX_FPS, MAX_LONG_EDGE, MAX_SHORT_EDGE},
};

#[cfg(target_os = "macos")]
mod apple;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "macos")]
pub use apple::Decoder;
#[cfg(target_os = "linux")]
pub use linux::{CursorDetector, Decoder, Encoder};
#[cfg(target_os = "macos")]
pub use macos::{CursorDetector, Encoder};
#[cfg(target_os = "windows")]
pub use windows::{CursorDetector, Decoder, Encoder};

const FPS: u16 = 60;

pub const MIN_BITRATE_MBPS: u16 = 5;
pub const MAX_BITRATE_MBPS: u16 = 150;
pub const MIN_BITRATE_BPS: u32 = 5_000_000;
pub const MAX_BITRATE_BPS: u32 = 150_000_000;

/// Polling cadence for host-side Adaptive Bitrate (ABR).
pub const ABR_POLL_INTERVAL: Duration = Duration::from_millis(200);
const ABR_BACKOFF_COOLDOWN: Duration = Duration::from_millis(200);
const ABR_RECOVERY_HOLD: Duration = Duration::from_millis(1_500);
const ABR_BACKOFF_NUM: f64 = 85.0;
const ABR_BACKOFF_DEN: f64 = 100.0;
const ABR_RECOVERY_RATE_PER_SEC: f64 = 0.20;
const ABR_RECOVERY_MIN_ADDITIVE_BPS_PER_SEC: f64 = 2_000_000.0;
const ABR_MIN_APPLY_STEP_BPS: u32 = 5_000_000;
const ABR_RECOVERY_APPLY_INTERVAL: Duration = Duration::from_secs(1);
const ABR_SLOW_START_TRIGGER_BPS: u32 = 35_000_000;
const ABR_SLOW_START_INITIAL_CAP_BPS: u32 = 30_000_000;
const ABR_SLOW_START_HOLD: Duration = Duration::from_millis(400);
const ABR_SLOW_START_APPLY_INTERVAL: Duration = Duration::from_millis(400);
const ABR_SLOW_START_RATE_PER_SEC: f64 = 0.45;
const ABR_SLOW_START_MIN_ADDITIVE_BPS_PER_SEC: f64 = 12_500_000.0;
const ABR_RTT_INFLATION_MIN: Duration = Duration::from_millis(25);
const ABR_MIN_RTT_WINDOW: Duration = Duration::from_secs(15);
const ABR_HYSTERESIS_TICKS: u8 = 2;
const ABR_MIN_LOST_PACKETS: u64 = 5;
const ABR_LOSS_RATE_NUM: u64 = 3;
const ABR_LOSS_RATE_DEN: u64 = 100;
const ABR_FEC_PROTECTED_MIN_LOST_PACKETS: u64 = 10;
const ABR_FEC_PROTECTED_LOSS_RATE_NUM: u64 = 10;
const ABR_FEC_PROTECTED_LOSS_RATE_DEN: u64 = 100;
const ABR_EST_PACKET_BYTES: u64 = 1200;
const ABR_HEAVY_DROPS_THRESHOLD: u64 = 4;
const ABR_SEVERE_QUEUING_DELAY_MS: f32 = 35.0;

#[derive(Clone)]
pub struct BitrateControl(Arc<AtomicU32>);

impl BitrateControl {
    pub(crate) fn from_raw(raw: Arc<AtomicU32>) -> Self {
        Self(raw)
    }

    #[allow(dead_code)]
    pub fn set(&self, mbps: Option<u16>) {
        self.0
            .store(encode_bitrate_override(mbps), Ordering::Release);
    }

    pub fn set_bps(&self, bps: Option<u32>) {
        self.0.store(encode_bitrate_bps(bps), Ordering::Release);
    }

    #[allow(dead_code)]
    pub fn raw(&self) -> Arc<AtomicU32> {
        self.0.clone()
    }
}

/// Attaches the shared Coherence GPU Atlas bridge to the active host encoder
/// (active on Windows WGC per-window Atlas capture; no-op on other platforms).
pub fn attach_coherence_atlas(
    encoder: &Encoder,
    bridge: Arc<crate::coherence_atlas::CoherenceAtlasBridge>,
) {
    #[cfg(target_os = "windows")]
    {
        encoder.attach_coherence_atlas(bridge);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (encoder, bridge);
    }
}

/// Triggers encoder loss recovery by emitting an immediate IDR keyframe on all
/// platforms so QUIC viewers (`synchronized = false`) resynchronize in 1 RTT.
pub fn request_loss_recovery(encoder: &Encoder) {
    encoder.keyframe_trigger().request();
}

/// Returns `true` when the active hardware encoder supports Reference Frame
/// Invalidation (Windows and Linux NVENC with driver support).
pub fn encoder_supports_rfi(encoder: &Encoder) -> bool {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        encoder.supports_rfi()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = encoder;
        false
    }
}

/// Requests Reference Frame Invalidation (RFI) after `last_good_seq` on encoders
/// that support it, returning `true` if dispatched to RFI or `false` if the caller
/// should fall back to an IDR keyframe.
pub fn request_rfi_recovery(encoder: &Encoder, last_good_seq: u64) -> bool {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        if encoder.supports_rfi() {
            encoder.rfi_trigger().request_rfi(last_good_seq);
            return true;
        }
        false
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (encoder, last_good_seq);
        false
    }
}

/// Two-window per-peer baseline minimum RTT tracker used by host ABR to detect
/// queueing/bufferbloat delay inflation while adapting to route changes.
#[derive(Clone, Copy, Debug, Default)]
pub struct PeerRttBaseline {
    baseline_min: Option<Duration>,
    window_min: Option<Duration>,
    window_started: Option<Instant>,
}

impl PeerRttBaseline {
    /// Incorporates a lower non-zero minimum RTT observed at the transport layer
    /// (e.g. between 200 ms ABR polls) without breaking the 15 s route-shift window.
    pub fn observe_min(&mut self, min_rtt: Duration, now: Instant) {
        if min_rtt.is_zero() {
            return;
        }
        match self.window_started {
            None => {
                self.baseline_min = Some(min_rtt);
                self.window_min = Some(min_rtt);
                self.window_started = Some(now);
            }
            Some(_) => {
                self.baseline_min =
                    Some(self.baseline_min.map_or(min_rtt, |prev| prev.min(min_rtt)));
                self.window_min = Some(self.window_min.map_or(min_rtt, |prev| prev.min(min_rtt)));
            }
        }
    }

    pub fn observe_is_inflated(&mut self, rtt: Duration, now: Instant) -> bool {
        if rtt.is_zero() {
            return false;
        }
        match self.window_started {
            None => {
                self.baseline_min = Some(rtt);
                self.window_min = Some(rtt);
                self.window_started = Some(now);
                return false;
            }
            Some(started) if now.saturating_duration_since(started) >= ABR_MIN_RTT_WINDOW => {
                self.baseline_min = self.window_min.or(Some(rtt));
                self.window_min = Some(rtt);
                self.window_started = Some(now);
            }
            Some(_) => {}
        }
        let min_rtt = self.baseline_min.map_or(rtt, |prev| prev.min(rtt));
        self.baseline_min = Some(min_rtt);
        self.window_min = Some(self.window_min.map_or(rtt, |prev| prev.min(rtt)));

        let delta = rtt.saturating_sub(min_rtt);
        let threshold = ABR_RTT_INFLATION_MIN.max(min_rtt);
        delta >= threshold
    }

    #[cfg(test)]
    pub fn baseline_min(&self) -> Option<Duration> {
        self.baseline_min
    }
}

/// Aggregated congestion signals sampled across active viewers for one ABR tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AbrSignal {
    pub rtt_inflated: bool,
    pub tx_bytes_delta: u64,
    pub lost_packets_delta: u64,
    pub queue_drops_delta: u64,
    pub congestion_events_delta: u64,
    pub datagram_backlog_congested: bool,
    pub fec_erased_delta: u64,
    pub fec_recovered_delta: u64,
    pub udp_video_active: bool,
    pub delay_congested: bool,
    pub queuing_delay_ms: f32,
}

impl AbrSignal {
    /// Returns `true` when raw UDP GCC delay-gradient feedback reports severe
    /// sustained queuing delay (>= 35 ms), warranting immediate ABR backoff.
    pub const fn is_delay_severely_congested(&self) -> bool {
        self.delay_congested && self.queuing_delay_ms >= ABR_SEVERE_QUEUING_DELAY_MS
    }

    /// Returns `true` when packet loss exceeds what 0-RTT adaptive FEC cleanly absorbs:
    /// - 2+ unrecoverable FEC erasures in a single tick immediately indicate true loss;
    /// - when FEC recovered every lost packet cleanly with no RTT inflation or send backlog,
    ///   require >= 10 packets AND >= 10% loss before backing off;
    /// - otherwise back off at >= 5 lost packets AND >= 3% estimated loss rate.
    pub const fn is_loss_congested(&self) -> bool {
        if self.fec_erased_delta >= 2 {
            return true;
        }
        let est_sent = self.tx_bytes_delta / ABR_EST_PACKET_BYTES;
        let est_sent_packets = if est_sent == 0 { 1 } else { est_sent };
        if self.fec_recovered_delta > 0
            && self.fec_erased_delta == 0
            && !self.rtt_inflated
            && !self.datagram_backlog_congested
            && !self.delay_congested
        {
            return self.lost_packets_delta >= ABR_FEC_PROTECTED_MIN_LOST_PACKETS
                && self
                    .lost_packets_delta
                    .saturating_mul(ABR_FEC_PROTECTED_LOSS_RATE_DEN)
                    >= est_sent_packets.saturating_mul(ABR_FEC_PROTECTED_LOSS_RATE_NUM);
        }
        self.lost_packets_delta >= ABR_MIN_LOST_PACKETS
            && self.lost_packets_delta.saturating_mul(ABR_LOSS_RATE_DEN)
                >= est_sent_packets.saturating_mul(ABR_LOSS_RATE_NUM)
    }

    /// Returns `true` for severe single-window congestion that warrants immediate backoff
    /// without waiting for 2-tick hysteresis (>= 3% loss, >= 4 dropped frames in 200 ms,
    /// or severe raw-UDP queuing delay >= 35 ms).
    pub const fn is_severely_congested(&self) -> bool {
        self.is_loss_congested()
            || self.queue_drops_delta >= ABR_HEAVY_DROPS_THRESHOLD
            || self.is_delay_severely_congested()
    }

    /// Returns `true` when any ABR congestion signal (severe or soft) is present on this tick.
    ///
    /// Standalone QUIC `congestion_events_delta` is intentionally excluded because Quinn
    /// increments it on isolated single-packet losses that FEC recovers in 0-RTT.
    pub const fn is_congested(&self) -> bool {
        self.rtt_inflated
            || self.delay_congested
            || self.is_loss_congested()
            || self.queue_drops_delta > 0
            || self.datagram_backlog_congested
            || self.fec_erased_delta > 0
    }
}

/// Resolution-aware ABR minimum bitrate floor so high-resolution streams never collapse
/// to unwatchable 4–5 Mbps bitrates under transient congestion.
pub fn abr_floor_bitrate(format: Format) -> u32 {
    let area = u32::from(format.width) * u32::from(format.height);
    if area > 4_000_000 {
        15_000_000
    } else if area > 2_500_000 {
        10_000_000
    } else {
        MIN_BITRATE_BPS
    }
}

/// Conservative initial bitrate used by host ABR before steady-state convergence.
///
/// Manual overrides start immediately at the requested cap. High-target Auto streams
/// (`> 35 Mbps`, such as 4K@60/120 Hz) begin at a conservative 30 Mbps probe rate
/// (clamped to at least the resolution floor) so the first-second IDR/frame burst does
/// not overload Wi-Fi queues before QUIC pacing and cwnd stabilize.
pub fn abr_initial_bitrate(format: Format, manual_override_mbps: Option<u16>) -> u32 {
    let auto_target_bps = target_bitrate(format).clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
    if let Some(mbps) = manual_override_mbps {
        return u32::from(mbps.clamp(MIN_BITRATE_MBPS, MAX_BITRATE_MBPS)) * 1_000_000;
    }
    let floor_bps = abr_floor_bitrate(format).min(auto_target_bps);
    if auto_target_bps > ABR_SLOW_START_TRIGGER_BPS {
        auto_target_bps
            .min(ABR_SLOW_START_INITIAL_CAP_BPS)
            .max(floor_bps)
    } else {
        auto_target_bps
    }
}

/// Host-side Adaptive Bitrate controller.
///
/// High-target Auto streams start with a conservative slow-start probe (30 Mbps) and
/// ramp smoothly up to the format ceiling (`max(+45%/s, +12.5 Mbps/s)` every 400 ms
/// after a 400 ms initial hold), exiting slow-start immediately upon reaching ceiling
/// or on the first confirmed congestion event. Steady-state ABR ignores isolated Wi-Fi
/// packet loss absorbed by 0-RTT FEC and single-tick jitter/keyframe bursts via 2-tick
/// (400 ms) hysteresis, backs off smoothly (`0.85x` per cooldown) on sustained congestion
/// or severe loss/drop spikes down to a resolution-aware floor, and recovers responsively
/// (`max(+20%/s, +2 Mbps/s)` after a 1.5 s stability hold).
#[derive(Clone, Debug)]
pub struct AbrController {
    floor_bps: u32,
    auto_target_bps: u32,
    manual_cap_bps: Option<u32>,
    current_bps: f64,
    applied_bps: u32,
    in_slow_start: bool,
    slow_start_started_at: Instant,
    last_tick_at: Instant,
    last_backoff_at: Option<Instant>,
    last_congestion_at: Option<Instant>,
    last_recovery_apply_at: Option<Instant>,
    consecutive_rtt_ticks: u8,
    consecutive_backlog_ticks: u8,
    consecutive_drop_ticks: u8,
    consecutive_delay_ticks: u8,
}

impl AbrController {
    pub fn new(format: Format, manual_override_mbps: Option<u16>, now: Instant) -> Self {
        let auto_target_bps = target_bitrate(format).clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
        let manual_cap_bps = manual_override_mbps
            .map(|m| u32::from(m.clamp(MIN_BITRATE_MBPS, MAX_BITRATE_MBPS)) * 1_000_000);
        let initial_bps = abr_initial_bitrate(format, manual_override_mbps);
        let in_slow_start = manual_cap_bps.is_none() && initial_bps < auto_target_bps;
        Self {
            floor_bps: abr_floor_bitrate(format),
            auto_target_bps,
            manual_cap_bps,
            current_bps: f64::from(initial_bps),
            applied_bps: initial_bps,
            in_slow_start,
            slow_start_started_at: now,
            last_tick_at: now,
            last_backoff_at: None,
            last_congestion_at: None,
            last_recovery_apply_at: None,
            consecutive_rtt_ticks: 0,
            consecutive_backlog_ticks: 0,
            consecutive_drop_ticks: 0,
            consecutive_delay_ticks: 0,
        }
    }

    fn min_apply_step_bps(applied_bps: u32) -> u32 {
        ABR_MIN_APPLY_STEP_BPS.max(applied_bps / 10)
    }

    pub fn ceiling_bps(&self) -> u32 {
        self.manual_cap_bps.unwrap_or(self.auto_target_bps)
    }

    pub fn floor_bps(&self) -> u32 {
        self.floor_bps.min(self.ceiling_bps())
    }

    #[cfg(test)]
    pub fn current_bps(&self) -> u32 {
        self.current_bps.round() as u32
    }

    #[cfg(test)]
    pub fn in_slow_start(&self) -> bool {
        self.in_slow_start
    }

    pub fn applied_bps(&self) -> u32 {
        self.applied_bps
    }

    pub fn manual_override_mbps(&self) -> Option<u16> {
        self.manual_cap_bps.map(|bps| (bps / 1_000_000) as u16)
    }

    #[cfg(test)]
    pub fn manual_cap_bps(&self) -> Option<u32> {
        self.manual_cap_bps
    }

    /// Applies a viewer/user manual bitrate override (`Some(mbps)`) as the ABR
    /// ceiling, or clears it (`None`) to return to the format auto target.
    /// Returns the immediate bitrate (bps) to push to `BitrateControl`.
    pub fn set_manual_override(&mut self, mbps: Option<u16>, now: Instant) -> u32 {
        if mbps.is_none() && self.manual_cap_bps.is_none() {
            // Already in Auto mode: keep current rate and slow-start state intact
            // so redundant Auto requests neither collapse nor bypass slow-start.
            return self.applied_bps;
        }
        self.last_tick_at = now;
        self.last_recovery_apply_at = None;
        self.consecutive_rtt_ticks = 0;
        self.consecutive_backlog_ticks = 0;
        self.consecutive_drop_ticks = 0;
        self.consecutive_delay_ticks = 0;
        match mbps {
            Some(mbps) => {
                let cap = u32::from(mbps.clamp(MIN_BITRATE_MBPS, MAX_BITRATE_MBPS)) * 1_000_000;
                self.manual_cap_bps = Some(cap);
                self.in_slow_start = false;
                self.current_bps = f64::from(cap);
                self.applied_bps = cap;
                self.last_congestion_at = None;
                self.last_backoff_at = None;
                cap
            }
            None => {
                self.manual_cap_bps = None;
                let ceiling = self.ceiling_bps();
                let floor = self.floor_bps();
                let recently_congested = self
                    .last_congestion_at
                    .is_some_and(|t| now.saturating_duration_since(t) < ABR_RECOVERY_HOLD);
                let prev = (self.current_bps.round() as u32).clamp(floor, ceiling);
                if prev >= ceiling {
                    // Already running cleanly at/above Auto ceiling: switch straight to
                    // ceiling without triggering a slow-start drop.
                    self.in_slow_start = false;
                    self.current_bps = f64::from(ceiling);
                    self.applied_bps = ceiling;
                    ceiling
                } else {
                    // Returning from a lower manual cap or backed-off rate: hold the proven
                    // rate (>= floor) and probe up smoothly if clean, or recover via steady
                    // ABR after the stability hold if recently congested.
                    self.in_slow_start = !recently_congested;
                    if self.in_slow_start {
                        self.slow_start_started_at = now;
                    }
                    self.current_bps = f64::from(prev);
                    self.applied_bps = prev;
                    prev
                }
            }
        }
    }

    /// Advances the ABR state machine for one poll interval and returns
    /// `Some(new_bps)` whenever the encoder bitrate should be updated.
    pub fn update(&mut self, signal: AbrSignal, now: Instant) -> Option<u32> {
        let dt = now.saturating_duration_since(self.last_tick_at);
        self.last_tick_at = now;
        let floor = self.floor_bps();
        let ceiling = self.ceiling_bps();

        self.consecutive_rtt_ticks = if signal.rtt_inflated {
            self.consecutive_rtt_ticks.saturating_add(1)
        } else {
            0
        };
        self.consecutive_backlog_ticks = if signal.datagram_backlog_congested {
            self.consecutive_backlog_ticks.saturating_add(1)
        } else {
            0
        };
        self.consecutive_drop_ticks = if signal.queue_drops_delta > 0 {
            self.consecutive_drop_ticks.saturating_add(1)
        } else {
            0
        };
        self.consecutive_delay_ticks = if signal.delay_congested {
            self.consecutive_delay_ticks.saturating_add(1)
        } else {
            0
        };

        let confirmed_congestion = signal.is_severely_congested()
            || self.consecutive_rtt_ticks >= ABR_HYSTERESIS_TICKS
            || self.consecutive_backlog_ticks >= ABR_HYSTERESIS_TICKS
            || self.consecutive_drop_ticks >= ABR_HYSTERESIS_TICKS
            || self.consecutive_delay_ticks >= ABR_HYSTERESIS_TICKS;

        if confirmed_congestion {
            self.in_slow_start = false;
            self.last_congestion_at = Some(now);
            let cooldown_elapsed = self
                .last_backoff_at
                .is_none_or(|t| now.saturating_duration_since(t) >= ABR_BACKOFF_COOLDOWN);
            if !cooldown_elapsed {
                return None;
            }
            let backed_off = ((self.current_bps * ABR_BACKOFF_NUM / ABR_BACKOFF_DEN).round()
                as u32)
                .clamp(floor, ceiling);
            self.current_bps = f64::from(backed_off);
            self.last_backoff_at = Some(now);
            self.last_recovery_apply_at = None;
            if backed_off != self.applied_bps
                && (backed_off == floor
                    || backed_off.abs_diff(self.applied_bps)
                        >= Self::min_apply_step_bps(self.applied_bps))
            {
                self.applied_bps = backed_off;
                return Some(backed_off);
            }
            return None;
        }

        // Single-tick soft signal (isolated RTT blip, momentary keyframe backlog, or
        // 1–3 frame hiccup): hold steady without backing off or ramping up on this tick.
        if signal.is_congested() {
            return None;
        }

        if self.in_slow_start {
            if now.saturating_duration_since(self.slow_start_started_at) < ABR_SLOW_START_HOLD {
                return None;
            }
        } else if self
            .last_congestion_at
            .is_some_and(|t| now.saturating_duration_since(t) < ABR_RECOVERY_HOLD)
        {
            return None;
        }

        if ((self.current_bps.round() as u32) < ceiling || self.applied_bps < ceiling)
            && !dt.is_zero()
        {
            let (rate_per_sec, min_add_bps_per_sec, apply_interval) = if self.in_slow_start {
                (
                    ABR_SLOW_START_RATE_PER_SEC,
                    ABR_SLOW_START_MIN_ADDITIVE_BPS_PER_SEC,
                    ABR_SLOW_START_APPLY_INTERVAL,
                )
            } else {
                (
                    ABR_RECOVERY_RATE_PER_SEC,
                    ABR_RECOVERY_MIN_ADDITIVE_BPS_PER_SEC,
                    ABR_RECOVERY_APPLY_INTERVAL,
                )
            };
            if (self.current_bps.round() as u32) < ceiling {
                let dt_secs = dt.as_secs_f64();
                let mult_next = self.current_bps * (1.0 + rate_per_sec * dt_secs);
                let add_next = self.current_bps + min_add_bps_per_sec * dt_secs;
                self.current_bps = mult_next.max(add_next).min(f64::from(ceiling));
            }
            let candidate = (self.current_bps.round() as u32).clamp(floor, ceiling);
            let step_met = candidate == ceiling
                || candidate.abs_diff(self.applied_bps)
                    >= Self::min_apply_step_bps(self.applied_bps);
            let interval_elapsed = self
                .last_recovery_apply_at
                .is_none_or(|t| now.saturating_duration_since(t) >= apply_interval);
            if candidate != self.applied_bps && step_met && interval_elapsed {
                self.applied_bps = candidate;
                self.last_recovery_apply_at = Some(now);
                if candidate >= ceiling {
                    self.in_slow_start = false;
                }
                return Some(candidate);
            }
        } else if self.in_slow_start && self.applied_bps >= ceiling {
            self.in_slow_start = false;
        }
        None
    }
}

/// Computes capture-to-encode-complete host latency in microseconds from 100ns
/// QPC timestamps, floored at `encode_us` to avoid under-reporting on clock edge
/// cases.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn host_latency_us_from_100ns(
    encode_complete_100ns: i64,
    capture_arrived_100ns: i64,
    encode_us: u32,
) -> u32 {
    let delta_us = (encode_complete_100ns
        .saturating_sub(capture_arrived_100ns)
        .max(0)
        / 10)
        .min(i64::from(u32::MAX)) as u32;
    delta_us.max(encode_us)
}

#[derive(Clone)]
pub struct CursorControl(Arc<AtomicBool>);

impl CursorControl {
    pub(crate) fn from_raw(raw: Arc<AtomicBool>) -> Self {
        Self(raw)
    }

    pub fn set_embedded(&self, embedded: bool) {
        self.0.store(embedded, Ordering::Release);
    }

    #[allow(dead_code)]
    pub fn is_embedded(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Converts packed 32-bit RGBA pixel data to BGRA for GPUI's `RenderImage`.
pub fn rgba_bytes_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = rgba.to_vec();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    bgra
}

/// Returns `true` when every pixel in an RGBA buffer has `alpha == 0`.
#[allow(dead_code)]
pub fn is_fully_transparent_rgba(rgba: &[u8]) -> bool {
    rgba.chunks_exact(4).all(|px| px[3] == 0)
}

/// Scales an RGBA cursor bitmap and hotspot to `(target_w, target_h)` using nearest-neighbor sampling.
pub fn scale_cursor_rgba(
    width: u16,
    height: u16,
    hotspot_x: u16,
    hotspot_y: u16,
    rgba: &[u8],
    target_w: u16,
    target_h: u16,
) -> (u16, u16, u16, u16, Vec<u8>) {
    let expected = usize::from(width) * usize::from(height) * 4;
    if width == 0 || height == 0 || rgba.len() < expected {
        return (1, 1, 0, 0, vec![0, 0, 0, 0]);
    }
    let dst_w = target_w.max(1);
    let dst_h = target_h.max(1);
    if dst_w == width && dst_h == height {
        return (
            width,
            height,
            hotspot_x.min(width - 1),
            hotspot_y.min(height - 1),
            rgba[..expected].to_vec(),
        );
    }
    let src_w = u32::from(width);
    let src_h = u32::from(height);
    let out_w = u32::from(dst_w);
    let out_h = u32::from(dst_h);
    let mut out = vec![0u8; (out_w * out_h * 4) as usize];
    for dy in 0..out_h {
        let sy = ((dy * src_h) / out_h).min(src_h - 1);
        for dx in 0..out_w {
            let sx = ((dx * src_w) / out_w).min(src_w - 1);
            let si = ((sy * src_w + sx) * 4) as usize;
            let di = ((dy * out_w + dx) * 4) as usize;
            out[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
        }
    }
    let scaled_hx = ((u32::from(hotspot_x.min(width - 1)) * out_w) / src_w).min(out_w - 1) as u16;
    let scaled_hy = ((u32::from(hotspot_y.min(height - 1)) * out_h) / src_h).min(out_h - 1) as u16;
    (dst_w, dst_h, scaled_hx, scaled_hy, out)
}

/// Proportionally scales an RGBA cursor bitmap and hotspot so neither side exceeds `max_dim`.
#[allow(dead_code)]
pub fn downscale_cursor_rgba(
    width: u32,
    height: u32,
    hx: u32,
    hy: u32,
    rgba: &[u8],
    max_dim: u16,
) -> (u16, u16, u16, u16, Vec<u8>) {
    let max_d = u32::from(max_dim.max(1));
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().map(|h| w * h * 4))
        .unwrap_or(0);
    if width == 0 || height == 0 || rgba.len() < expected {
        return (1, 1, 0, 0, vec![0, 0, 0, 0]);
    }
    let Ok(w16) = u16::try_from(width) else {
        return (1, 1, 0, 0, vec![0, 0, 0, 0]);
    };
    let Ok(h16) = u16::try_from(height) else {
        return (1, 1, 0, 0, vec![0, 0, 0, 0]);
    };
    let hx16 = hx.min(width - 1) as u16;
    let hy16 = hy.min(height - 1) as u16;
    if width <= max_d && height <= max_d {
        return scale_cursor_rgba(w16, h16, hx16, hy16, rgba, w16, h16);
    }
    let scale = (f64::from(max_d) / f64::from(width)).min(f64::from(max_d) / f64::from(height));
    let dst_w = ((f64::from(width) * scale).round() as u32).clamp(1, max_d) as u16;
    let dst_h = ((f64::from(height) * scale).round() as u32).clamp(1, max_d) as u16;
    scale_cursor_rgba(w16, h16, hx16, hy16, rgba, dst_w, dst_h)
}

pub(crate) fn encode_bitrate_override(mbps: Option<u16>) -> u32 {
    mbps.map_or(0, |m| {
        u32::from(m.clamp(MIN_BITRATE_MBPS, MAX_BITRATE_MBPS))
    })
}

pub(crate) fn encode_bitrate_bps(bps: Option<u32>) -> u32 {
    bps.map_or(0, |b| b.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS))
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn decode_bitrate_override(raw: u32) -> Option<u16> {
    if raw == 0 {
        None
    } else if raw >= 1_000_000 {
        let mbps = ((u64::from(raw) + 500_000) / 1_000_000)
            .clamp(u64::from(MIN_BITRATE_MBPS), u64::from(MAX_BITRATE_MBPS));
        Some(mbps as u16)
    } else {
        u16::try_from(raw).ok().filter(|&m| m > 0)
    }
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn effective_bitrate_from_raw(format: Format, raw: u32) -> u32 {
    if raw == 0 {
        target_bitrate(format)
    } else if raw >= 1_000_000 {
        raw.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
    } else {
        effective_bitrate(format, u16::try_from(raw).ok())
    }
}

pub fn supports_av1_encode() -> bool {
    #[cfg(target_os = "macos")]
    {
        false
    }
    #[cfg(target_os = "windows")]
    {
        windows::supports_av1_hardware_encoder()
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_av1_encoder()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn supports_av1_decode() -> bool {
    #[cfg(target_os = "macos")]
    {
        apple::supports_av1_hardware_decoder()
    }
    #[cfg(target_os = "windows")]
    {
        windows::supports_av1_hardware_decoder()
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_av1_decoder()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn supports_hevc_encode() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(target_os = "windows")]
    {
        windows::supports_hevc_hardware_encoder()
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_hevc_encoder()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn supports_hevc_decode() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(target_os = "windows")]
    {
        windows::supports_hevc_hardware_decoder()
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_hevc_decoder()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn supports_hdr_encode() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_hdr_encoder()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn supports_hdr_decode() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        false
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub fn host_supported_codec_mask() -> u8 {
    codec_mask_from_flags(supports_av1_encode(), supports_hevc_encode())
}

static RUNTIME_DISABLED_VIEWER_DECODE_CODECS: AtomicU8 = AtomicU8::new(0);

/// Records that the local viewer decoder failed before producing a frame for `codec`,
/// so subsequent `CodecPreference::Auto` attempts skip it and fall back cleanly.
/// Returns `true` if this call newly disabled `codec`.
pub fn mark_viewer_decode_codec_unsupported(codec: Codec) -> bool {
    let bit = match codec {
        Codec::H264 => return false,
        Codec::Hevc => CODEC_BIT_HEVC,
        Codec::Av1 => CODEC_BIT_AV1,
    };
    let prev = RUNTIME_DISABLED_VIEWER_DECODE_CODECS.fetch_or(bit, Ordering::AcqRel);
    (prev & bit) == 0
}

pub fn viewer_supported_codec_mask() -> u8 {
    let probed = codec_mask_from_flags(supports_av1_decode(), supports_hevc_decode());
    let disabled = RUNTIME_DISABLED_VIEWER_DECODE_CODECS.load(Ordering::Acquire);
    apply_runtime_decode_disable_mask(probed, disabled)
}

const fn apply_runtime_decode_disable_mask(mask: u8, disabled: u8) -> u8 {
    (mask & !disabled) | CODEC_BIT_H264
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct VideoCropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn resolve_decoded_crop_rect(
    coded_width: u32,
    coded_height: u32,
    aperture: Option<VideoCropRect>,
    expected_size: Option<(u32, u32)>,
) -> VideoCropRect {
    if let Some(crop) = aperture
        && crop.width > 0
        && crop.height > 0
        && crop.x.saturating_add(crop.width) <= coded_width
        && crop.y.saturating_add(crop.height) <= coded_height
    {
        return crop;
    }
    if let Some((exp_w, exp_h)) = expected_size
        && exp_w > 0
        && exp_h > 0
        && exp_w <= coded_width
        && exp_h <= coded_height
        && (coded_width - exp_w) < 16
        && (coded_height - exp_h) < 16
    {
        return VideoCropRect {
            x: 0,
            y: 0,
            width: exp_w,
            height: exp_h,
        };
    }
    VideoCropRect {
        x: 0,
        y: 0,
        width: coded_width,
        height: coded_height,
    }
}

const fn codec_mask_from_flags(av1: bool, hevc: bool) -> u8 {
    CODEC_BIT_H264 | if hevc { CODEC_BIT_HEVC } else { 0 } | if av1 { CODEC_BIT_AV1 } else { 0 }
}

pub fn resolve_host_codec(preference: CodecPreference, viewer_supported_mask: u8) -> Codec {
    negotiate_codec(
        preference,
        viewer_supported_mask,
        host_supported_codec_mask(),
    )
}

pub fn resolve_hdr_enabled(codec: Codec, requested_hdr: bool) -> bool {
    resolve_hdr_enabled_with(codec, requested_hdr, supports_hdr_encode())
}

const fn resolve_hdr_enabled_with(
    codec: Codec,
    requested_hdr: bool,
    hdr_encode_supported: bool,
) -> bool {
    requested_hdr && hdr_encode_supported && matches!(codec, Codec::Hevc | Codec::Av1)
}

#[allow(dead_code)]
pub fn resolve_viewer_codec_preference(preference: CodecPreference) -> CodecPreference {
    resolve_viewer_codec_preference_with(preference, supports_av1_decode(), supports_hevc_decode())
}

#[allow(dead_code)]
fn resolve_viewer_codec_preference_with(
    preference: CodecPreference,
    av1_decode_supported: bool,
    hevc_decode_supported: bool,
) -> CodecPreference {
    match preference {
        CodecPreference::Auto => {
            if av1_decode_supported {
                CodecPreference::Av1
            } else if hevc_decode_supported {
                CodecPreference::Hevc
            } else {
                CodecPreference::H264
            }
        }
        other => other,
    }
}

pub fn desktop_format(monitor: &xcap::Monitor, new_virtual: bool) -> Result<Format> {
    desktop_format_with(monitor, new_virtual, Codec::H264, None)
}

pub fn desktop_format_with(
    monitor: &xcap::Monitor,
    new_virtual: bool,
    codec: Codec,
    max_fps: Option<u16>,
) -> Result<Format> {
    desktop_format_with_hdr(monitor, new_virtual, codec, max_fps, false)
}

pub fn desktop_format_with_hdr(
    monitor: &xcap::Monitor,
    new_virtual: bool,
    codec: Codec,
    max_fps: Option<u16>,
    hdr: bool,
) -> Result<Format> {
    // A newly plugged display can briefly report the OS placeholder mode.
    let (width, height) = if new_virtual {
        (3840, 2160)
    } else {
        capture_dimensions(monitor)?
    };
    let mut fps = if new_virtual {
        FPS
    } else {
        crate::platform::display::monitor_refresh_hz(monitor)
            .map(|hz| hz.clamp(FPS, MAX_FPS))
            .unwrap_or(FPS)
    };
    if let Some(cap) = max_fps {
        fps = fps.min(cap.clamp(30, MAX_FPS));
    }
    display_format_with_fps_codec_and_hdr(width, height, fps, codec, hdr)
}

pub fn virtual_format(width: u32, height: u32, frames_per_second: u16) -> Result<Format> {
    virtual_format_with(width, height, frames_per_second, Codec::H264)
}

pub fn virtual_format_with(
    width: u32,
    height: u32,
    frames_per_second: u16,
    codec: Codec,
) -> Result<Format> {
    virtual_format_with_hdr(width, height, frames_per_second, codec, false)
}

pub fn virtual_format_with_hdr(
    width: u32,
    height: u32,
    frames_per_second: u16,
    codec: Codec,
    hdr: bool,
) -> Result<Format> {
    display_format_with_fps_codec_and_hdr(
        width,
        height,
        frames_per_second.clamp(30, MAX_FPS),
        codec,
        hdr,
    )
}

pub fn capture_dimensions(monitor: &xcap::Monitor) -> Result<(u32, u32)> {
    let dimensions = (monitor.width()?, monitor.height()?);
    // XCap returns logical screen points on macOS and Linux, and device pixels on Windows.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let dimensions = {
        let scale = match monitor.scale_factor()? {
            factor if factor.is_finite() && factor >= 1.0 => factor,
            _ => 1.0,
        };
        (
            (dimensions.0 as f32 * scale).round() as u32,
            (dimensions.1 as f32 * scale).round() as u32,
        )
    };
    Ok(dimensions)
}

#[cfg(test)]
fn display_format(width: u32, height: u32) -> Result<Format> {
    display_format_with_fps_codec_and_hdr(width, height, FPS, Codec::H264, false)
}

fn display_format_with_fps_codec_and_hdr(
    width: u32,
    height: u32,
    frames_per_second: u16,
    codec: Codec,
    hdr: bool,
) -> Result<Format> {
    ensure!(
        width >= 2 && height >= 2,
        "The display has invalid dimensions."
    );
    let limits = if width >= height {
        (MAX_LONG_EDGE, MAX_SHORT_EDGE)
    } else {
        (MAX_SHORT_EDGE, MAX_LONG_EDGE)
    };
    let scale = (f64::from(limits.0) / f64::from(width))
        .min(f64::from(limits.1) / f64::from(height))
        .min(1.0);
    let dimension = |pixels| ((f64::from(pixels) * scale).floor() as u16).max(2) & !1;
    let format = Format {
        codec,
        width: dimension(width),
        height: dimension(height),
        frames_per_second,
        hdr,
    };
    format.validate()?;
    Ok(format)
}

pub fn target_bitrate(format: Format) -> u32 {
    let area = u32::from(format.width) * u32::from(format.height);
    let at_sixty: u64 = match area {
        0..=2_073_600 => 20_000_000,
        2_073_601..=3_686_400 => 35_000_000,
        _ => 50_000_000,
    };
    let fps = u64::from(format.frames_per_second);
    let scaled = if fps <= 60 {
        at_sixty * fps / 60
    } else {
        // High-refresh desktop updates are mostly incremental; scale modestly above 60 FPS
        // to keep per-frame burst sizes small over Wi-Fi LANs.
        at_sixty + at_sixty * 45 * (fps - 60) / (100 * 60)
    };
    scaled.clamp(u64::from(MIN_BITRATE_BPS), u64::from(MAX_BITRATE_BPS)) as u32
}

pub fn effective_bitrate(format: Format, override_mbps: Option<u16>) -> u32 {
    match override_mbps {
        Some(mbps) => u32::from(mbps.clamp(5, 150)) * 1_000_000,
        None => target_bitrate(format),
    }
}

#[cfg(test)]
mod tests {
    use remoters_core::{
        session::{CODEC_BIT_H264, CodecPreference, negotiate_codec},
        video::{Codec, Format},
    };

    use super::{
        codec_mask_from_flags, display_format, effective_bitrate, resolve_hdr_enabled_with,
        resolve_viewer_codec_preference_with, target_bitrate, virtual_format_with,
        virtual_format_with_hdr,
    };

    #[test]
    fn keeps_native_pixels_until_the_4k_capture_limit() {
        for (source, expected) in [
            ((1920, 1080), (1920, 1080)),
            ((2560, 1440), (2560, 1440)),
            ((3840, 2160), (3840, 2160)),
            ((2160, 3840), (2160, 3840)),
            ((5120, 2880), (3840, 2160)),
        ] {
            let format = display_format(source.0, source.1).unwrap();
            assert_eq!((format.width, format.height), expected);
            assert!(!format.hdr);
        }
    }

    #[test]
    fn raises_auto_bitrates_for_sharp_desktop_streaming() {
        let fhd_60 = Format {
            codec: Codec::Hevc,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        assert_eq!(target_bitrate(fhd_60), 20_000_000);

        let qhd_60 = Format {
            codec: Codec::Hevc,
            width: 2560,
            height: 1440,
            frames_per_second: 60,
            hdr: false,
        };
        assert_eq!(target_bitrate(qhd_60), 35_000_000);

        let uhd_60 = Format {
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            frames_per_second: 60,
            hdr: false,
        };
        assert_eq!(target_bitrate(uhd_60), 50_000_000);

        let retina_120 = Format {
            codec: Codec::Hevc,
            width: 3024,
            height: 1900,
            frames_per_second: 120,
            hdr: false,
        };
        assert_eq!(target_bitrate(retina_120), 72_500_000);

        let low_fps = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 1,
            hdr: false,
        };
        assert_eq!(target_bitrate(low_fps), 5_000_000);

        // Dual-mode high-refresh tiers scale smoothly above 120 Hz up to the LAN ceiling.
        let uhd_160 = virtual_format_with(3840, 2160, 160, Codec::Hevc).unwrap();
        assert_eq!(uhd_160.frames_per_second, 160);
        assert_eq!(target_bitrate(uhd_160), 87_500_000);

        let qhd_240 = virtual_format_with(2560, 1440, 240, Codec::Hevc).unwrap();
        assert_eq!(qhd_240.frames_per_second, 240);
        assert_eq!(target_bitrate(qhd_240), 82_250_000);

        let fhd_320 = virtual_format_with(1920, 1080, 320, Codec::Hevc).unwrap();
        assert_eq!(fhd_320.frames_per_second, 320);
        assert_eq!(target_bitrate(fhd_320), 59_000_000);

        let uhd_360 = virtual_format_with(3840, 2160, 360, Codec::Hevc).unwrap();
        assert_eq!(uhd_360.frames_per_second, 360);
        assert_eq!(target_bitrate(uhd_360), super::MAX_BITRATE_BPS);
    }

    #[test]
    fn effective_bitrate_applies_and_clamps_manual_overrides() {
        let format = virtual_format_with(2560, 1440, 60, Codec::Hevc).unwrap();
        assert_eq!(format.codec, Codec::Hevc);
        assert!(!format.hdr);
        assert_eq!(effective_bitrate(format, None), 35_000_000);
        assert_eq!(effective_bitrate(format, Some(80)), 80_000_000);
        assert_eq!(effective_bitrate(format, Some(1)), 5_000_000);
        assert_eq!(effective_bitrate(format, Some(300)), 150_000_000);

        let av1_hdr = virtual_format_with_hdr(3840, 2160, 120, Codec::Av1, true).unwrap();
        assert_eq!(av1_hdr.codec, Codec::Av1);
        assert!(av1_hdr.hdr);
    }

    #[test]
    fn resolves_av1_gt_hevc_gt_h264_and_hdr_across_device_profiles() {
        let rtx_5070_ti_host = codec_mask_from_flags(true, true);
        let mac_host = codec_mask_from_flags(false, true);
        let m4_viewer = codec_mask_from_flags(true, true);
        let m2_pro_viewer = codec_mask_from_flags(false, true);
        let h264_only = codec_mask_from_flags(false, false);
        assert_eq!(h264_only, CODEC_BIT_H264);

        // M4 viewer + RTX 5070 Ti host: Auto prefers AV1 > HEVC > H.264.
        assert_eq!(
            negotiate_codec(CodecPreference::Auto, m4_viewer, rtx_5070_ti_host),
            Codec::Av1
        );
        assert_eq!(
            negotiate_codec(CodecPreference::Av1, m4_viewer, rtx_5070_ti_host),
            Codec::Av1
        );
        assert_eq!(
            negotiate_codec(CodecPreference::Hevc, m4_viewer, rtx_5070_ti_host),
            Codec::Hevc
        );
        assert_eq!(
            negotiate_codec(CodecPreference::H264, m4_viewer, rtx_5070_ti_host),
            Codec::H264
        );

        // M2 Pro viewer (!av1_decode) + RTX 5070 Ti host (av1_encode): falls back to HEVC.
        assert_eq!(
            negotiate_codec(CodecPreference::Auto, m2_pro_viewer, rtx_5070_ti_host),
            Codec::Hevc
        );
        assert_eq!(
            negotiate_codec(CodecPreference::Av1, m2_pro_viewer, rtx_5070_ti_host),
            Codec::Hevc
        );

        // M4 viewer (av1_decode) + macOS host (!av1_encode): falls back to HEVC.
        assert_eq!(
            negotiate_codec(CodecPreference::Auto, m4_viewer, mac_host),
            Codec::Hevc
        );

        // H.264-only fallback on either side.
        assert_eq!(
            negotiate_codec(CodecPreference::Auto, h264_only, rtx_5070_ti_host),
            Codec::H264
        );
        assert_eq!(
            negotiate_codec(CodecPreference::Av1, m4_viewer, h264_only),
            Codec::H264
        );

        // Viewer Auto preference reflects AV1 > HEVC > H.264.
        assert_eq!(
            resolve_viewer_codec_preference_with(CodecPreference::Auto, true, true),
            CodecPreference::Av1
        );
        assert_eq!(
            resolve_viewer_codec_preference_with(CodecPreference::Auto, false, true),
            CodecPreference::Hevc
        );
        assert_eq!(
            resolve_viewer_codec_preference_with(CodecPreference::Auto, false, false),
            CodecPreference::H264
        );
        assert_eq!(
            resolve_viewer_codec_preference_with(CodecPreference::Hevc, true, false),
            CodecPreference::Hevc
        );
        assert_eq!(
            resolve_viewer_codec_preference_with(CodecPreference::H264, true, true),
            CodecPreference::H264
        );

        // HDR requires requested_hdr && supports_hdr_encode && HEVC/AV1.
        assert!(resolve_hdr_enabled_with(Codec::Av1, true, true));
        assert!(resolve_hdr_enabled_with(Codec::Hevc, true, true));
        assert!(!resolve_hdr_enabled_with(Codec::H264, true, true));
        assert!(!resolve_hdr_enabled_with(Codec::Av1, false, true));
        assert!(!resolve_hdr_enabled_with(Codec::Av1, true, false));
    }

    #[test]
    fn cursor_helpers_detect_transparency_swap_bgra_and_downscale_with_hotspot() {
        assert!(super::is_fully_transparent_rgba(&[
            255, 255, 255, 0, 10, 20, 30, 0
        ]));
        assert!(!super::is_fully_transparent_rgba(&[
            0, 0, 0, 0, 10, 20, 30, 1
        ]));

        assert_eq!(
            super::rgba_bytes_to_bgra(&[10, 20, 30, 40, 1, 2, 3, 255]),
            vec![30, 20, 10, 40, 3, 2, 1, 255]
        );

        let mut big = vec![0u8; 256 * 128 * 4];
        // Mark pixel at (128, 64) with distinct color
        let idx = (64 * 256 + 128) * 4;
        big[idx..idx + 4].copy_from_slice(&[12, 34, 56, 255]);
        let (w, h, hx, hy, scaled) = super::downscale_cursor_rgba(256, 128, 128, 64, &big, 128);
        assert_eq!((w, h, hx, hy), (128, 64, 64, 32));
        let sidx = (32 * 128 + 64) * 4;
        assert_eq!(&scaled[sidx..sidx + 4], &[12, 34, 56, 255]);

        let small = vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255];
        // Identity pass-through clamps out-of-range hotspots.
        let (iw, ih, ihx, ihy, ident) = super::scale_cursor_rgba(2, 2, 9, 5, &small, 2, 2);
        assert_eq!((iw, ih, ihx, ihy), (2, 2, 1, 1));
        assert_eq!(ident, small);

        // Upscaling preserves pixel sampling and scales hotspot proportionally.
        let (uw, uh, uhx, uhy, up) = super::scale_cursor_rgba(2, 2, 1, 1, &small, 4, 4);
        assert_eq!((uw, uh, uhx, uhy), (4, 4, 2, 2));
        let uidx = (3 * 4 + 3) * 4;
        assert_eq!(&up[uidx..uidx + 4], &[10, 11, 12, 255]);
    }

    #[test]
    fn bitrate_raw_encoding_supports_exact_bps_and_legacy_mbps() {
        let format = virtual_format_with(2560, 1440, 60, Codec::Hevc).unwrap();
        assert_eq!(super::effective_bitrate_from_raw(format, 0), 35_000_000);
        assert_eq!(
            super::effective_bitrate_from_raw(format, super::encode_bitrate_override(Some(25))),
            25_000_000
        );
        let raw_bps = super::encode_bitrate_bps(Some(17_350_000));
        assert_eq!(
            super::effective_bitrate_from_raw(format, raw_bps),
            17_350_000
        );
        // Legacy Mbps decoder rounds bps cleanly for Linux callers.
        assert_eq!(super::decode_bitrate_override(raw_bps), Some(17));
        assert_eq!(
            super::decode_bitrate_override(super::encode_bitrate_bps(Some(17_600_000))),
            Some(18)
        );
        assert_eq!(
            super::effective_bitrate_from_raw(format, super::encode_bitrate_bps(Some(1_000_000))),
            super::MIN_BITRATE_BPS
        );
        assert_eq!(
            super::effective_bitrate_from_raw(format, super::encode_bitrate_bps(Some(250_000_000))),
            super::MAX_BITRATE_BPS
        );
    }

    #[test]
    fn abr_backs_off_on_sustained_congestion_recovers_responsively_and_clamps_bounds() {
        use std::time::{Duration, Instant};

        let format = virtual_format_with(3840, 2160, 60, Codec::Hevc).unwrap(); // 50 Mbps target, 15 Mbps floor
        let t_start = Instant::now();
        let mut abr = super::AbrController::new(format, None, t_start);
        assert_eq!(abr.ceiling_bps(), 50_000_000);
        assert_eq!(abr.floor_bps(), 15_000_000);
        assert_eq!(abr.applied_bps(), 30_000_000);
        assert!(abr.in_slow_start());

        // Clean warm-up completes slow-start probe to the 50 Mbps ceiling.
        let mut t0 = t_start;
        for _ in 0..10 {
            t0 += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), t0);
        }
        assert_eq!(abr.applied_bps(), 50_000_000);
        assert!(!abr.in_slow_start());

        // Severe loss (>= 5 packets AND >= 3% loss rate) triggers immediate 0.85x backoff (50 -> 42.5 Mbps).
        let t1 = t0 + Duration::from_millis(200);
        let next = abr.update(
            super::AbrSignal {
                tx_bytes_delta: 1_250_000, // ~1,041 packets
                lost_packets_delta: 40,    // ~3.8% loss
                ..Default::default()
            },
            t1,
        );
        assert_eq!(next, Some(42_500_000));
        assert_eq!(abr.applied_bps(), 42_500_000);

        // A second severe tick inside the 200 ms cooldown does not double-drop.
        let t1_fast = t1 + Duration::from_millis(50);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    queue_drops_delta: 4,
                    ..Default::default()
                },
                t1_fast,
            ),
            None
        );
        assert_eq!(abr.applied_bps(), 42_500_000);

        // Repeated sustained RTT inflation ticks drive bitrate down to the 15 Mbps 4K floor and clamp.
        let mut now = t1;
        for _ in 0..30 {
            now += Duration::from_millis(200);
            abr.update(
                super::AbrSignal {
                    rtt_inflated: true,
                    ..Default::default()
                },
                now,
            );
        }
        assert_eq!(abr.applied_bps(), 15_000_000);
        assert_eq!(abr.current_bps(), 15_000_000);

        // Further congestion at the floor stays clamped and does not emit redundant updates.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    tx_bytes_delta: 375_000, // ~312 packets
                    lost_packets_delta: 20,  // ~6.4% loss
                    ..Default::default()
                },
                now,
            ),
            None
        );
        assert_eq!(abr.applied_bps(), 15_000_000);

        // Clean ticks during the 1.5 s stability hold do not ramp prematurely.
        let congestion_end = now;
        for _ in 0..7 {
            now += Duration::from_millis(200);
            assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        }
        assert_eq!(abr.applied_bps(), 15_000_000);

        // After the 1.5 s hold, clean ticks ramp responsively (~+20%/s, at least +2 Mbps/s).
        now = congestion_end + Duration::from_millis(1_600);
        let _ = abr.update(super::AbrSignal::default(), now);
        let before_ramp = abr.current_bps();
        for _ in 0..5 {
            now += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), now);
        }
        let after_1s = abr.current_bps();
        assert!(
            after_1s >= before_ramp + 2_000_000 && after_1s <= (before_ramp as f64 * 1.25) as u32,
            "expected responsive ~+20%/s (>= +2 Mbps/s) recovery, got {before_ramp} -> {after_1s}"
        );

        // Clean link recovers smoothly all the way back to the 50 Mbps ceiling within ~10 s.
        for _ in 0..50 {
            now += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), now);
        }
        assert_eq!(abr.applied_bps(), 50_000_000);
        assert_eq!(abr.current_bps(), 50_000_000);
    }

    #[test]
    fn abr_ignores_fec_absorbed_wifi_loss_without_queueing_delay() {
        use std::time::{Duration, Instant};

        let format = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(format, Some(100), t0);
        assert_eq!(abr.applied_bps(), 100_000_000);

        // 5% Wi-Fi packet loss fully recovered by FEC with no RTT inflation or backlog stays at 100 Mbps.
        let mut now = t0;
        for _ in 0..10 {
            now += Duration::from_millis(200);
            assert_eq!(
                abr.update(
                    super::AbrSignal {
                        tx_bytes_delta: 2_400_000, // 2,000 packets
                        lost_packets_delta: 100,   // 5% physical loss
                        fec_recovered_delta: 8,
                        fec_erased_delta: 0,
                        ..Default::default()
                    },
                    now,
                ),
                None
            );
        }
        assert_eq!(abr.applied_bps(), 100_000_000);

        // >= 10% packet loss even with FEC recovery triggers backoff immediately.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    tx_bytes_delta: 1_200_000, // 1,000 packets
                    lost_packets_delta: 110,   // 11% loss
                    fec_recovered_delta: 4,
                    fec_erased_delta: 0,
                    ..Default::default()
                },
                now,
            ),
            Some(85_000_000)
        );

        // >= 2 unrecoverable FEC erasures trigger immediate backoff even with small packet counts.
        now += Duration::from_millis(250);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    tx_bytes_delta: 1_200_000,
                    lost_packets_delta: 10,
                    fec_erased_delta: 2,
                    ..Default::default()
                },
                now,
            ),
            Some(72_250_000)
        );
    }

    #[test]
    fn abr_respects_manual_bitrate_override_as_ceiling() {
        use std::time::{Duration, Instant};

        let format = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap(); // 72.5 Mbps auto, 15 Mbps 4K floor
        let t0 = Instant::now();

        // Explicit low manual override (5 Mbps on 4K) clamps the floor below 15 Mbps and stays at 5 Mbps.
        let mut low_abr = super::AbrController::new(format, Some(5), t0);
        assert_eq!(low_abr.ceiling_bps(), 5_000_000);
        assert_eq!(low_abr.floor_bps(), 5_000_000);
        assert_eq!(low_abr.applied_bps(), 5_000_000);
        let mut now = t0;
        for _ in 0..20 {
            now += Duration::from_millis(200);
            assert_eq!(low_abr.update(super::AbrSignal::default(), now), None);
        }
        assert_eq!(low_abr.applied_bps(), 5_000_000);

        // Explicit 20 Mbps user cap on 4K never exceeds 20 Mbps, backs off on sustained congestion,
        // and recovers back to 20 Mbps.
        let mut abr = super::AbrController::new(format, Some(20), t0);
        assert_eq!(abr.manual_cap_bps(), Some(20_000_000));
        assert_eq!(abr.ceiling_bps(), 20_000_000);
        assert_eq!(abr.applied_bps(), 20_000_000);

        now = t0;
        for _ in 0..50 {
            now += Duration::from_millis(200);
            assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        }
        assert_eq!(abr.applied_bps(), 20_000_000);

        // Two consecutive ticks with minor drops confirm congestion and back off internally
        // (20 -> 17 Mbps, below the 5 Mbps encoder reconfig step); a third tick hits the
        // 15 Mbps 4K floor and applies immediately without spamming small reconfigs.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    queue_drops_delta: 1,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    queue_drops_delta: 1,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        assert_eq!(abr.current_bps(), 17_000_000);
        assert_eq!(abr.applied_bps(), 20_000_000);
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    queue_drops_delta: 1,
                    ..Default::default()
                },
                now,
            ),
            Some(15_000_000)
        );

        // Recovery climbs back up to the 20 Mbps user cap and stops there.
        for _ in 0..30 {
            now += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), now);
        }
        assert_eq!(abr.applied_bps(), 20_000_000);

        // Raising the manual override to 100 Mbps takes effect immediately and stays capped at 100 Mbps.
        now += Duration::from_millis(200);
        assert_eq!(abr.set_manual_override(Some(100), now), 100_000_000);
        assert_eq!(abr.ceiling_bps(), 100_000_000);
        assert_eq!(abr.applied_bps(), 100_000_000);
        now += Duration::from_millis(200);
        assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        assert_eq!(abr.applied_bps(), 100_000_000);

        // Returning to Auto restores the 72.5 Mbps 4K 120 Hz format ceiling.
        now += Duration::from_millis(200);
        assert_eq!(abr.set_manual_override(None, now), 72_500_000);
        assert_eq!(abr.manual_cap_bps(), None);
        assert_eq!(abr.ceiling_bps(), 72_500_000);
    }

    #[test]
    fn peer_rtt_baseline_detects_inflation_and_rebaselines_on_route_shift() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut baseline = super::PeerRttBaseline::default();
        // Zero RTT sample is ignored.
        assert!(!baseline.observe_is_inflated(Duration::ZERO, t0));
        assert_eq!(baseline.baseline_min(), None);

        // Establish 4 ms LAN baseline; normal Wi-Fi jitter spikes (+18 ms -> 22 ms) do not false-trigger.
        assert!(!baseline.observe_is_inflated(Duration::from_millis(4), t0));
        assert!(
            !baseline
                .observe_is_inflated(Duration::from_millis(22), t0 + Duration::from_millis(200))
        );

        // +25 ms bufferbloat spike (4 -> 29 ms) triggers inflation.
        assert!(
            baseline
                .observe_is_inflated(Duration::from_millis(29), t0 + Duration::from_millis(400))
        );

        // On higher-RTT WAN/VPN links (e.g. 40 ms min_rtt), threshold scales to max(25 ms, min_rtt) = 40 ms.
        let mut wan = super::PeerRttBaseline::default();
        assert!(!wan.observe_is_inflated(Duration::from_millis(40), t0));
        assert!(
            !wan.observe_is_inflated(Duration::from_millis(70), t0 + Duration::from_millis(200))
        );
        assert!(
            wan.observe_is_inflated(Duration::from_millis(80), t0 + Duration::from_millis(400))
        );

        // After the 15 s window rolls over on a permanently higher-RTT path (35 ms),
        // the baseline adapts so steady 35 ms is no longer flagged as congested.
        let t_shift = t0 + Duration::from_secs(16);
        let _ = baseline.observe_is_inflated(Duration::from_millis(35), t_shift);
        let t_settled = t_shift + Duration::from_secs(16);
        assert!(!baseline.observe_is_inflated(Duration::from_millis(35), t_settled));
        assert_eq!(baseline.baseline_min(), Some(Duration::from_millis(35)));
    }

    #[test]
    fn abr_ignores_isolated_congestion_events_and_applies_hysteresis_to_soft_signals() {
        use std::time::{Duration, Instant};

        let format = virtual_format_with(3840, 2160, 60, Codec::Hevc).unwrap(); // 50 Mbps auto
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(format, None, t0);

        // Standalone QUIC congestion_events_delta (fired on isolated single-packet losses)
        // must never trigger ABR backoff or block slow-start convergence to 50 Mbps.
        let mut now = t0;
        let mut prev_bps = abr.applied_bps();
        assert_eq!(prev_bps, 30_000_000);
        for _ in 0..10 {
            now += Duration::from_millis(200);
            if let Some(next_bps) = abr.update(
                super::AbrSignal {
                    congestion_events_delta: 3,
                    tx_bytes_delta: 1_250_000,
                    lost_packets_delta: 2, // ~0.2% loss, handled by FEC
                    ..Default::default()
                },
                now,
            ) {
                assert!(
                    next_bps > prev_bps,
                    "standalone congestion_events must never drop bitrate: {prev_bps} -> {next_bps}"
                );
                prev_bps = next_bps;
            }
        }
        assert_eq!(abr.applied_bps(), 50_000_000);
        assert!(!abr.in_slow_start());

        // Isolated 1-tick datagram backlog spike followed by clean tick is ignored by hysteresis.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    datagram_backlog_congested: true,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        now += Duration::from_millis(200);
        assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        assert_eq!(abr.applied_bps(), 50_000_000);

        // Two consecutive ticks (400 ms) of datagram backlog confirm congestion and trigger 0.85x backoff.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    datagram_backlog_congested: true,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    datagram_backlog_congested: true,
                    ..Default::default()
                },
                now,
            ),
            Some(42_500_000)
        );

        // Seeding PeerRttBaseline with a lower transport min_rtt lets elevated RTT (+25 ms)
        // detect inflation immediately, while still re-baselining after 15 s.
        let mut baseline = super::PeerRttBaseline::default();
        baseline.observe_min(Duration::from_millis(3), t0);
        assert!(!baseline.observe_is_inflated(Duration::from_millis(20), t0));
        assert!(baseline.observe_is_inflated(Duration::from_millis(28), t0));
        let t_shift = t0 + Duration::from_secs(16);
        let _ = baseline.observe_is_inflated(Duration::from_millis(30), t_shift);
        let t_settled = t_shift + Duration::from_secs(16);
        assert!(!baseline.observe_is_inflated(Duration::from_millis(30), t_settled));
        assert_eq!(baseline.baseline_min(), Some(Duration::from_millis(30)));
    }

    #[test]
    fn abr_4k_120hz_wifi_lan_simulation_stays_at_full_bitrate() {
        use std::time::{Duration, Instant};

        // 4K 120 Hz Auto mode -> 72.5 Mbps target (~1,812,500 B / ~1,510 packets per 200 ms).
        let format = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        assert_eq!(target_bitrate(format), 72_500_000);
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(format, None, t0);
        let mut rtt_baseline = super::PeerRttBaseline::default();
        rtt_baseline.observe_min(Duration::from_millis(3), t0);

        // Simulate 60 seconds (300 ticks @ 200 ms) of realistic Wi-Fi LAN 4K 120 Hz streaming:
        // - 0.2–0.5% isolated packet loss (3–8 lost packets per 200 ms out of ~1,510 packets)
        // - Frequent Quinn congestion_events triggered by isolated losses
        // - Occasional +18 ms Wi-Fi RTT jitter spikes (3 ms -> 21 ms)
        // - Occasional single-tick +30 ms Wi-Fi beacon jitter spike followed by clean RTT
        // - Periodic 120 KB keyframe bursts (well under the 256 KiB ABR backlog threshold)
        // - Rare isolated 1–2 frame hiccup (every 20 ticks, never consecutive)
        let mut now = t0;
        assert_eq!(abr.applied_bps(), 30_000_000);
        assert!(abr.in_slow_start());
        let mut prev_bps = abr.applied_bps();
        let mut reached_full_at: Option<Duration> = None;
        for tick in 0..300u64 {
            now += Duration::from_millis(200);
            let tx_bytes_delta = if tick % 10 == 0 {
                // Periodic 120 KB keyframe burst inside this 200 ms window.
                1_932_500
            } else {
                1_812_500
            };
            let lost_packets_delta = match tick % 5 {
                0 => 3, // ~0.20% loss
                1 => 7, // ~0.46% loss
                2 => 5, // ~0.33% loss
                3 => 1, // single packet loss
                _ => 0,
            };
            let congestion_events_delta = u64::from(lost_packets_delta > 0);
            let rtt = if tick % 17 == 0 {
                Duration::from_millis(33) // isolated single-tick +30 ms Wi-Fi spike
            } else if tick % 4 == 0 {
                Duration::from_millis(21) // +18 ms Wi-Fi jitter spike
            } else {
                Duration::from_millis(4)
            };
            let rtt_inflated = rtt_baseline.observe_is_inflated(rtt, now);
            let queue_drops_delta = if tick % 23 == 5 { 2 } else { 0 };
            // 120 KB keyframe burst never exceeds the 256 KiB backlog threshold.
            let datagram_backlog_congested = false;

            let signal = super::AbrSignal {
                rtt_inflated,
                tx_bytes_delta,
                lost_packets_delta,
                queue_drops_delta,
                congestion_events_delta,
                datagram_backlog_congested,
                ..Default::default()
            };
            let update = abr.update(signal, now);
            if reached_full_at.is_some() {
                assert_eq!(
                    update, None,
                    "ABR must not drop bitrate on healthy 4K 120 Hz Wi-Fi LAN (tick={tick}, signal={signal:?})"
                );
                assert_eq!(abr.applied_bps(), 72_500_000);
            } else if let Some(next_bps) = update {
                assert!(
                    next_bps > prev_bps,
                    "ABR must only probe upward during healthy slow-start (tick={tick}: {prev_bps} -> {next_bps})"
                );
                prev_bps = next_bps;
                if next_bps == 72_500_000 {
                    reached_full_at = Some(now.duration_since(t0));
                    assert!(!abr.in_slow_start());
                }
            }
        }
        let converged_in =
            reached_full_at.expect("4K 120 Hz Wi-Fi LAN should ramp to 72.5 Mbps cleanly");
        assert!(
            converged_in <= Duration::from_secs(4),
            "expected slow-start convergence within 4 s on healthy Wi-Fi LAN, got {converged_in:?}"
        );
        assert_eq!(abr.applied_bps(), 72_500_000);
    }

    #[test]
    fn abr_real_congestion_backs_off_to_resolution_floor_and_recovers_within_15s() {
        use std::time::{Duration, Instant};

        // Check resolution-aware floors across 4K, 1440p, and 1080p.
        let uhd_120 = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        let qhd_60 = virtual_format_with(2560, 1440, 60, Codec::Hevc).unwrap();
        let fhd_60 = virtual_format_with(1920, 1080, 60, Codec::Hevc).unwrap();
        assert_eq!(super::abr_floor_bitrate(uhd_120), 15_000_000);
        assert_eq!(super::abr_floor_bitrate(qhd_60), 10_000_000);
        assert_eq!(super::abr_floor_bitrate(fhd_60), 5_000_000);

        let t0 = Instant::now();
        let mut abr = super::AbrController::new(uhd_120, None, t0);
        let mut rtt_baseline = super::PeerRttBaseline::default();
        rtt_baseline.observe_min(Duration::from_millis(3), t0);
        assert_eq!(abr.applied_bps(), 30_000_000);
        assert!(abr.in_slow_start());

        // Phase 1: Sustained real congestion (5%+ loss, +40 ms RTT inflation, and heavy drops)
        // drives 4K 120 Hz smoothly down to its 15 Mbps resolution-aware floor.
        let mut now = t0;
        for tick in 0..20u64 {
            now += Duration::from_millis(200);
            let rtt_inflated = rtt_baseline.observe_is_inflated(Duration::from_millis(43), now);
            assert!(rtt_inflated);
            let signal = match tick % 3 {
                0 => super::AbrSignal {
                    tx_bytes_delta: 1_800_000, // ~1,500 packets
                    lost_packets_delta: 90,    // 6.0% loss
                    ..Default::default()
                },
                1 => super::AbrSignal {
                    rtt_inflated: true,
                    ..Default::default()
                },
                _ => super::AbrSignal {
                    queue_drops_delta: 5, // heavy drops in one 200 ms window
                    ..Default::default()
                },
            };
            let _ = abr.update(signal, now);
        }
        assert_eq!(abr.applied_bps(), 15_000_000);

        // Phase 2: Congestion clears. ABR recovers back to full 72.5 Mbps within 15 seconds.
        let clear_at = now;
        let mut recovered_at = None;
        for _ in 0..75 {
            now += Duration::from_millis(200);
            let _ = abr.update(
                super::AbrSignal {
                    tx_bytes_delta: 1_200_000,
                    lost_packets_delta: 2, // minor 0.2% background Wi-Fi loss does not stall recovery
                    ..Default::default()
                },
                now,
            );
            if abr.applied_bps() == 72_500_000 {
                recovered_at = Some(now.duration_since(clear_at));
                break;
            }
        }
        let recovery_time = recovered_at.expect("ABR should recover back to 72.5 Mbps within 15 s");
        assert!(
            recovery_time >= Duration::from_secs(6) && recovery_time <= Duration::from_secs(15),
            "expected 15 -> 72.5 Mbps recovery in ~6–15 s, got {recovery_time:?}"
        );
        assert_eq!(abr.applied_bps(), 72_500_000);
    }

    #[test]
    fn abr_coalesces_small_steps_and_rate_limits_recovery_applies() {
        use std::time::{Duration, Instant};

        let uhd_120 = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(uhd_120, None, t0);

        // Drive bitrate down to the 15 Mbps 4K floor under severe congestion.
        let mut now = t0;
        for _ in 0..20 {
            now += Duration::from_millis(200);
            let _ = abr.update(
                super::AbrSignal {
                    queue_drops_delta: 5,
                    ..Default::default()
                },
                now,
            );
        }
        assert_eq!(abr.applied_bps(), 15_000_000);

        // Recover back to 72.5 Mbps and assert every encoder reconfigure step is
        // >= max(5 Mbps, prev_applied / 10) (or hits ceiling) and at least 1.0 s apart.
        let mut prev_applied = abr.applied_bps();
        let mut last_apply_at: Option<Instant> = None;
        let mut applies = 0usize;
        for _ in 0..75 {
            now += Duration::from_millis(200);
            if let Some(next_bps) = abr.update(super::AbrSignal::default(), now) {
                applies += 1;
                let min_step = 5_000_000u32.max(prev_applied / 10);
                assert!(
                    next_bps == 72_500_000 || next_bps.abs_diff(prev_applied) >= min_step,
                    "recovery step too small: {prev_applied} -> {next_bps} (min_step={min_step})"
                );
                if let Some(prev_at) = last_apply_at {
                    assert!(
                        now.duration_since(prev_at) >= Duration::from_secs(1),
                        "recovery encoder reconfigs must be >= 1.0 s apart, got {:?}",
                        now.duration_since(prev_at)
                    );
                }
                prev_applied = next_bps;
                last_apply_at = Some(now);
            }
        }
        assert_eq!(abr.applied_bps(), 72_500_000);
        assert!(
            applies <= 10,
            "expected <= 10 encoder reconfigs across 15 -> 72.5 Mbps recovery, got {applies}"
        );
    }

    #[test]
    fn abr_auto_4k_120hz_slow_start_probes_conservatively_and_ramps_to_ceiling() {
        use std::time::{Duration, Instant};

        let uhd_120 = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        let uhd_60 = virtual_format_with(3840, 2160, 60, Codec::Hevc).unwrap();
        let qhd_60 = virtual_format_with(2560, 1440, 60, Codec::Hevc).unwrap();
        let fhd_60 = virtual_format_with(1920, 1080, 60, Codec::Hevc).unwrap();

        let t0 = Instant::now();
        // Lower-target formats (<= 35 Mbps) start directly at target without slow-start.
        let fhd_abr = super::AbrController::new(fhd_60, None, t0);
        assert_eq!(fhd_abr.applied_bps(), 20_000_000);
        assert!(!fhd_abr.in_slow_start());
        let qhd_abr = super::AbrController::new(qhd_60, None, t0);
        assert_eq!(qhd_abr.applied_bps(), 35_000_000);
        assert!(!qhd_abr.in_slow_start());

        // 4K@60 (50 Mbps) starts conservatively at 30 Mbps in slow-start.
        let uhd60_abr = super::AbrController::new(uhd_60, None, t0);
        assert_eq!(uhd60_abr.applied_bps(), 30_000_000);
        assert!(uhd60_abr.in_slow_start());

        // 4K@120 (72.5 Mbps) starts at 30 Mbps in slow-start, holds for 400 ms, then ramps
        // smoothly to 72.5 Mbps within ~2–4 s and exits slow-start cleanly.
        let mut abr = super::AbrController::new(uhd_120, None, t0);
        assert_eq!(abr.ceiling_bps(), 72_500_000);
        assert_eq!(abr.floor_bps(), 15_000_000);
        assert_eq!(abr.applied_bps(), 30_000_000);
        assert!(abr.in_slow_start());

        // Initial 200 ms tick is inside the 400 ms slow-start hold.
        let mut now = t0 + Duration::from_millis(200);
        assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        assert_eq!(abr.applied_bps(), 30_000_000);
        assert!(abr.in_slow_start());

        let mut prev_applied = abr.applied_bps();
        let mut last_apply_at: Option<Instant> = None;
        let mut reached_at: Option<Duration> = None;
        for _ in 0..25 {
            now += Duration::from_millis(200);
            if let Some(next_bps) = abr.update(super::AbrSignal::default(), now) {
                assert!(
                    next_bps > prev_applied,
                    "slow-start must ramp strictly upward: {prev_applied} -> {next_bps}"
                );
                let min_step = 5_000_000u32.max(prev_applied / 10);
                assert!(
                    next_bps == 72_500_000 || next_bps.abs_diff(prev_applied) >= min_step,
                    "slow-start step too small: {prev_applied} -> {next_bps}"
                );
                if let Some(prev_at) = last_apply_at {
                    assert!(
                        now.duration_since(prev_at) >= Duration::from_millis(400),
                        "slow-start applies must be >= 400 ms apart, got {:?}",
                        now.duration_since(prev_at)
                    );
                }
                prev_applied = next_bps;
                last_apply_at = Some(now);
                if next_bps == 72_500_000 {
                    reached_at = Some(now.duration_since(t0));
                    break;
                }
            }
        }
        let elapsed = reached_at.expect("4K@120 slow-start must reach 72.5 Mbps on a clean link");
        assert!(
            elapsed >= Duration::from_secs(2) && elapsed <= Duration::from_secs(4),
            "expected 30 -> 72.5 Mbps slow-start in 2–4 s, got {elapsed:?}"
        );
        assert!(!abr.in_slow_start());
        assert_eq!(abr.applied_bps(), 72_500_000);

        // Further clean ticks remain locked at ceiling.
        now += Duration::from_millis(200);
        assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        assert_eq!(abr.applied_bps(), 72_500_000);
    }

    #[test]
    fn abr_slow_start_exits_immediately_on_first_congestion_and_uses_steady_state() {
        use std::time::{Duration, Instant};

        let uhd_120 = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(uhd_120, None, t0);
        assert!(abr.in_slow_start());

        // Ramp partway through slow-start (~1.0 s -> ~42 Mbps).
        let mut now = t0;
        for _ in 0..5 {
            now += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), now);
        }
        assert!(abr.in_slow_start());
        let pre_congestion = abr.applied_bps();
        assert!(
            pre_congestion > 35_000_000 && pre_congestion < 60_000_000,
            "expected mid-probe bitrate, got {pre_congestion}"
        );

        // First confirmed congestion (2 unrecoverable FEC erasures) exits slow-start immediately
        // and applies 0.85x backoff into steady-state ABR.
        now += Duration::from_millis(200);
        let backed_off = abr
            .update(
                super::AbrSignal {
                    tx_bytes_delta: 1_200_000,
                    lost_packets_delta: 10,
                    fec_erased_delta: 2,
                    ..Default::default()
                },
                now,
            )
            .expect("first congestion mid-probe should back off immediately");
        assert!(!abr.in_slow_start());
        assert!(backed_off < pre_congestion);

        // Must obey steady-state 1.5 s recovery hold (not 400 ms slow-start hold).
        let congestion_at = now;
        for _ in 0..7 {
            now += Duration::from_millis(200);
            assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        }
        assert_eq!(abr.applied_bps(), backed_off);
        assert!(!abr.in_slow_start());

        // After the 1.5 s hold, recovery proceeds at steady-state cadence (>= 1.0 s between applies).
        now = congestion_at + Duration::from_millis(1_600);
        let mut last_apply_at: Option<Instant> = None;
        for _ in 0..45 {
            if let Some(next_bps) = abr.update(super::AbrSignal::default(), now) {
                assert!(!abr.in_slow_start());
                if let Some(prev_at) = last_apply_at {
                    assert!(
                        now.duration_since(prev_at) >= Duration::from_secs(1),
                        "steady-state recovery must wait >= 1.0 s between applies, got {:?}",
                        now.duration_since(prev_at)
                    );
                }
                last_apply_at = Some(now);
                if next_bps == 72_500_000 {
                    break;
                }
            }
            now += Duration::from_millis(200);
        }
        assert_eq!(abr.applied_bps(), 72_500_000);
    }

    #[test]
    fn abr_manual_override_transitions_stay_sane_with_slow_start() {
        use std::time::{Duration, Instant};

        let uhd_120 = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        let t0 = Instant::now();

        // Manual override starts immediately at the exact manual Mbps without slow-start.
        let mut manual = super::AbrController::new(uhd_120, Some(80), t0);
        assert_eq!(manual.applied_bps(), 80_000_000);
        assert_eq!(manual.ceiling_bps(), 80_000_000);
        assert!(!manual.in_slow_start());

        // Switching from high manual (80 Mbps) to Auto (72.5 Mbps) drops cleanly to ceiling
        // without collapsing to slow-start.
        let t1 = t0 + Duration::from_millis(200);
        assert_eq!(manual.set_manual_override(None, t1), 72_500_000);
        assert_eq!(manual.applied_bps(), 72_500_000);
        assert!(!manual.in_slow_start());

        // Redundant set_manual_override(None) while already running cleanly in Auto stays at 72.5 Mbps.
        let t2 = t1 + Duration::from_millis(200);
        assert_eq!(manual.set_manual_override(None, t2), 72_500_000);
        assert!(!manual.in_slow_start());

        // Switching from a low manual cap (20 Mbps) to Auto on a clean link holds 20 Mbps
        // and probes smoothly up to 72.5 Mbps instead of bursting immediately.
        let mut from_low = super::AbrController::new(uhd_120, Some(20), t0);
        assert_eq!(from_low.applied_bps(), 20_000_000);
        assert!(!from_low.in_slow_start());
        assert_eq!(from_low.set_manual_override(None, t1), 20_000_000);
        assert!(from_low.in_slow_start());
        let mut now = t1;
        for _ in 0..25 {
            now += Duration::from_millis(200);
            let _ = from_low.update(super::AbrSignal::default(), now);
        }
        assert_eq!(from_low.applied_bps(), 72_500_000);
        assert!(!from_low.in_slow_start());

        // Redundant set_manual_override(None) during active slow-start preserves slow-start progress.
        let mut probing = super::AbrController::new(uhd_120, None, t0);
        let mut p_now = t0;
        for _ in 0..3 {
            p_now += Duration::from_millis(200);
            let _ = probing.update(super::AbrSignal::default(), p_now);
        }
        let mid_probe = probing.applied_bps();
        assert!(mid_probe > 30_000_000 && mid_probe < 72_500_000);
        assert!(probing.in_slow_start());
        assert_eq!(probing.set_manual_override(None, p_now), mid_probe);
        assert!(probing.in_slow_start());
    }

    #[test]
    fn host_latency_from_100ns_measures_capture_to_encode_complete() {
        // 3.5ms capture-to-encode (35,000 * 100ns) with 1.2ms encode -> 3500us.
        assert_eq!(
            super::host_latency_us_from_100ns(1_035_000, 1_000_000, 1_200),
            3_500
        );
        // Clock skew / keepalive where delta < encode_us floors at encode_us.
        assert_eq!(
            super::host_latency_us_from_100ns(1_000_000, 1_005_000, 1_200),
            1_200
        );
    }

    #[test]
    fn abr_raw_udp_delay_gradient_drives_smooth_backoff_and_recovery() {
        use std::time::{Duration, Instant};

        let uhd_120 = virtual_format_with(3840, 2160, 120, Codec::Hevc).unwrap();
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(uhd_120, Some(80), t0);
        assert_eq!(abr.applied_bps(), 80_000_000);

        // Isolated single-tick soft delay congestion (12 ms queuing) holds steady via hysteresis.
        let mut now = t0 + Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    udp_video_active: true,
                    delay_congested: true,
                    queuing_delay_ms: 12.0,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        // Clearing on the next tick resets hysteresis without dropping bitrate.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    udp_video_active: true,
                    delay_congested: false,
                    queuing_delay_ms: 2.0,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        assert_eq!(abr.applied_bps(), 80_000_000);

        // Two consecutive ticks (400 ms) of soft delay congestion confirm congestion -> 0.85x backoff.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    udp_video_active: true,
                    delay_congested: true,
                    queuing_delay_ms: 22.0,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    udp_video_active: true,
                    delay_congested: true,
                    queuing_delay_ms: 25.0,
                    ..Default::default()
                },
                now,
            ),
            Some(68_000_000)
        );

        // Severe queuing spike (>= 35 ms) backs off immediately without waiting for hysteresis.
        now += Duration::from_millis(250);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    udp_video_active: true,
                    delay_congested: true,
                    queuing_delay_ms: 40.0,
                    ..Default::default()
                },
                now,
            ),
            Some(57_800_000)
        );

        // Once queuing clears, ABR recovers smoothly back to the 80 Mbps ceiling.
        for _ in 0..35 {
            now += Duration::from_millis(200);
            let _ = abr.update(
                super::AbrSignal {
                    udp_video_active: true,
                    delay_congested: false,
                    queuing_delay_ms: 1.5,
                    ..Default::default()
                },
                now,
            );
        }
        assert_eq!(abr.applied_bps(), 80_000_000);
    }

    #[test]
    fn runtime_decode_disable_mask_falls_back_from_av1_to_hevc_then_h264() {
        let all_supported = super::codec_mask_from_flags(true, true);
        let host_all = all_supported;
        assert_eq!(
            super::negotiate_codec(super::CodecPreference::Auto, all_supported, host_all),
            Codec::Av1
        );

        let no_av1 = super::apply_runtime_decode_disable_mask(all_supported, super::CODEC_BIT_AV1);
        assert_eq!(
            super::negotiate_codec(super::CodecPreference::Auto, no_av1, host_all),
            Codec::Hevc
        );

        let only_h264 = super::apply_runtime_decode_disable_mask(
            all_supported,
            super::CODEC_BIT_AV1 | super::CODEC_BIT_HEVC,
        );
        assert_eq!(only_h264, super::CODEC_BIT_H264);
        assert_eq!(
            super::negotiate_codec(super::CodecPreference::Auto, only_h264, host_all),
            Codec::H264
        );

        // H.264 can never be masked out even if its bit were passed in `disabled`.
        assert_eq!(
            super::apply_runtime_decode_disable_mask(all_supported, super::CODEC_BIT_H264)
                & super::CODEC_BIT_H264,
            super::CODEC_BIT_H264
        );
    }

    #[test]
    fn decoded_crop_rect_handles_aperture_macroblock_padding_and_resolutions() {
        use super::{VideoCropRect, resolve_decoded_crop_rect};

        // Explicit MFT display aperture (1920x1080 inside 1920x1088 macroblock buffer).
        assert_eq!(
            resolve_decoded_crop_rect(
                1920,
                1088,
                Some(VideoCropRect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                }),
                None,
            ),
            VideoCropRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );

        // No aperture reported, but coded height is 8px macroblock padding above negotiated height.
        assert_eq!(
            resolve_decoded_crop_rect(1920, 1088, None, Some((1920, 1080))),
            VideoCropRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );

        // Real resolution switch to 1280x720 or 2560x1440 must not falsely crop to old 1920x1080.
        assert_eq!(
            resolve_decoded_crop_rect(1280, 720, None, Some((1920, 1080))),
            VideoCropRect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            }
        );
        assert_eq!(
            resolve_decoded_crop_rect(2560, 1440, None, Some((1920, 1080))),
            VideoCropRect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            }
        );

        // Out-of-bounds aperture is safely ignored and falls back to coded bounds.
        assert_eq!(
            resolve_decoded_crop_rect(
                1920,
                1080,
                Some(VideoCropRect {
                    x: 16,
                    y: 0,
                    width: 1920,
                    height: 1080,
                }),
                None,
            ),
            VideoCropRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );
    }
}
