//! Lightweight GCC-style delay-gradient congestion estimator for raw UDP video.
//!
//! Tracks inter-packet one-way delay variation (`delta_rx - delta_tx`) using the 32-bit
//! `send_time_us` timestamp carried in every raw UDP video packet. Because delay variation
//! compares consecutive received packets' arrival delta against their transmit delta,
//! isolated Wi-Fi packet loss recovered in 0-RTT by FEC produces zero false queuing spikes.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Compact viewer -> host feedback report summarizing raw UDP delay & receive rate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DelayFeedback {
    pub queuing_delay_us: u32,
    pub gradient_us_per_sec: i32,
    pub rx_bps: u32,
    pub udp_active: bool,
}

const MIN_OFFSET_WINDOW: Duration = Duration::from_secs(5);
const RX_RATE_WINDOW: Duration = Duration::from_millis(500);
const MIN_RX_RATE_SPAN: Duration = Duration::from_millis(50);
const TRENDLINE_WINDOW: usize = 20;
const GROUP_MIN_TX_US: i64 = 2_000;
const MAX_IDLE_GAP_US: i32 = 5_000_000;
const EWMA_ALPHA: f64 = 0.25;
const MAX_GRADIENT_US_PER_SEC: f64 = 2_000_000.0;

/// Sustained delay-gradient overuse threshold (+15 ms/s) when queuing is >= 5 ms.
pub const OVERUSE_GRADIENT_US_PER_SEC: i32 = 15_000;
/// Minimum queuing delay (ms) required alongside positive gradient to trigger congestion.
pub const OVERUSE_MIN_QUEUING_MS: f64 = 5.0;
/// High absolute queuing delay watermark (ms) that triggers congestion immediately.
pub const OVERUSE_HIGH_QUEUING_MS: f64 = 20.0;
/// Minimum duration positive delay gradient must persist before declaring congestion.
const OVERUSE_SUSTAINED: Duration = Duration::from_millis(80);
/// Hysteresis recovery thresholds to avoid oscillation.
const RECOVER_MAX_QUEUING_MS: f64 = 8.0;
const RECOVER_MAX_GRADIENT_US_PER_SEC: i32 = 5_000;

/// Periodic feedback cadence during active raw UDP reception.
pub const DELAY_FEEDBACK_INTERVAL: Duration = Duration::from_millis(100);
/// Minimum spacing between immediate spike-triggered feedback reports.
const DELAY_SPIKE_MIN_INTERVAL: Duration = Duration::from_millis(25);
/// Queuing increase (us) since last report that triggers immediate feedback.
const DELAY_SPIKE_DELTA_US: u32 = 10_000;
/// Host-side staleness window after which old congestion feedback clears automatically.
const HOST_FEEDBACK_STALE_TIMEOUT: Duration = Duration::from_secs(1);

/// Viewer-side GCC-style delay-gradient and receive-bitrate estimator.
#[derive(Debug)]
pub struct DelayGradientEstimator {
    last_seq: Option<u64>,
    prev_tx_u32: u32,
    prev_rx: Option<Instant>,
    first_rx: Option<Instant>,
    tx_accum_us: i64,
    rx_accum_us: i64,
    min_offset_curr: i64,
    min_offset_prev: i64,
    min_window_start: Option<Instant>,
    smoothed_queuing_us: f64,
    delay_samples: u64,
    last_trend_tx_us: i64,
    trend_samples: VecDeque<(f64, f64)>,
    gradient_us_per_sec: i32,
    overuse_since: Option<Instant>,
    congested: bool,
    rx_window: VecDeque<(Instant, usize)>,
    rx_window_bytes: usize,
    last_feedback_sent: Option<Instant>,
    last_reported_queuing_us: u32,
    last_reported_congested: bool,
    packets_since_feedback: u64,
}

impl Default for DelayGradientEstimator {
    fn default() -> Self {
        Self::new()
    }
}

