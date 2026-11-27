use std::{
    net::{SocketAddr, SocketAddrV4},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use quinn::{AckFrequencyConfig, Endpoint, SendStream, TransportConfig, VarInt};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::{sync::Mutex, time::timeout};

use super::protocol::FRAME_HEADER;
use crate::{
    session::congestion::RealtimeVideoConfig,
    video::{Format, MAX_ACCESS_UNIT},
};

pub(super) const ALPN: &[u8] = b"remoters-desktop/7";
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const VIDEO_WRITE_TIMEOUT: Duration = Duration::from_millis(120);
pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const FRAME_TIMEOUT: Duration = Duration::from_millis(100);
pub(super) const REORDER_TIMEOUT: Duration = Duration::from_millis(45);
pub(super) const MAX_VIDEO_STREAMS: u32 = 8;
pub(super) const MAX_BIDI_STREAMS: u32 = 8;
/// Datagram send buffer sized for a 4K keyframe + FEC (512 KiB, < 60 ms at 72 Mbps)
/// to prevent multi-hundred-ms send queue bloat while never starving bursty keyframes.
pub(super) const DATAGRAM_SEND_BUFFER_SIZE: usize = 512 * 1024;
/// Datagram receive buffer sized for ~3 frames (768 KiB) so viewer draining keeps up
/// with multi-block 4K keyframes without unnecessary drops.
pub(super) const DATAGRAM_RECV_BUFFER_SIZE: usize = 768 * 1024;
/// Minimum/maximum datagram backlog threshold (~2 frames, clamped to 256–384 KiB) above
/// which stale delta frames are skipped rather than queued behind a congested send buffer.
pub(super) const MIN_DATAGRAM_BACKLOG_LIMIT: usize = 256 * 1024;
pub(super) const MAX_DATAGRAM_BACKLOG_LIMIT: usize = (DATAGRAM_SEND_BUFFER_SIZE * 3) / 4;
pub(super) const UDP_SOCKET_BUFFER_SIZES: [usize; 3] =
    [4 * 1024 * 1024, 2 * 1024 * 1024, 1 * 1024 * 1024];
pub(super) const CLOSE_NORMAL: VarInt = VarInt::from_u32(0);
pub(super) const CLOSE_REJECTED: VarInt = VarInt::from_u32(1);
pub(super) const FRAME_EXPIRED: VarInt = VarInt::from_u32(2);

/// Pacing burst granularity (~8 ms) for oversized multi-block keyframes so large IDRs
/// clear cleanly without stalling normal 4K 120 Hz frames or flooding Wi-Fi airtime.
const PACING_BURST_DURATION: Duration = Duration::from_millis(8);
/// Maximum elapsed sleep duration credited after a deliberate pacing wait oversleeps
/// (e.g., Windows' default 15.6 ms timer tick or OS timer coalescing). Bounds catch-up
/// after long scheduler stalls while letting a 15.6 ms wake transmit its full quantum.
const PACING_OVERSLEEP_CAP_DURATION: Duration = Duration::from_millis(25);
/// Pacing gain: 2.5x target bitrate so oversized multi-block keyframes drain promptly
/// without blasting the NIC at line rate or starving the 120 Hz queue during ABR dips.
const PACING_GAIN_NUM: u64 = 5;
const PACING_GAIN_DEN: u64 = 2;
pub(super) const MIN_PACING_TARGET_BPS: u64 = 5_000_000;
pub(super) const MAX_PACING_TARGET_BPS: u64 = 200_000_000;
const MIN_PACING_BURST_BYTES: usize = 160 * 1024;
const MAX_PACING_BURST_BYTES: usize = 256 * 1024;
const MAX_PACING_OVERSLEEP_BYTES: usize = DATAGRAM_SEND_BUFFER_SIZE;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TransportStats {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rtt: Duration,
    pub lost_packets: u64,
}

/// Lock-free tracker for the minimum non-zero RTT observed on a QUIC connection.
#[derive(Debug)]
pub(super) struct MinRttTracker {
    min_us: AtomicU64,
}

impl Default for MinRttTracker {
    fn default() -> Self {
        Self {
            min_us: AtomicU64::new(u64::MAX),
        }
    }
}

impl MinRttTracker {
    pub(super) fn observe(&self, rtt: Duration) {
        if rtt.is_zero() {
            return;
        }
        let us = rtt.as_micros().clamp(1, u128::from(u64::MAX - 1)) as u64;
        self.min_us.fetch_min(us, Ordering::Relaxed);
    }

    pub(super) fn get(&self) -> Option<Duration> {
        let us = self.min_us.load(Ordering::Relaxed);
        (us != u64::MAX).then(|| Duration::from_micros(us))
    }
}

/// Computes a sensible default target bitrate (bps) from the negotiated stream format
/// when neither the viewer nor host ABR has set an explicit bitrate yet.
pub(super) fn default_target_bitrate_bps(format: Format) -> u64 {
    let pixels_per_sec = u64::from(format.width)
        .saturating_mul(u64::from(format.height))
        .saturating_mul(u64::from(format.frames_per_second));
    let bps = if pixels_per_sec <= 1920 * 1080 * 60 {
        30_000_000
    } else if pixels_per_sec <= 2560 * 1440 * 60 {
        50_000_000
    } else if pixels_per_sec <= 3840 * 2160 * 60 {
        80_000_000
    } else {
        120_000_000
    };
    bps.clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS)
}

