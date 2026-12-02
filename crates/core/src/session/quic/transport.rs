use std::{
    net::{SocketAddr, SocketAddrV4},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use iroh::endpoint::QuicTransportConfig;
use quinn::{AckFrequencyConfig, Endpoint, TransportConfig, VarInt};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::{sync::Mutex, time::timeout};

use super::{
    conn::{QuicConnectionError, QuicReadError, QuicSendStream},
    protocol::FRAME_HEADER,
};
use crate::{
    session::congestion::RealtimeVideoConfig,
    video::{Format, MAX_ACCESS_UNIT},
};

pub(super) const ALPN: &[u8] = b"remoters-desktop/7";
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const VIDEO_WRITE_TIMEOUT: Duration = Duration::from_millis(120);
pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(1);
pub(super) const FRAME_TIMEOUT: Duration = Duration::from_millis(100);
pub(super) const REORDER_TIMEOUT: Duration = Duration::from_millis(22);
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
pub(super) const CLOSE_NORMAL: u32 = super::conn::CLOSE_NORMAL_CODE;
pub(super) const CLOSE_REJECTED: u32 = super::conn::CLOSE_REJECTED_CODE;
pub(super) const FRAME_EXPIRED: u32 = super::conn::FRAME_EXPIRED_CODE;
pub(super) const CLOSE_RENEGOTIATE: u32 = super::conn::CLOSE_RENEGOTIATE_CODE;

pub(super) use crate::session::udp_video::{
    MAX_PACING_TARGET_BPS, MIN_PACING_TARGET_BPS, PacketPacer,
};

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
    } else if pixels_per_sec <= 3840 * 2160 * 120 {
        120_000_000
    } else if pixels_per_sec <= 3840 * 2160 * 160 {
        160_000_000
    } else {
        200_000_000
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

pub(super) fn iroh_transport(server: bool) -> QuicTransportConfig {
    QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(iroh::endpoint::VarInt::from_u32(MAX_BIDI_STREAMS))
        .max_concurrent_uni_streams(iroh::endpoint::VarInt::from_u32(if server {
            0
        } else {
            MAX_VIDEO_STREAMS
        }))
        .stream_receive_window(iroh::endpoint::VarInt::from_u32(
            (MAX_ACCESS_UNIT + FRAME_HEADER) as u32,
        ))
        .receive_window(iroh::endpoint::VarInt::from_u32(
            (2 * MAX_ACCESS_UNIT) as u32,
        ))
        .send_window((2 * MAX_ACCESS_UNIT) as u64)
        .datagram_receive_buffer_size(Some(DATAGRAM_RECV_BUFFER_SIZE))
        .datagram_send_buffer_size(DATAGRAM_SEND_BUFFER_SIZE)
        .keep_alive_interval(Duration::from_secs(2))
        .max_idle_timeout(Some(Duration::from_secs(15).try_into().unwrap()))
        .build()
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

pub(super) async fn write_control(control: &Mutex<QuicSendStream>, packet: &[u8]) -> Result<()> {
    timeout(CONTROL_TIMEOUT, async {
        control.lock().await.write_all(packet).await
    })
    .await??;
    Ok(())
}

pub(super) fn normal_read_close(error: &QuicReadError) -> bool {
    error.is_normal_close()
}

pub(super) fn normal_close(error: &QuicConnectionError) -> bool {
    error.is_normal_close()
}