impl DelayGradientEstimator {
    pub fn new() -> Self {
        Self {
            last_seq: None,
            prev_tx_u32: 0,
            prev_rx: None,
            first_rx: None,
            tx_accum_us: 0,
            rx_accum_us: 0,
            min_offset_curr: 0,
            min_offset_prev: 0,
            min_window_start: None,
            smoothed_queuing_us: 0.0,
            delay_samples: 0,
            last_trend_tx_us: 0,
            trend_samples: VecDeque::with_capacity(TRENDLINE_WINDOW + 1),
            gradient_us_per_sec: 0,
            overuse_since: None,
            congested: false,
            rx_window: VecDeque::new(),
            rx_window_bytes: 0,
            last_feedback_sent: None,
            last_reported_queuing_us: 0,
            last_reported_congested: false,
            packets_since_feedback: 0,
        }
    }

    /// Records one authenticated raw UDP video packet arrival.
    pub fn observe_packet(
        &mut self,
        packet_seq: u64,
        send_time_us: u32,
        arrival: Instant,
        wire_bytes: usize,
    ) {
        self.record_rx_bytes(arrival, wire_bytes);
        self.packets_since_feedback = self.packets_since_feedback.saturating_add(1);

        if self.last_seq.is_some_and(|last| packet_seq <= last) {
            // Ignore reordered or duplicate packets for one-way delay trend estimation.
            return;
        }
        self.last_seq = Some(packet_seq);

        let Some(prev_rx) = self.prev_rx else {
            self.reset_delay_origin(send_time_us, arrival);
            return;
        };

        let tx_delta_us = send_time_us.wrapping_sub(self.prev_tx_u32) as i32;
        if tx_delta_us < 0 {
            return;
        }
        if tx_delta_us > MAX_IDLE_GAP_US {
            self.reset_delay_origin(send_time_us, arrival);
            return;
        }

        let rx_delta_us = arrival
            .saturating_duration_since(prev_rx)
            .as_micros()
            .min(i64::MAX as u128) as i64;
        self.prev_tx_u32 = send_time_us;
        self.prev_rx = Some(arrival);
        self.tx_accum_us = self.tx_accum_us.saturating_add(i64::from(tx_delta_us));
        self.rx_accum_us = self.rx_accum_us.saturating_add(rx_delta_us);

        let offset_us = self.rx_accum_us - self.tx_accum_us;
        let window_start = self.min_window_start.get_or_insert(arrival);
        if arrival.saturating_duration_since(*window_start) >= MIN_OFFSET_WINDOW {
            self.min_offset_prev = self.min_offset_curr;
            self.min_offset_curr = offset_us;
            self.min_window_start = Some(arrival);
        } else {
            self.min_offset_curr = self.min_offset_curr.min(offset_us);
        }
        let baseline_offset = self.min_offset_curr.min(self.min_offset_prev);
        let instant_queuing_us = (offset_us - baseline_offset).max(0) as f64;

        if self.delay_samples == 0 {
            self.smoothed_queuing_us = instant_queuing_us;
        } else {
            self.smoothed_queuing_us =
                (1.0 - EWMA_ALPHA) * self.smoothed_queuing_us + EWMA_ALPHA * instant_queuing_us;
        }
        self.delay_samples = self.delay_samples.saturating_add(1);

        let origin = *self.first_rx.get_or_insert(arrival);
        let t_sec = arrival.saturating_duration_since(origin).as_secs_f64();
        if self.trend_samples.is_empty()
            || self.tx_accum_us.saturating_sub(self.last_trend_tx_us) >= GROUP_MIN_TX_US
        {
            if self.trend_samples.len() >= TRENDLINE_WINDOW {
                self.trend_samples.pop_front();
            }
            self.trend_samples
                .push_back((t_sec, self.smoothed_queuing_us));
            self.last_trend_tx_us = self.tx_accum_us;
        } else if let Some(last) = self.trend_samples.back_mut() {
            *last = (t_sec, self.smoothed_queuing_us);
        }

        self.gradient_us_per_sec = self.compute_trend_slope();
        self.update_congestion_state(arrival);
    }

