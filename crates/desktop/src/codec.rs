use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use remoters_core::{
    session::{CODEC_BIT_AV1, CODEC_BIT_H264, CODEC_BIT_HEVC, CodecPreference, negotiate_codec},
    video::{Codec, Format, MAX_LONG_EDGE, MAX_SHORT_EDGE},
};

#[cfg(target_os = "macos")]
mod apple;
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
const MAX_FPS: u16 = 120;

pub const MIN_BITRATE_MBPS: u16 = 5;
pub const MAX_BITRATE_MBPS: u16 = 150;
pub const MIN_BITRATE_BPS: u32 = 5_000_000;
pub const MAX_BITRATE_BPS: u32 = 150_000_000;

/// Polling cadence for host-side Adaptive Bitrate (ABR).
pub const ABR_POLL_INTERVAL: Duration = Duration::from_millis(200);
const ABR_BACKOFF_COOLDOWN: Duration = Duration::from_millis(200);
const ABR_RECOVERY_HOLD: Duration = Duration::from_secs(1);
const ABR_BACKOFF_NUM: f64 = 85.0;
const ABR_BACKOFF_DEN: f64 = 100.0;
const ABR_RECOVERY_RATE_PER_SEC: f64 = 0.05;
const ABR_MIN_APPLY_STEP_BPS: u32 = 250_000;
const ABR_RTT_INFLATION_MIN: Duration = Duration::from_millis(15);
const ABR_MIN_RTT_WINDOW: Duration = Duration::from_secs(15);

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

/// Triggers encoder loss recovery: prefers non-IDR reference invalidation or
/// intra-refresh wave where supported (NVENC on Windows), falling back to IDR.
pub fn request_loss_recovery(encoder: &Encoder) {
    #[cfg(target_os = "windows")]
    {
        encoder.keyframe_trigger().request_loss_recovery();
    }
    #[cfg(not(target_os = "windows"))]
    {
        encoder.keyframe_trigger().request();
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
        let threshold = ABR_RTT_INFLATION_MIN.max(min_rtt / 2);
        delta >= threshold
    }

    #[cfg(test)]
    pub fn baseline_min(&self) -> Option<Duration> {
        self.baseline_min
    }
}

/// Aggregated congestion signals sampled across active viewers for one ABR tick.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AbrSignal {
    pub rtt_inflated: bool,
    pub lost_packets_delta: u64,
    pub queue_drops_delta: u64,
    pub congestion_events_delta: u64,
    pub datagram_backlog_congested: bool,
}

impl AbrSignal {
    pub const fn is_congested(&self) -> bool {
        self.rtt_inflated
            || self.lost_packets_delta > 0
            || self.queue_drops_delta > 0
            || self.congestion_events_delta > 0
            || self.datagram_backlog_congested
    }
}

/// Host-side Adaptive Bitrate controller.
///
/// Reacts quickly (~0.85x within ~200 ms) to RTT inflation, packet loss deltas,
/// or per-peer queue drops, and recovers slowly (~+5%/s after a brief stability
/// hold) bounded between [`MIN_BITRATE_BPS`] and the format target or manual
/// user bitrate ceiling.
#[derive(Clone, Debug)]
pub struct AbrController {
    floor_bps: u32,
    auto_target_bps: u32,
    manual_cap_bps: Option<u32>,
    current_bps: f64,
    applied_bps: u32,
    last_tick_at: Instant,
    last_backoff_at: Option<Instant>,
    last_congestion_at: Option<Instant>,
}