/// Computes the datagram send-buffer backlog skip threshold (~2 frames, clamped to
/// 256–384 KiB) for the given target bitrate and frame rate so healthy 4K 120 Hz frames
/// and keyframe bursts never self-drop mid-flush.
pub(super) fn datagram_backlog_limit_bytes(target_bitrate_bps: u64, fps: u16) -> usize {
    let fps = u64::from(fps.max(1));
    let two_frame_bytes = (target_bitrate_bps / 8 / fps).saturating_mul(2);
    (two_frame_bytes.min(usize::MAX as u64) as usize)
        .clamp(MIN_DATAGRAM_BACKLOG_LIMIT, MAX_DATAGRAM_BACKLOG_LIMIT)
}

/// Application-layer token-bucket packet pacer emitting ~8 ms (160–256 KiB) bursts at 2.5x
/// the active target bitrate so oversized multi-block keyframes pace cleanly without
/// flooding Wi-Fi airtime or stalling normal 4K 120 Hz frames.
#[derive(Clone, Debug)]
pub(super) struct PacketPacer {
    target_bitrate_bps: u64,
    rate_bytes_per_sec: f64,
    burst_bytes: f64,
    tokens: f64,
    last_refill: Instant,
}

impl PacketPacer {
    pub(super) fn new(target_bitrate_bps: u64, now: Instant) -> Self {
        let clamped = target_bitrate_bps.clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS);
        let (rate_bytes_per_sec, burst_bytes) = Self::compute_params(clamped);
        Self {
            target_bitrate_bps: clamped,
            rate_bytes_per_sec,
            burst_bytes,
            tokens: burst_bytes,
            last_refill: now,
        }
    }

    fn compute_params(target_bitrate_bps: u64) -> (f64, f64) {
        let paced_bps = target_bitrate_bps.saturating_mul(PACING_GAIN_NUM) / PACING_GAIN_DEN;
        let rate_bytes_per_sec = (paced_bps as f64) / 8.0;
        let burst = (rate_bytes_per_sec * PACING_BURST_DURATION.as_secs_f64())
            .clamp(MIN_PACING_BURST_BYTES as f64, MAX_PACING_BURST_BYTES as f64);
        (rate_bytes_per_sec, burst)
    }

    pub(super) fn set_target_bitrate_bps(&mut self, target_bitrate_bps: u64, now: Instant) {
        let clamped = target_bitrate_bps.clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS);
        if clamped == self.target_bitrate_bps {
            return;
        }
        self.refill(now);
        let (rate_bytes_per_sec, burst_bytes) = Self::compute_params(clamped);
        self.target_bitrate_bps = clamped;
        self.rate_bytes_per_sec = rate_bytes_per_sec;
        self.burst_bytes = burst_bytes;
        self.tokens = self.tokens.min(self.burst_bytes);
    }

    pub(super) fn rate_bytes_per_sec(&self) -> f64 {
        self.rate_bytes_per_sec
    }

    #[cfg(test)]
    pub(super) fn burst_bytes(&self) -> usize {
        self.burst_bytes as usize
    }

    #[cfg(test)]
    pub(super) fn pacing_rate_bps(&self) -> u64 {
        (self.rate_bytes_per_sec * 8.0).round() as u64
    }

    fn oversleep_cap_bytes(&self) -> f64 {
        (self.rate_bytes_per_sec * PACING_OVERSLEEP_CAP_DURATION.as_secs_f64())
            .clamp(self.burst_bytes, MAX_PACING_OVERSLEEP_BYTES as f64)
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last_refill);
        if !elapsed.is_zero() {
            // Preserve earned post-sleep catch-up credit while actively draining packets,
            // but clamp back to the ~8 ms burst after an idle gap (>= 8 ms) so waking
            // from an idle desktop never dumps a large burst.
            let cap = if elapsed >= PACING_BURST_DURATION {
                self.burst_bytes
            } else {
                self.burst_bytes.max(self.tokens)
            };
            self.tokens = (self.tokens + elapsed.as_secs_f64() * self.rate_bytes_per_sec).min(cap);
            self.last_refill = now;
        }
    }

    /// Attempts to consume `bytes` tokens immediately.
    ///
    /// Returns `Duration::ZERO` if the packet can be sent immediately inside the current
    /// burst, or the sleep duration required to accumulate a fresh ~8 ms burst before
    /// sending.
    pub(super) fn take_or_delay(&mut self, bytes: usize, now: Instant) -> Duration {
        self.refill(now);
        let needed = bytes as f64;
        if self.tokens >= needed {
            self.tokens -= needed;
            return Duration::ZERO;
        }
        let target_tokens = self.burst_bytes.max(needed);
        let deficit = (target_tokens - self.tokens).max(0.0);
        Duration::from_secs_f64(deficit / self.rate_bytes_per_sec)
    }

    /// Consumes `bytes` tokens immediately after waking from the delay returned by
    /// [`Self::take_or_delay`].
    ///
    /// Credits the actual elapsed sleep duration up to a bounded catch-up cap so OS timer
    /// coalescing (such as Windows' default 15.6 ms timer tick) does not discard elapsed
    /// pacing budget and throttle throughput.
    pub(super) fn consume_after_sleep(&mut self, bytes: usize, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last_refill);
        if !elapsed.is_zero() {
            let cap = self.oversleep_cap_bytes();
            self.tokens = (self.tokens + elapsed.as_secs_f64() * self.rate_bytes_per_sec).min(cap);
            self.last_refill = now;
        }
        self.tokens -= bytes as f64;
    }
}