    fn reset_delay_origin(&mut self, send_time_us: u32, arrival: Instant) {
        self.prev_tx_u32 = send_time_us;
        self.prev_rx = Some(arrival);
        self.first_rx = Some(arrival);
        self.tx_accum_us = 0;
        self.rx_accum_us = 0;
        self.min_offset_curr = 0;
        self.min_offset_prev = 0;
        self.min_window_start = Some(arrival);
        self.smoothed_queuing_us = 0.0;
        self.delay_samples = 0;
        self.last_trend_tx_us = 0;
        self.trend_samples.clear();
        self.gradient_us_per_sec = 0;
        self.overuse_since = None;
        self.congested = false;
    }

    fn record_rx_bytes(&mut self, now: Instant, bytes: usize) {
        self.rx_window.push_back((now, bytes));
        self.rx_window_bytes = self.rx_window_bytes.saturating_add(bytes);
        self.prune_rx_window(now);
    }

    fn prune_rx_window(&mut self, now: Instant) {
        while let Some(&(ts, bytes)) = self.rx_window.front() {
            if now.saturating_duration_since(ts) > RX_RATE_WINDOW {
                self.rx_window.pop_front();
                self.rx_window_bytes = self.rx_window_bytes.saturating_sub(bytes);
            } else {
                break;
            }
        }
    }

    fn compute_trend_slope(&self) -> i32 {
        let n = self.trend_samples.len();
        if n < 4 {
            return 0;
        }
        let (first_t, _) = self.trend_samples[0];
        let (last_t, _) = self.trend_samples[n - 1];
        if last_t - first_t < 0.010 {
            return 0;
        }
        let inv_n = 1.0 / (n as f64);
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        for &(x, y) in &self.trend_samples {
            sum_x += x;
            sum_y += y;
        }
        let mean_x = sum_x * inv_n;
        let mean_y = sum_y * inv_n;
        let mut num = 0.0;
        let mut den = 0.0;
        for &(x, y) in &self.trend_samples {
            let dx = x - mean_x;
            num += dx * (y - mean_y);
            den += dx * dx;
        }
        if den <= 1e-9 {
            return 0;
        }
        let slope = (num / den).clamp(-MAX_GRADIENT_US_PER_SEC, MAX_GRADIENT_US_PER_SEC);
        slope.round() as i32
    }

    fn update_congestion_state(&mut self, now: Instant) {
        let q_ms = self.queuing_delay_ms();
        let grad = self.gradient_us_per_sec;

        if q_ms >= OVERUSE_HIGH_QUEUING_MS {
            self.congested = true;
            self.overuse_since.get_or_insert(now);
            return;
        }

        if grad >= OVERUSE_GRADIENT_US_PER_SEC && q_ms >= OVERUSE_MIN_QUEUING_MS {
            let since = *self.overuse_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= OVERUSE_SUSTAINED {
                self.congested = true;
            }
            return;
        }

        self.overuse_since = None;
        if self.congested
            && q_ms < RECOVER_MAX_QUEUING_MS
            && grad <= RECOVER_MAX_GRADIENT_US_PER_SEC
        {
            self.congested = false;
        }
    }

    pub fn queuing_delay_us(&self) -> u32 {
        self.smoothed_queuing_us
            .clamp(0.0, f64::from(u32::MAX))
            .round() as u32
    }

    pub fn queuing_delay_ms(&self) -> f64 {
        self.smoothed_queuing_us / 1_000.0
    }

    #[cfg(test)]
    pub fn delay_gradient(&self) -> i32 {
        self.gradient_us_per_sec
    }

    #[cfg(test)]
    pub fn is_congested(&self) -> bool {
        self.congested
    }

    pub fn estimated_rx_bps(&mut self, now: Instant) -> u32 {
        self.prune_rx_window(now);
        let Some(&(oldest, _)) = self.rx_window.front() else {
            return 0;
        };
        let span = now
            .saturating_duration_since(oldest)
            .max(MIN_RX_RATE_SPAN)
            .as_secs_f64();
        let bps = ((self.rx_window_bytes as f64) * 8.0 / span).round();
        bps.clamp(0.0, f64::from(u32::MAX)) as u32
    }