impl AbrController {
    pub fn new(format: Format, manual_override_mbps: Option<u16>, now: Instant) -> Self {
        let auto_target_bps = target_bitrate(format).clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
        let manual_cap_bps = manual_override_mbps
            .map(|m| u32::from(m.clamp(MIN_BITRATE_MBPS, MAX_BITRATE_MBPS)) * 1_000_000);
        let initial_bps = manual_cap_bps.unwrap_or(auto_target_bps);
        Self {
            floor_bps: MIN_BITRATE_BPS,
            auto_target_bps,
            manual_cap_bps,
            current_bps: f64::from(initial_bps),
            applied_bps: initial_bps,
            last_tick_at: now,
            last_backoff_at: None,
            last_congestion_at: None,
        }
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

    pub fn applied_bps(&self) -> u32 {
        self.applied_bps
    }

    #[cfg(test)]
    pub fn manual_cap_bps(&self) -> Option<u32> {
        self.manual_cap_bps
    }

    /// Applies a viewer/user manual bitrate override (`Some(mbps)`) as the ABR
    /// ceiling, or clears it (`None`) to return to the format auto target.
    /// Returns the immediate bitrate (bps) to push to `BitrateControl`.
    pub fn set_manual_override(&mut self, mbps: Option<u16>, now: Instant) -> u32 {
        self.last_tick_at = now;
        match mbps {
            Some(mbps) => {
                let cap = u32::from(mbps.clamp(MIN_BITRATE_MBPS, MAX_BITRATE_MBPS)) * 1_000_000;
                self.manual_cap_bps = Some(cap);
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
                let next = if recently_congested {
                    (self.current_bps.round() as u32).clamp(floor, ceiling)
                } else {
                    ceiling
                };
                self.current_bps = f64::from(next);
                self.applied_bps = next;
                next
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

        if signal.is_congested() {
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
            if backed_off != self.applied_bps {
                self.applied_bps = backed_off;
                return Some(backed_off);
            }
            return None;
        }

        if self
            .last_congestion_at
            .is_some_and(|t| now.saturating_duration_since(t) < ABR_RECOVERY_HOLD)
        {
            return None;
        }

        if (self.current_bps.round() as u32) < ceiling && !dt.is_zero() {
            let growth = 1.0 + ABR_RECOVERY_RATE_PER_SEC * dt.as_secs_f64();
            self.current_bps = (self.current_bps * growth).min(f64::from(ceiling));
            let candidate = (self.current_bps.round() as u32).clamp(floor, ceiling);
            if candidate != self.applied_bps
                && (candidate == ceiling
                    || candidate.abs_diff(self.applied_bps) >= ABR_MIN_APPLY_STEP_BPS)
            {
                self.applied_bps = candidate;
                return Some(candidate);
            }
        }
        None
    }
}

/// Strategy chosen for a non-join packet-loss recovery request on hardware
/// encoders that support reference-picture invalidation or intra-refresh waves.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LossRecoveryAction {
    InvalidateRefFrames,
    IntraRefreshWave,
    ForceIdr,
}

/// Escalates repeated soft loss-recovery attempts to a hard `FORCEIDR` fallback
/// so a decoder that genuinely lost its DPB never stays corrupted.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LossRecoveryPolicy {
    last_soft_recovery: Option<Instant>,
    consecutive_soft: u8,
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
impl LossRecoveryPolicy {
    const ESCALATION_WINDOW: Duration = Duration::from_millis(600);
    const MAX_SOFT_ATTEMPTS: u8 = 2;

    pub(crate) fn decide(
        &mut self,
        now: Instant,
        supports_rpi: bool,
        supports_intra_refresh: bool,
    ) -> LossRecoveryAction {
        if self
            .last_soft_recovery
            .is_some_and(|t| now.saturating_duration_since(t) > Self::ESCALATION_WINDOW)
        {
            self.consecutive_soft = 0;
        }
        if self.consecutive_soft >= Self::MAX_SOFT_ATTEMPTS {
            self.record_idr();
            return LossRecoveryAction::ForceIdr;
        }
        if supports_rpi {
            self.consecutive_soft += 1;
            self.last_soft_recovery = Some(now);
            LossRecoveryAction::InvalidateRefFrames
        } else if supports_intra_refresh {
            self.consecutive_soft += 1;
            self.last_soft_recovery = Some(now);
            LossRecoveryAction::IntraRefreshWave
        } else {
            self.record_idr();
            LossRecoveryAction::ForceIdr
        }
    }

    pub(crate) fn record_idr(&mut self) {
        self.consecutive_soft = 0;
        self.last_soft_recovery = None;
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

pub fn viewer_supported_codec_mask() -> u8 {
    codec_mask_from_flags(supports_av1_decode(), supports_hevc_decode())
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
        match monitor.frequency() {
            Ok(hz) if hz.is_finite() && hz >= f32::from(FPS) => {
                (hz.round() as u16).clamp(FPS, MAX_FPS)
            }
            _ => FPS,
        }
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
    scaled.max(5_000_000) as u32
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
    fn abr_backs_off_quickly_recovers_slowly_and_clamps_floor_and_ceiling() {
        use std::time::{Duration, Instant};

        let format = virtual_format_with(3840, 2160, 60, Codec::Hevc).unwrap(); // 50 Mbps target
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(format, None, t0);
        assert_eq!(abr.ceiling_bps(), 50_000_000);
        assert_eq!(abr.applied_bps(), 50_000_000);

        // Loss event at t+200ms triggers immediate 0.85x backoff (50 -> 42.5 Mbps).
        let t1 = t0 + Duration::from_millis(200);
        let next = abr.update(
            super::AbrSignal {
                lost_packets_delta: 2,
                ..Default::default()
            },
            t1,
        );
        assert_eq!(next, Some(42_500_000));
        assert_eq!(abr.applied_bps(), 42_500_000);

        // A second congestion tick inside the 200ms cooldown does not double-drop.
        let t1_fast = t1 + Duration::from_millis(50);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    queue_drops_delta: 1,
                    ..Default::default()
                },
                t1_fast,
            ),
            None
        );
        assert_eq!(abr.applied_bps(), 42_500_000);

        // Repeated congestion ticks every 200ms drive bitrate down to the 5 Mbps floor and clamp.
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
        assert_eq!(abr.applied_bps(), super::MIN_BITRATE_BPS);
        assert_eq!(abr.current_bps(), super::MIN_BITRATE_BPS);

        // Further congestion at the floor stays clamped and does not emit redundant updates.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    lost_packets_delta: 5,
                    ..Default::default()
                },
                now,
            ),
            None
        );
        assert_eq!(abr.applied_bps(), super::MIN_BITRATE_BPS);

        // Clean ticks during the 1s stability hold do not ramp prematurely.
        let congestion_end = now;
        for _ in 0..4 {
            now += Duration::from_millis(200);
            assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        }
        assert_eq!(abr.applied_bps(), super::MIN_BITRATE_BPS);

        // After stability hold, clean ticks ramp slowly (~+5%/s).
        now = congestion_end + Duration::from_secs(1);
        let _ = abr.update(super::AbrSignal::default(), now);
        let before_ramp = abr.current_bps();
        for _ in 0..5 {
            now += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), now);
        }
        let after_1s = abr.current_bps();
        assert!(
            after_1s > before_ramp && after_1s <= (before_ramp as f64 * 1.08) as u32,
            "expected ~+5%/s slow recovery, got {before_ramp} -> {after_1s}"
        );

        // Prolonged clean link recovers smoothly and clamps at the 50 Mbps auto ceiling.
        for _ in 0..400 {
            now += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), now);
        }
        assert_eq!(abr.applied_bps(), 50_000_000);
        assert_eq!(abr.current_bps(), 50_000_000);
    }

    #[test]
    fn abr_respects_manual_bitrate_override_as_ceiling() {
        use std::time::{Duration, Instant};

        let format = virtual_format_with(3840, 2160, 60, Codec::Hevc).unwrap(); // 50 Mbps auto
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(format, Some(20), t0);
        assert_eq!(abr.manual_cap_bps(), Some(20_000_000));
        assert_eq!(abr.ceiling_bps(), 20_000_000);
        assert_eq!(abr.applied_bps(), 20_000_000);

        // Clean link must never exceed the 20 Mbps user cap.
        let mut now = t0;
        for _ in 0..50 {
            now += Duration::from_millis(200);
            assert_eq!(abr.update(super::AbrSignal::default(), now), None);
        }
        assert_eq!(abr.applied_bps(), 20_000_000);

        // Congestion still backs off below the user cap to protect latency.
        now += Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    queue_drops_delta: 1,
                    ..Default::default()
                },
                now,
            ),
            Some(17_000_000)
        );

        // Recovery climbs back up to the 20 Mbps user cap and stops there.
        for _ in 0..50 {
            now += Duration::from_millis(200);
            let _ = abr.update(super::AbrSignal::default(), now);
        }
        assert_eq!(abr.applied_bps(), 20_000_000);

        // Raising the manual override to 80 Mbps takes effect immediately.
        now += Duration::from_millis(200);
        assert_eq!(abr.set_manual_override(Some(80), now), 80_000_000);
        assert_eq!(abr.ceiling_bps(), 80_000_000);

        // Returning to Auto restores the 50 Mbps format ceiling.
        now += Duration::from_millis(200);
        assert_eq!(abr.set_manual_override(None, now), 50_000_000);
        assert_eq!(abr.manual_cap_bps(), None);
        assert_eq!(abr.ceiling_bps(), 50_000_000);
    }

    #[test]
    fn peer_rtt_baseline_detects_inflation_and_rebaselines_on_route_shift() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut baseline = super::PeerRttBaseline::default();
        // Zero RTT sample is ignored.
        assert!(!baseline.observe_is_inflated(Duration::ZERO, t0));
        assert_eq!(baseline.baseline_min(), None);

        // Establish 4ms LAN baseline; small jitter (10ms) does not false-trigger.
        assert!(!baseline.observe_is_inflated(Duration::from_millis(4), t0));
        assert!(
            !baseline
                .observe_is_inflated(Duration::from_millis(10), t0 + Duration::from_millis(200))
        );

        // +15ms bufferbloat spike (4 -> 20ms) triggers inflation.
        assert!(
            baseline
                .observe_is_inflated(Duration::from_millis(20), t0 + Duration::from_millis(400))
        );

        // After the 15s window rolls over on a permanently higher-RTT path (25ms),
        // the baseline adapts so steady 25ms is no longer flagged as congested.
        let t_shift = t0 + Duration::from_secs(16);
        let _ = baseline.observe_is_inflated(Duration::from_millis(25), t_shift);
        let t_settled = t_shift + Duration::from_secs(16);
        assert!(!baseline.observe_is_inflated(Duration::from_millis(25), t_settled));
        assert_eq!(baseline.baseline_min(), Some(Duration::from_millis(25)));
    }

    #[test]
    fn abr_reacts_to_congestion_events_and_datagram_backlog_and_transport_min_rtt() {
        use std::time::{Duration, Instant};

        let format = virtual_format_with(3840, 2160, 60, Codec::Hevc).unwrap(); // 50 Mbps auto
        let t0 = Instant::now();
        let mut abr = super::AbrController::new(format, None, t0);

        // QUIC congestion_events_delta triggers 0.85x backoff even without packet loss or drops.
        let t1 = t0 + Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    congestion_events_delta: 1,
                    ..Default::default()
                },
                t1,
            ),
            Some(42_500_000)
        );

        // Excessive datagram send-buffer backlog triggers another 0.85x backoff after cooldown.
        let t2 = t1 + Duration::from_millis(200);
        assert_eq!(
            abr.update(
                super::AbrSignal {
                    datagram_backlog_congested: true,
                    ..Default::default()
                },
                t2,
            ),
            Some(36_125_000)
        );

        // Seeding PeerRttBaseline with a lower transport min_rtt lets the very first
        // elevated RTT poll detect inflation immediately, while still re-baselining after 15s.
        let mut baseline = super::PeerRttBaseline::default();
        baseline.observe_min(Duration::from_millis(3), t0);
        assert!(baseline.observe_is_inflated(Duration::from_millis(20), t0));
        let t_shift = t0 + Duration::from_secs(16);
        let _ = baseline.observe_is_inflated(Duration::from_millis(22), t_shift);
        let t_settled = t_shift + Duration::from_secs(16);
        assert!(!baseline.observe_is_inflated(Duration::from_millis(22), t_settled));
        assert_eq!(baseline.baseline_min(), Some(Duration::from_millis(22)));
    }

    #[test]
    fn loss_recovery_policy_prefers_rpi_then_ir_and_escalates_to_idr() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut policy = super::LossRecoveryPolicy::default();

        // When RPI is supported, first two rapid loss events use RPI, third escalates to IDR.
        assert_eq!(
            policy.decide(t0, true, true),
            super::LossRecoveryAction::InvalidateRefFrames
        );
        assert_eq!(
            policy.decide(t0 + Duration::from_millis(150), true, true),
            super::LossRecoveryAction::InvalidateRefFrames
        );
        assert_eq!(
            policy.decide(t0 + Duration::from_millis(300), true, true),
            super::LossRecoveryAction::ForceIdr
        );

        // Without RPI, intra-refresh wave is preferred before escalating to IDR.
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(
            policy.decide(t1, false, true),
            super::LossRecoveryAction::IntraRefreshWave
        );
        assert_eq!(
            policy.decide(t1 + Duration::from_millis(150), false, true),
            super::LossRecoveryAction::IntraRefreshWave
        );
        assert_eq!(
            policy.decide(t1 + Duration::from_millis(300), false, true),
            super::LossRecoveryAction::ForceIdr
        );

        // When neither RPI nor IR is supported, always falls back to IDR.
        assert_eq!(
            policy.decide(t1 + Duration::from_secs(2), false, false),
            super::LossRecoveryAction::ForceIdr
        );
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
}
