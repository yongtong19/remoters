//! Unified zero-overhead QUIC transport enum bridging direct LAN/VPN `quinn`
//! and NAT-traversed/relayed `iroh` connections so the entire video, audio, input,
//! cursor, clipboard, and file-transfer stack runs identically over both transports.

use std::{
    fmt,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use anyhow::Result;
use bytes::Bytes;
use iroh::TransportAddr;

use crate::network::nat_relay::TransportPath;

pub(super) const CLOSE_NORMAL_CODE: u32 = 0;
pub(super) const CLOSE_REJECTED_CODE: u32 = 1;
pub(super) const FRAME_EXPIRED_CODE: u32 = 2;
pub(super) const CLOSE_RENEGOTIATE_CODE: u32 = 3;

pub(super) enum QuicEndpoint {
    Direct(quinn::Endpoint),
    Iroh(iroh::Endpoint),
}

impl QuicEndpoint {
    pub(super) async fn wait_idle_or_close(&self) {
        match self {
            Self::Direct(ep) => ep.wait_idle().await,
            Self::Iroh(ep) => ep.close().await,
        }
    }
}

#[derive(Clone)]
pub(super) enum QuicConnection {
    Direct(quinn::Connection),
    Iroh(iroh::endpoint::Connection),
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct QuicUdpStats {
    pub(super) bytes: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct QuicFrameStats {
    pub(super) datagram: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct QuicPathStats {
    pub(super) rtt: Duration,
    pub(super) lost_packets: u64,
    pub(super) congestion_events: u64,
    pub(super) cwnd: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct QuicConnectionStats {
    pub(super) udp_rx: QuicUdpStats,
    pub(super) udp_tx: QuicUdpStats,
    pub(super) frame_tx: QuicFrameStats,
    #[cfg(test)]
    pub(super) frame_rx: QuicFrameStats,
    pub(super) path: QuicPathStats,
}

#[derive(Debug)]
pub(super) enum QuicConnectionError {
    Direct(quinn::ConnectionError),
    Iroh(iroh::endpoint::ConnectionError),
}

impl fmt::Display for QuicConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(err) => fmt::Display::fmt(err, f),
            Self::Iroh(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for QuicConnectionError {}

impl QuicConnectionError {
    pub(super) fn is_normal_close(&self) -> bool {
        match self {
            Self::Direct(quinn::ConnectionError::ApplicationClosed(close)) => {
                close.error_code == quinn::VarInt::from_u32(CLOSE_NORMAL_CODE)
            }
            Self::Iroh(iroh::endpoint::ConnectionError::ApplicationClosed(close)) => {
                close.error_code == iroh::endpoint::VarInt::from_u32(CLOSE_NORMAL_CODE)
            }
            _ => false,
        }
    }
}

#[derive(Debug)]
pub(super) enum QuicSendDatagramError {
    UnsupportedByPeer,
    Disabled,
    TooLarge,
    ConnectionLost(QuicConnectionError),
}

impl From<quinn::SendDatagramError> for QuicSendDatagramError {
    fn from(err: quinn::SendDatagramError) -> Self {
        match err {
            quinn::SendDatagramError::UnsupportedByPeer => Self::UnsupportedByPeer,
            quinn::SendDatagramError::Disabled => Self::Disabled,
            quinn::SendDatagramError::TooLarge => Self::TooLarge,
            quinn::SendDatagramError::ConnectionLost(e) => {
                Self::ConnectionLost(QuicConnectionError::Direct(e))
            }
        }
    }
}

impl From<iroh::endpoint::SendDatagramError> for QuicSendDatagramError {
    fn from(err: iroh::endpoint::SendDatagramError) -> Self {
        match err {
            iroh::endpoint::SendDatagramError::UnsupportedByPeer => Self::UnsupportedByPeer,
            iroh::endpoint::SendDatagramError::Disabled => Self::Disabled,
            iroh::endpoint::SendDatagramError::TooLarge => Self::TooLarge,
            iroh::endpoint::SendDatagramError::ConnectionLost(e) => {
                Self::ConnectionLost(QuicConnectionError::Iroh(e))
            }
        }
    }
}

impl fmt::Display for QuicSendDatagramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedByPeer => f.write_str("datagrams unsupported by peer"),
            Self::Disabled => f.write_str("datagrams disabled"),
            Self::TooLarge => f.write_str("datagram too large"),
            Self::ConnectionLost(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for QuicSendDatagramError {}

#[derive(Debug)]
pub(super) enum QuicWriteError {
    Direct(quinn::WriteError),
    Iroh(iroh::endpoint::WriteError),
}

impl QuicWriteError {
    pub(super) fn is_frame_expired(&self) -> bool {
        match self {
            Self::Direct(quinn::WriteError::Stopped(code)) => {
                *code == quinn::VarInt::from_u32(FRAME_EXPIRED_CODE)
            }
            Self::Iroh(iroh::endpoint::WriteError::Stopped(code)) => {
                *code == iroh::endpoint::VarInt::from_u32(FRAME_EXPIRED_CODE)
            }
            _ => false,
        }
    }
}

impl fmt::Display for QuicWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(err) => fmt::Display::fmt(err, f),
            Self::Iroh(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for QuicWriteError {}

#[derive(Debug)]
pub(super) enum QuicReadError {
    Direct(quinn::ReadError),
    Iroh(iroh::endpoint::ReadError),
}

impl QuicReadError {
    pub(super) fn is_normal_close(&self) -> bool {
        match self {
            Self::Direct(quinn::ReadError::ConnectionLost(err)) => {
                QuicConnectionError::Direct(err.clone()).is_normal_close()
            }
            Self::Iroh(iroh::endpoint::ReadError::ConnectionLost(err)) => {
                QuicConnectionError::Iroh(err.clone()).is_normal_close()
            }
            _ => false,
        }
    }

    pub(super) fn is_reset(&self) -> bool {
        matches!(
            self,
            Self::Direct(quinn::ReadError::Reset(_))
                | Self::Iroh(iroh::endpoint::ReadError::Reset(_))
        )
    }

    pub(super) fn application_close_reason(&self) -> Option<&[u8]> {
        match self {
            Self::Direct(quinn::ReadError::ConnectionLost(
                quinn::ConnectionError::ApplicationClosed(close),
            )) if !close.reason.is_empty() => Some(&close.reason),
            Self::Iroh(iroh::endpoint::ReadError::ConnectionLost(
                iroh::endpoint::ConnectionError::ApplicationClosed(close),
            )) if !close.reason.is_empty() => Some(&close.reason),
            _ => None,
        }
    }
}

impl fmt::Display for QuicReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(err) => fmt::Display::fmt(err, f),
            Self::Iroh(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for QuicReadError {}

#[derive(Debug)]
pub(super) enum QuicReadExactError {
    FinishedEarly(usize),
    ReadError(QuicReadError),
}

impl fmt::Display for QuicReadExactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FinishedEarly(n) => write!(f, "stream finished early after {n} bytes"),
            Self::ReadError(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for QuicReadExactError {}

#[derive(Debug)]
pub(super) enum QuicReadToEndError {
    Read(QuicReadError),
    TooLong,
}

impl fmt::Display for QuicReadToEndError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(err) => fmt::Display::fmt(err, f),
            Self::TooLong => f.write_str("stream exceeded size limit"),
        }
    }
}

impl std::error::Error for QuicReadToEndError {}

pub(super) enum QuicSendStream {
    Direct(quinn::SendStream),
    Iroh(iroh::endpoint::SendStream),
}

impl QuicSendStream {
    pub(super) async fn write_all(&mut self, buf: &[u8]) -> Result<(), QuicWriteError> {
        match self {
            Self::Direct(s) => s.write_all(buf).await.map_err(QuicWriteError::Direct),
            Self::Iroh(s) => s.write_all(buf).await.map_err(QuicWriteError::Iroh),
        }
    }

    pub(super) async fn write_chunk(&mut self, buf: Bytes) -> Result<(), QuicWriteError> {
        match self {
            Self::Direct(s) => s.write_chunk(buf).await.map_err(QuicWriteError::Direct),
            Self::Iroh(s) => s.write_chunk(buf).await.map_err(QuicWriteError::Iroh),
        }
    }

    pub(super) fn finish(&mut self) -> Result<()> {
        match self {
            Self::Direct(s) => Ok(s.finish()?),
            Self::Iroh(s) => Ok(s.finish()?),
        }
    }

    pub(super) fn set_priority(&self, priority: i32) -> Result<()> {
        match self {
            Self::Direct(s) => Ok(s.set_priority(priority)?),
            Self::Iroh(s) => Ok(s.set_priority(priority)?),
        }
    }

    pub(super) fn reset(&mut self, code: u32) {
        match self {
            Self::Direct(s) => {
                let _ = s.reset(quinn::VarInt::from_u32(code));
            }
            Self::Iroh(s) => {
                let _ = s.reset(iroh::endpoint::VarInt::from_u32(code));
            }
        }
    }
}

pub(super) enum QuicRecvStream {
    Direct(quinn::RecvStream),
    Iroh(iroh::endpoint::RecvStream),
}

impl QuicRecvStream {
    pub(super) async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>, QuicReadError> {
        match self {
            Self::Direct(s) => s.read(buf).await.map_err(QuicReadError::Direct),
            Self::Iroh(s) => s.read(buf).await.map_err(QuicReadError::Iroh),
        }
    }

    pub(super) async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), QuicReadExactError> {
        match self {
            Self::Direct(s) => s.read_exact(buf).await.map_err(|err| match err {
                quinn::ReadExactError::FinishedEarly(n) => QuicReadExactError::FinishedEarly(n),
                quinn::ReadExactError::ReadError(e) => {
                    QuicReadExactError::ReadError(QuicReadError::Direct(e))
                }
            }),
            Self::Iroh(s) => s.read_exact(buf).await.map_err(|err| match err {
                iroh::endpoint::ReadExactError::FinishedEarly(n) => {
                    QuicReadExactError::FinishedEarly(n)
                }
                iroh::endpoint::ReadExactError::ReadError(e) => {
                    QuicReadExactError::ReadError(QuicReadError::Iroh(e))
                }
            }),
        }
    }

    pub(super) async fn read_to_end(
        &mut self,
        size_limit: usize,
    ) -> Result<Vec<u8>, QuicReadToEndError> {
        match self {
            Self::Direct(s) => s.read_to_end(size_limit).await.map_err(|err| match err {
                quinn::ReadToEndError::Read(e) => {
                    QuicReadToEndError::Read(QuicReadError::Direct(e))
                }
                quinn::ReadToEndError::TooLong => QuicReadToEndError::TooLong,
            }),
            Self::Iroh(s) => s.read_to_end(size_limit).await.map_err(|err| match err {
                iroh::endpoint::ReadToEndError::Read(e) => {
                    QuicReadToEndError::Read(QuicReadError::Iroh(e))
                }
                iroh::endpoint::ReadToEndError::TooLong => QuicReadToEndError::TooLong,
            }),
        }
    }

    pub(super) fn stop(&mut self, code: u32) {
        match self {
            Self::Direct(s) => {
                let _ = s.stop(quinn::VarInt::from_u32(code));
            }
            Self::Iroh(s) => {
                let _ = s.stop(iroh::endpoint::VarInt::from_u32(code));
            }
        }
    }
}

impl QuicConnection {
    pub(super) async fn open_bi(
        &self,
    ) -> Result<(QuicSendStream, QuicRecvStream), QuicConnectionError> {
        match self {
            Self::Direct(c) => c
                .open_bi()
                .await
                .map(|(s, r)| (QuicSendStream::Direct(s), QuicRecvStream::Direct(r)))
                .map_err(QuicConnectionError::Direct),
            Self::Iroh(c) => c
                .open_bi()
                .await
                .map(|(s, r)| (QuicSendStream::Iroh(s), QuicRecvStream::Iroh(r)))
                .map_err(QuicConnectionError::Iroh),
        }
    }

    pub(super) async fn accept_bi(
        &self,
    ) -> Result<(QuicSendStream, QuicRecvStream), QuicConnectionError> {
        match self {
            Self::Direct(c) => c
                .accept_bi()
                .await
                .map(|(s, r)| (QuicSendStream::Direct(s), QuicRecvStream::Direct(r)))
                .map_err(QuicConnectionError::Direct),
            Self::Iroh(c) => c
                .accept_bi()
                .await
                .map(|(s, r)| (QuicSendStream::Iroh(s), QuicRecvStream::Iroh(r)))
                .map_err(QuicConnectionError::Iroh),
        }
    }

    pub(super) async fn open_uni(&self) -> Result<QuicSendStream, QuicConnectionError> {
        match self {
            Self::Direct(c) => c
                .open_uni()
                .await
                .map(QuicSendStream::Direct)
                .map_err(QuicConnectionError::Direct),
            Self::Iroh(c) => c
                .open_uni()
                .await
                .map(QuicSendStream::Iroh)
                .map_err(QuicConnectionError::Iroh),
        }
    }

    pub(super) async fn accept_uni(&self) -> Result<QuicRecvStream, QuicConnectionError> {
        match self {
            Self::Direct(c) => c
                .accept_uni()
                .await
                .map(QuicRecvStream::Direct)
                .map_err(QuicConnectionError::Direct),
            Self::Iroh(c) => c
                .accept_uni()
                .await
                .map(QuicRecvStream::Iroh)
                .map_err(QuicConnectionError::Iroh),
        }
    }

    pub(super) fn send_datagram(&self, data: Bytes) -> Result<(), QuicSendDatagramError> {
        match self {
            Self::Direct(c) => c.send_datagram(data).map_err(Into::into),
            Self::Iroh(c) => c.send_datagram(data).map_err(Into::into),
        }
    }

    pub(super) async fn send_datagram_wait(
        &self,
        data: Bytes,
    ) -> Result<(), QuicSendDatagramError> {
        match self {
            Self::Direct(c) => c.send_datagram_wait(data).await.map_err(Into::into),
            Self::Iroh(c) => c.send_datagram_wait(data).await.map_err(Into::into),
        }
    }

    pub(super) async fn read_datagram(&self) -> Result<Bytes, QuicConnectionError> {
        match self {
            Self::Direct(c) => c.read_datagram().await.map_err(QuicConnectionError::Direct),
            Self::Iroh(c) => c.read_datagram().await.map_err(QuicConnectionError::Iroh),
        }
    }

    pub(super) fn max_datagram_size(&self) -> Option<usize> {
        match self {
            Self::Direct(c) => c.max_datagram_size(),
            Self::Iroh(c) => c.max_datagram_size(),
        }
    }

    pub(super) fn datagram_send_buffer_space(&self) -> usize {
        match self {
            Self::Direct(c) => c.datagram_send_buffer_space(),
            Self::Iroh(c) => c.datagram_send_buffer_space(),
        }
    }

    pub(super) fn rtt(&self) -> Duration {
        match self {
            Self::Direct(c) => c.rtt(),
            Self::Iroh(c) => {
                let paths = c.paths();
                paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    .map(|p| p.rtt())
                    .unwrap_or(Duration::ZERO)
            }
        }
    }

    pub(super) fn stats(&self) -> QuicConnectionStats {
        match self {
            Self::Direct(c) => {
                let s = c.stats();
                QuicConnectionStats {
                    udp_rx: QuicUdpStats {
                        bytes: s.udp_rx.bytes,
                    },
                    udp_tx: QuicUdpStats {
                        bytes: s.udp_tx.bytes,
                    },
                    frame_tx: QuicFrameStats {
                        datagram: s.frame_tx.datagram,
                    },
                    #[cfg(test)]
                    frame_rx: QuicFrameStats {
                        datagram: s.frame_rx.datagram,
                    },
                    path: QuicPathStats {
                        rtt: s.path.rtt,
                        lost_packets: s.path.lost_packets,
                        congestion_events: s.path.congestion_events,
                        cwnd: s.path.cwnd,
                    },
                }
            }
            Self::Iroh(c) => {
                let s = c.stats();
                let paths = c.paths();
                let selected = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                let (rtt, cwnd, congestion_events) = selected
                    .map(|p| {
                        let ps = p.stats();
                        (p.rtt(), ps.cwnd, ps.congestion_events)
                    })
                    .unwrap_or((Duration::ZERO, 0, 0));
                QuicConnectionStats {
                    udp_rx: QuicUdpStats {
                        bytes: s.udp_rx.bytes,
                    },
                    udp_tx: QuicUdpStats {
                        bytes: s.udp_tx.bytes,
                    },
                    frame_tx: QuicFrameStats {
                        datagram: s.frame_tx.datagram,
                    },
                    #[cfg(test)]
                    frame_rx: QuicFrameStats {
                        datagram: s.frame_rx.datagram,
                    },
                    path: QuicPathStats {
                        rtt,
                        lost_packets: s.lost_packets,
                        congestion_events,
                        cwnd,
                    },
                }
            }
        }
    }

    pub(super) fn remote_address(&self) -> SocketAddr {
        match self {
            Self::Direct(c) => c.remote_address(),
            Self::Iroh(c) => {
                let paths = c.paths();
                if let Some(selected) = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    && let TransportAddr::Ip(addr) = selected.remote_addr()
                {
                    return *addr;
                }
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            }
        }
    }

    pub(super) fn remote_iroh_endpoint_id(&self) -> Option<String> {
        match self {
            Self::Direct(_) => None,
            Self::Iroh(c) => Some(c.remote_id().to_string()),
        }
    }

    pub(super) fn transport_path(&self) -> TransportPath {
        match self {
            Self::Direct(c) => TransportPath::Direct(c.remote_address()),
            Self::Iroh(c) => {
                let paths = c.paths();
                let selected = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                let is_direct = selected.as_ref().is_some_and(|p| p.is_ip());
                let relay_url = selected
                    .and_then(|p| match p.remote_addr() {
                        TransportAddr::Relay(url) => Some(url.to_string()),
                        _ => None,
                    })
                    .or_else(|| {
                        paths.iter().find_map(|p| match p.remote_addr() {
                            TransportAddr::Relay(url) => Some(url.to_string()),
                            _ => None,
                        })
                    });
                TransportPath::Iroh {
                    endpoint_id: c.remote_id().to_string(),
                    relay_url,
                    is_direct,
                }
            }
        }
    }

    pub(super) fn close(&self, code: u32, reason: &[u8]) {
        match self {
            Self::Direct(c) => c.close(quinn::VarInt::from_u32(code), reason),
            Self::Iroh(c) => c.close(iroh::endpoint::VarInt::from_u32(code), reason),
        }
    }

    pub(super) fn close_reason(&self) -> Option<QuicConnectionError> {
        match self {
            Self::Direct(c) => c.close_reason().map(QuicConnectionError::Direct),
            Self::Iroh(c) => c.close_reason().map(QuicConnectionError::Iroh),
        }
    }
}