    /// Returns a `DelayFeedback` report when the ~100 ms periodic interval elapses or
    /// immediately on a sustained queuing spike.
    pub fn poll_feedback(&mut self, now: Instant, udp_active: bool) -> Option<DelayFeedback> {
        if self.packets_since_feedback == 0 {
            return None;
        }
        let q_us = self.queuing_delay_us();
        let spike = (self.congested && !self.last_reported_congested)
            || q_us.saturating_sub(self.last_reported_queuing_us) >= DELAY_SPIKE_DELTA_US;
        let should_send = match self.last_feedback_sent {
            None => true,
            Some(last) => {
                let elapsed = now.saturating_duration_since(last);
                elapsed >= DELAY_FEEDBACK_INTERVAL || (spike && elapsed >= DELAY_SPIKE_MIN_INTERVAL)
            }
        };
        if !should_send {
            return None;
        }
        let report = DelayFeedback {
            queuing_delay_us: q_us,
            gradient_us_per_sec: self.gradient_us_per_sec,
            rx_bps: self.estimated_rx_bps(now),
            udp_active,
        };
        self.last_feedback_sent = Some(now);
        self.last_reported_queuing_us = q_us;
        self.last_reported_congested = self.congested;
        self.packets_since_feedback = 0;
        Some(report)
    }
}

/// Host-side receiver of viewer `DELAY_FEEDBACK` telemetry used by ABR.
#[derive(Clone, Debug, Default)]
pub struct HostDelayState {
    latest: DelayFeedback,
    last_updated: Option<Instant>,
    congested: bool,
}

impl HostDelayState {
    pub fn record_feedback(&mut self, feedback: DelayFeedback, now: Instant) {
        self.latest = feedback;
        self.last_updated = Some(now);

        let q_ms = f64::from(feedback.queuing_delay_us) / 1_000.0;
        let grad = feedback.gradient_us_per_sec;
        if q_ms >= OVERUSE_HIGH_QUEUING_MS
            || (q_ms >= OVERUSE_MIN_QUEUING_MS && grad >= OVERUSE_GRADIENT_US_PER_SEC)
        {
            self.congested = true;
        } else if q_ms < RECOVER_MAX_QUEUING_MS && grad <= RECOVER_MAX_GRADIENT_US_PER_SEC {
            self.congested = false;
        }
    }

    fn is_fresh(&self, now: Instant) -> bool {
        self.last_updated
            .is_some_and(|ts| now.saturating_duration_since(ts) <= HOST_FEEDBACK_STALE_TIMEOUT)
    }

    pub fn queuing_delay_ms(&self, now: Instant) -> f32 {
        if !self.is_fresh(now) {
            return 0.0;
        }
        (self.latest.queuing_delay_us as f32) / 1_000.0
    }

    pub fn estimated_bandwidth_bps(&self, now: Instant) -> u64 {
        if !self.is_fresh(now) {
            return 0;
        }
        u64::from(self.latest.rx_bps)
    }