pub(super) fn transport(server: bool) -> Arc<TransportConfig> {
    let mut acknowledgements = AckFrequencyConfig::default();
    acknowledgements
        .ack_eliciting_threshold(VarInt::from_u32(20))
        .max_ack_delay(Some(Duration::from_millis(10)))
        .reordering_threshold(VarInt::from_u32(7));
    let mut config = TransportConfig::default();
    config
        .ack_frequency_config(Some(acknowledgements))
        .initial_rtt(Duration::from_millis(10))
        .mtu_discovery_config(None)
        .enable_segmentation_offload(false)
        .packet_threshold(8)
        .time_threshold(2.0)
        .max_concurrent_bidi_streams(MAX_BIDI_STREAMS.into())
        .max_concurrent_uni_streams(if server { 0 } else { MAX_VIDEO_STREAMS }.into())
        .stream_receive_window(((MAX_ACCESS_UNIT + FRAME_HEADER) as u32).into())
        .receive_window(((2 * MAX_ACCESS_UNIT) as u32).into())
        .send_window((2 * MAX_ACCESS_UNIT) as u64)
        .datagram_receive_buffer_size(Some(DATAGRAM_RECV_BUFFER_SIZE))
        .datagram_send_buffer_size(DATAGRAM_SEND_BUFFER_SIZE)
        .keep_alive_interval(Some(Duration::from_secs(2)))
        .max_idle_timeout(Some(Duration::from_secs(10).try_into().unwrap()));
    if server {
        // Use a real-time video congestion controller with a 512 KiB initial window,
        // 256 KiB floor, and no ProbeRtt / idle cwnd collapse after static desktop silence.
        config.congestion_controller_factory(Arc::new(RealtimeVideoConfig::default()));
    }
    Arc::new(config)
}

pub(super) fn bind_udp_socket(address: SocketAddrV4) -> std::io::Result<std::net::UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    for size in UDP_SOCKET_BUFFER_SIZES {
        if socket.set_send_buffer_size(size).is_ok() {
            break;
        }
    }
    for size in UDP_SOCKET_BUFFER_SIZES {
        if socket.set_recv_buffer_size(size).is_ok() {
            break;
        }
    }
    socket.bind(&SockAddr::from(SocketAddr::V4(address)))?;
    Ok(socket.into())
}

pub(super) fn endpoint(
    server: Option<quinn::ServerConfig>,
    address: SocketAddrV4,
) -> std::io::Result<Endpoint> {
    #[cfg(windows)]
    let runtime = super::windows_runtime::WindowsRuntime;
    #[cfg(not(windows))]
    let runtime = quinn::TokioRuntime;
    Endpoint::new(
        quinn::EndpointConfig::default(),
        server,
        bind_udp_socket(address)?,
        Arc::new(runtime),
    )
}

pub(super) async fn write_control(control: &Mutex<SendStream>, packet: &[u8]) -> Result<()> {
    timeout(CONTROL_TIMEOUT, async {
        control.lock().await.write_all(packet).await
    })
    .await??;
    Ok(())
}

pub(super) fn normal_read_close(error: &quinn::ReadError) -> bool {
    matches!(error, quinn::ReadError::ConnectionLost(error) if normal_close(error))
}

pub(super) fn normal_close(error: &quinn::ConnectionError) -> bool {
    matches!(error, quinn::ConnectionError::ApplicationClosed(close) if close.error_code == CLOSE_NORMAL)
}