    pub fn delay_congested(&self, now: Instant) -> bool {
        self.is_fresh(now) && self.congested
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_estimator_ignores_isolated_packet_loss_and_jitter() {
        let mut est = DelayGradientEstimator::new();
        let t0 = Instant::now();
        // Simulate 200 packets at 2 ms spacing with 20% random-like isolated drops and
        // <= 0.4 ms Wi-Fi jitter (no queue buildup).
        for seq in 1..=200u64 {
            if seq % 5 == 0 {
                // Dropped packet (recovered by FEC).
                continue;
            }
            let send_us = (seq as u32) * 2_000;
            let jitter_us = (seq * 137) % 400;
            let arrival = t0 + Duration::from_micros(u64::from(send_us) + jitter_us);
            est.observe_packet(seq, send_us, arrival, 1200);
        }

        assert!(
            !est.is_congested(),
            "isolated packet loss must not trigger delay congestion"
        );
        assert!(
            est.queuing_delay_ms() < 1.0,
            "expected near-zero queuing delay, got {} ms",
            est.queuing_delay_ms()
        );
        let rx_bps = est.estimated_rx_bps(t0 + Duration::from_millis(400));
        assert!(rx_bps > 1_000_000, "expected positive rx_bps, got {rx_bps}");
    }

    #[test]
    fn delay_estimator_detects_sustained_queuing_ramp_and_recovers() {
        let mut est = DelayGradientEstimator::new();
        let t0 = Instant::now();
        let mut seq = 1u64;
        let mut tx_us = 0u32;
        let mut rx_offset_us = 0u64;

        // Phase 1: 100 ms clean baseline.
        for _ in 0..20 {
            let arrival = t0 + Duration::from_micros(u64::from(tx_us) + rx_offset_us);
            est.observe_packet(seq, tx_us, arrival, 1200);
            seq += 1;
            tx_us = tx_us.wrapping_add(5_000);
        }
        assert!(!est.is_congested());

        // Phase 2: 250 ms sustained queuing ramp (+800 us every 5 ms = +160 ms/s -> 40 ms queue).
        for _ in 0..50 {
            rx_offset_us += 800;
            let arrival = t0 + Duration::from_micros(u64::from(tx_us) + rx_offset_us);
            est.observe_packet(seq, tx_us, arrival, 1200);
            seq += 1;
            tx_us = tx_us.wrapping_add(5_000);
        }
        assert!(
            est.is_congested(),
            "sustained queuing ramp must trigger congestion (q={} ms, grad={} us/s)",
            est.queuing_delay_ms(),
            est.delay_gradient()
        );
        assert!(est.queuing_delay_ms() >= 20.0);
        assert!(est.delay_gradient() > OVERUSE_GRADIENT_US_PER_SEC);

        // Phase 3: Queue drains back to 0 ms and stays clean.
        for _ in 0..50 {
            rx_offset_us = rx_offset_us.saturating_sub(800);
            let arrival = t0 + Duration::from_micros(u64::from(tx_us) + rx_offset_us);
            est.observe_packet(seq, tx_us, arrival, 1200);
            seq += 1;
            tx_us = tx_us.wrapping_add(5_000);
        }
        for _ in 0..20 {
            let arrival = t0 + Duration::from_micros(u64::from(tx_us));
            est.observe_packet(seq, tx_us, arrival, 1200);
            seq += 1;
            tx_us = tx_us.wrapping_add(5_000);
        }
        assert!(
            !est.is_congested(),
            "estimator must recover after queue drains (q={} ms, grad={} us/s)",
            est.queuing_delay_ms(),
            est.delay_gradient()
        );
        assert!(est.queuing_delay_ms() < 2.0);
    }

    #[test]
    fn delay_estimator_handles_32bit_send_time_wraparound() {
        let mut est = DelayGradientEstimator::new();
        let t0 = Instant::now();
        let start_tx = u32::MAX - 20_000;
        for i in 0..20u64 {
            let tx = start_tx.wrapping_add((i as u32) * 5_000);
            let arrival = t0 + Duration::from_micros(i * 5_000);
            est.observe_packet(i + 1, tx, arrival, 1200);
        }
        assert!(!est.is_congested());
        assert!(est.queuing_delay_ms() < 1.0);
    }

    #[test]
    fn host_delay_state_tracks_congestion_and_expires_stale_feedback() {
        let mut host = HostDelayState::default();
        let t0 = Instant::now();
        assert!(!host.delay_congested(t0));
        assert_eq!(host.queuing_delay_ms(t0), 0.0);

        host.record_feedback(
            DelayFeedback {
                queuing_delay_us: 25_000,
                gradient_us_per_sec: 80_000,
                rx_bps: 42_000_000,
                udp_active: true,
            },
            t0,
        );
        assert!(host.delay_congested(t0 + Duration::from_millis(100)));
        assert!((host.queuing_delay_ms(t0 + Duration::from_millis(100)) - 25.0).abs() < 0.01);
        assert_eq!(
            host.estimated_bandwidth_bps(t0 + Duration::from_millis(100)),
            42_000_000
        );

        // Stale after > 1s.
        assert!(!host.delay_congested(t0 + Duration::from_secs(2)));
        assert_eq!(host.queuing_delay_ms(t0 + Duration::from_secs(2)), 0.0);
    }
}
