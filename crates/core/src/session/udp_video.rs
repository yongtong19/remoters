//! Authenticated, encrypted raw UDP video data plane.
//!
//! Runs alongside QUIC so bulk FEC-protected video shards bypass QUIC's single-flow
//! congestion window and ACK state machine while QUIC retains handshake, pairing auth,
//! control, input, audio, clipboard, cursor, file transfer, and transparent fallback.

use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant as StdInstant},
};

use anyhow::{Context, Result, anyhow, ensure};
use rustls::{
    SupportedCipherSuite,
    crypto::{
        cipher::{AeadKey, Iv},
        ring::{cipher_suite::TLS13_CHACHA20_POLY1305_SHA256, default_provider},
    },
    quic::PacketKey,
};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use subtle::ConstantTimeEq;
use tokio::task::JoinHandle;

use crate::network;

/// Tag byte prefixing `UDP_VIDEO_OFFER` appended to the authenticated QUIC control reply.
pub const UDP_VIDEO_OFFER_MAGIC: u8 = 0x01;
/// Total wire length of `UDP_VIDEO_OFFER`:
/// `[magic: 1][udp_port: 2][session_id: 8][key: 32][supports_rfi: 1]`
pub const UDP_VIDEO_OFFER_SIZE: usize = 1 + 2 + 8 + 32 + 1;

/// Magic prefix for Viewer -> Host authenticated UDP punch/discovery probes.
pub const UDP_HELLO_MAGIC: u8 = 0xFA;
/// Header (AAD) length of `UDP_HELLO`: `[magic: 1][session_id: 8][nonce: 8]`.
pub const UDP_HELLO_HEADER_SIZE: usize = 1 + 8 + 8;
/// Total wire length of `UDP_HELLO`: `[magic: 1][session_id: 8][nonce: 8][tag: 16]`.
pub const UDP_HELLO_SIZE: usize = UDP_HELLO_HEADER_SIZE + UDP_AEAD_TAG_LEN;

/// Magic prefix for Host -> Viewer encrypted raw UDP video packets.
pub const UDP_VIDEO_MAGIC: u8 = 0xFB;
/// Header (AAD) length of `UDP_VIDEO`:
/// `[magic: 1][session_id: 8][packet_seq: 8][send_time_us: 4][flags: 1]`.
pub const UDP_VIDEO_HEADER_SIZE: usize = 1 + 8 + 8 + 4 + 1;
/// Poly1305 authentication tag length for ChaCha20-Poly1305.
pub const UDP_AEAD_TAG_LEN: usize = 16;
/// Per-packet header + AEAD tag overhead on raw UDP video datagrams.
pub const UDP_VIDEO_OVERHEAD: usize = UDP_VIDEO_HEADER_SIZE + UDP_AEAD_TAG_LEN;

/// Bit 0 in `UDP_VIDEO.flags`: marks packets belonging to an RFI recovery P-frame.
pub const UDP_FLAG_RFI_RECOVERY: u8 = 0x01;

/// Maximum FEC shard plaintext carried inside one raw UDP video packet.
///
/// `1200 + 38 (UDP_VIDEO overhead) + 28 (IPv4 + UDP) = 1266 <= 1280`, avoiding IP
/// fragmentation across Ethernet, Wi-Fi, and VPN/WireGuard/Tailscale tunnels.
pub const RAW_UDP_MAX_FEC_SHARD_SIZE: usize = 1200;
/// Receive buffer size for raw UDP video datagrams on Viewer.
pub const RAW_UDP_RECV_BUFFER_CAPACITY: usize = 2048;

/// Delays between the 3 spaced `UDP_HELLO` probes sent by the viewer after handshake.
pub const UDP_HELLO_PROBE_DELAYS: [Duration; 3] = [
    Duration::from_millis(0),
    Duration::from_millis(25),
    Duration::from_millis(75),
];

const UDP_SOCKET_BUFFER_SIZES: [usize; 3] = [4 * 1024 * 1024, 2 * 1024 * 1024, 1024 * 1024];

/// Control-plane offer advertised by the host over the already-authenticated TLS 1.3 QUIC
/// control stream immediately after the 9-byte video format header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UdpVideoOffer {
    pub udp_port: u16,
    pub session_id: [u8; 8],
    pub key: [u8; 32],
    pub supports_rfi: bool,
}

impl UdpVideoOffer {
    pub fn encode(&self) -> [u8; UDP_VIDEO_OFFER_SIZE] {
        let mut out = [0u8; UDP_VIDEO_OFFER_SIZE];
        out[0] = UDP_VIDEO_OFFER_MAGIC;
        out[1..3].copy_from_slice(&self.udp_port.to_be_bytes());
        out[3..11].copy_from_slice(&self.session_id);
        out[11..43].copy_from_slice(&self.key);
        out[43] = u8::from(self.supports_rfi);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == UDP_VIDEO_OFFER_SIZE,
            "Invalid UDP video offer length: {}.",
            bytes.len()
        );
        ensure!(
            bytes[0] == UDP_VIDEO_OFFER_MAGIC,
            "Unknown UDP video offer tag: {}.",
            bytes[0]
        );
        ensure!(bytes[43] <= 1, "Invalid RFI support flag: {}.", bytes[43]);
        Ok(Self {
            udp_port: u16::from_be_bytes([bytes[1], bytes[2]]),
            session_id: bytes[3..11].try_into()?,
            key: bytes[11..43].try_into()?,
            supports_rfi: bytes[43] == 1,
        })
    }
}

/// Decrypted and authenticated raw UDP video packet.
#[derive(Debug, Eq, PartialEq)]
pub struct OpenedUdpVideoPacket<'a> {
    pub packet_seq: u64,
    pub send_time_us: u32,
    pub flags: u8,
    pub payload: &'a [u8],
}

/// ChaCha20-Poly1305 AEAD cipher (backed by `ring` via `rustls::crypto::ring`) for the
/// raw UDP video channel.
///
/// Uses disjoint 4-byte domain prefixes in the 12-byte IV (`"RMHL"` for viewer->host
/// `UDP_HELLO` probes and `"RMVD"` for host->viewer `UDP_VIDEO` shards) so nonces never
/// collide across packet directions.
pub struct UdpVideoCipher {
    session_id: [u8; 8],
    hello_key: Box<dyn PacketKey>,
    video_key: Box<dyn PacketKey>,
}

impl std::fmt::Debug for UdpVideoCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdpVideoCipher")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl UdpVideoCipher {
    pub fn new(session_id: [u8; 8], key: [u8; 32]) -> Result<Self> {
        let alg = match TLS13_CHACHA20_POLY1305_SHA256 {
            SupportedCipherSuite::Tls13(suite) => suite
                .quic
                .context("ChaCha20-Poly1305 QUIC AEAD algorithm unavailable.")?,
            _ => anyhow::bail!("Expected TLS 1.3 ChaCha20-Poly1305 cipher suite."),
        };

        let mut hello_iv = [0u8; 12];
        hello_iv[..4].copy_from_slice(b"RMHL");
        hello_iv[4..12].copy_from_slice(&session_id);

        let mut video_iv = [0u8; 12];
        video_iv[..4].copy_from_slice(b"RMVD");
        video_iv[4..12].copy_from_slice(&session_id);

        let hello_key = alg.packet_key(AeadKey::from(key), Iv::new(hello_iv));
        let video_key = alg.packet_key(AeadKey::from(key), Iv::new(video_iv));
        debug_assert_eq!(hello_key.tag_len(), UDP_AEAD_TAG_LEN);
        debug_assert_eq!(video_key.tag_len(), UDP_AEAD_TAG_LEN);

        Ok(Self {
            session_id,
            hello_key,
            video_key,
        })
    }

    /// Generates cryptographically random `session_id` (8 bytes) and AEAD `key` (32 bytes)
    /// using `ring::rand::SystemRandom` via `rustls::crypto::ring`.
    pub fn generate_credentials() -> Result<([u8; 8], [u8; 32])> {
        let rng = default_provider().secure_random;
        let mut session_id = [0u8; 8];
        let mut key = [0u8; 32];
        rng.fill(&mut session_id)
            .map_err(|_| anyhow!("Randomness unavailable for UDP session ID."))?;
        rng.fill(&mut key)
            .map_err(|_| anyhow!("Randomness unavailable for UDP video key."))?;
        Ok((session_id, key))
    }

    /// Generates a cryptographically random 64-bit nonce for `UDP_HELLO`.
    pub fn random_nonce() -> Result<u64> {
        let rng = default_provider().secure_random;
        let mut bytes = [0u8; 8];
        rng.fill(&mut bytes)
            .map_err(|_| anyhow!("Randomness unavailable for UDP hello nonce."))?;
        Ok(u64::from_be_bytes(bytes))
    }

    /// Builds an authenticated `UDP_HELLO` probe packet:
    /// `[0xFA][session_id: 8][nonce: 8][Poly1305 tag: 16]`.
    pub fn seal_hello(&self, nonce: u64) -> Result<[u8; UDP_HELLO_SIZE]> {
        let mut packet = [0u8; UDP_HELLO_SIZE];
        packet[0] = UDP_HELLO_MAGIC;
        packet[1..9].copy_from_slice(&self.session_id);
        packet[9..17].copy_from_slice(&nonce.to_be_bytes());
        let mut empty = [];
        let tag = self
            .hello_key
            .encrypt_in_place(nonce, &packet[..UDP_HELLO_HEADER_SIZE], &mut empty)
            .map_err(|_| anyhow!("Failed to authenticate UDP_HELLO packet."))?;
        packet[UDP_HELLO_HEADER_SIZE..].copy_from_slice(tag.as_ref());
        Ok(packet)
    }

    /// Verifies an incoming `UDP_HELLO` probe packet and returns its nonce on success.
    pub fn verify_hello(&self, packet: &[u8]) -> Result<u64> {
        ensure!(
            packet.len() == UDP_HELLO_SIZE && packet[0] == UDP_HELLO_MAGIC,
            "Malformed UDP_HELLO packet."
        );
        ensure!(
            bool::from(packet[1..9].ct_eq(&self.session_id)),
            "UDP_HELLO session ID mismatch."
        );
        let nonce = u64::from_be_bytes(packet[9..17].try_into()?);
        let mut tag = [0u8; UDP_AEAD_TAG_LEN];
        tag.copy_from_slice(&packet[UDP_HELLO_HEADER_SIZE..]);
        self.hello_key
            .decrypt_in_place(nonce, &packet[..UDP_HELLO_HEADER_SIZE], &mut tag)
            .map_err(|_| anyhow!("UDP_HELLO authentication failed."))?;
        Ok(nonce)
    }

    /// Encrypts and authenticates a FEC video shard into `out`:
    /// `[0xFB][session_id: 8][packet_seq: 8][send_time_us: 4][flags: 1][ciphertext][tag: 16]`.
    pub fn seal_video_packet(
        &self,
        packet_seq: u64,
        send_time_us: u32,
        flags: u8,
        plaintext: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        ensure!(
            !plaintext.is_empty(),
            "UDP video packet payload must be non-empty."
        );
        out.clear();
        out.reserve(UDP_VIDEO_OVERHEAD + plaintext.len());
        out.push(UDP_VIDEO_MAGIC);
        out.extend_from_slice(&self.session_id);
        out.extend_from_slice(&packet_seq.to_be_bytes());
        out.extend_from_slice(&send_time_us.to_be_bytes());
        out.push(flags);
        out.extend_from_slice(plaintext);

        let (header, payload) = out.split_at_mut(UDP_VIDEO_HEADER_SIZE);
        let tag = self
            .video_key
            .encrypt_in_place(packet_seq, header, payload)
            .map_err(|_| anyhow!("Failed to encrypt UDP video packet."))?;
        out.extend_from_slice(tag.as_ref());
        Ok(())
    }

    /// Convenience helper allocating a fresh `Vec<u8>` for a sealed video packet.
    #[cfg(test)]
    pub fn seal_video_to_vec(
        &self,
        packet_seq: u64,
        send_time_us: u32,
        flags: u8,
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(UDP_VIDEO_OVERHEAD + plaintext.len());
        self.seal_video_packet(packet_seq, send_time_us, flags, plaintext, &mut out)?;
        Ok(out)
    }

    /// Authenticates and decrypts an incoming raw UDP video packet in place.
    pub fn open_video_packet<'a>(&self, buf: &'a mut [u8]) -> Result<OpenedUdpVideoPacket<'a>> {
        ensure!(
            buf.len() > UDP_VIDEO_OVERHEAD && buf[0] == UDP_VIDEO_MAGIC,
            "Malformed UDP video packet."
        );
        ensure!(
            bool::from(buf[1..9].ct_eq(&self.session_id)),
            "UDP video session ID mismatch."
        );
        let packet_seq = u64::from_be_bytes(buf[9..17].try_into()?);
        let send_time_us = u32::from_be_bytes(buf[17..21].try_into()?);
        let flags = buf[21];

        let (header, ciphertext_and_tag) = buf.split_at_mut(UDP_VIDEO_HEADER_SIZE);
        let payload = self
            .video_key
            .decrypt_in_place(packet_seq, header, ciphertext_and_tag)
            .map_err(|_| anyhow!("UDP video packet authentication failed."))?;

        Ok(OpenedUdpVideoPacket {
            packet_seq,
            send_time_us,
            flags,
            payload,
        })
    }
}

/// Sliding-window anti-replay filter (1024-packet window) for authenticated UDP packets.
#[derive(Clone, Debug, Default)]
pub struct UdpReplayFilter {
    highest_seq: u64,
    initialized: bool,
    window: [u64; 16],
}

impl UdpReplayFilter {
    const WINDOW_BITS: u64 = 16 * 64;

    /// Returns `true` if `seq` has not been seen yet and records it; `false` if duplicate or
    /// older than the 1024-packet replay window.
    pub fn check_and_record(&mut self, seq: u64) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.highest_seq = seq;
            self.window = [0; 16];
            self.set_bit(0);
            return true;
        }
        if seq > self.highest_seq {
            let shift = seq - self.highest_seq;
            self.shift_window(shift);
            self.highest_seq = seq;
            self.set_bit(0);
            return true;
        }
        let delta = self.highest_seq - seq;
        if delta >= Self::WINDOW_BITS {
            return false;
        }
        if self.get_bit(delta) {
            return false;
        }
        self.set_bit(delta);
        true
    }

    fn get_bit(&self, delta: u64) -> bool {
        let word = (delta / 64) as usize;
        let bit = delta % 64;
        (self.window[word] & (1u64 << bit)) != 0
    }

    fn set_bit(&mut self, delta: u64) {
        let word = (delta / 64) as usize;
        let bit = delta % 64;
        self.window[word] |= 1u64 << bit;
    }

    fn shift_window(&mut self, shift: u64) {
        if shift >= Self::WINDOW_BITS {
            self.window = [0; 16];
            return;
        }
        let word_shift = (shift / 64) as usize;
        let bit_shift = (shift % 64) as u32;
        if word_shift > 0 {
            for i in (word_shift..16).rev() {
                self.window[i] = self.window[i - word_shift];
            }
            for slot in self.window.iter_mut().take(word_shift) {
                *slot = 0;
            }
        }
        if bit_shift > 0 {
            for i in (1..16).rev() {
                self.window[i] =
                    (self.window[i] << bit_shift) | (self.window[i - 1] >> (64 - bit_shift));
            }
            self.window[0] <<= bit_shift;
        }
    }
}

/// Binds a non-blocking IPv4 Tokio UDP socket with 4 MiB send/recv buffers (with graceful
/// fallback to 2 MiB / 1 MiB when OS `rmem_max`/`wmem_max` is lower).
pub fn bind_udp_video_socket(address: SocketAddrV4) -> io::Result<Arc<tokio::net::UdpSocket>> {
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
    socket.set_nonblocking(true)?;
    let std_socket: std::net::UdpSocket = socket.into();
    Ok(Arc::new(tokio::net::UdpSocket::from_std(std_socket)?))
}

/// Fast-path raw UDP send that avoids async poll overhead when the 4 MiB kernel send buffer
/// is immediately writable, falling back cleanly to `send_to().await` on `WouldBlock`.
pub async fn send_datagram_fast(
    socket: &tokio::net::UdpSocket,
    buf: &[u8],
    target: SocketAddr,
) -> io::Result<usize> {
    match socket.try_send_to(buf, target) {
        Ok(sent) => Ok(sent),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => socket.send_to(buf, target).await,
        Err(err) => Err(err),
    }
}

/// Host-side raw UDP video sender state + background authenticated `UDP_HELLO` listener.
pub struct HostUdpVideoChannel {
    socket: Arc<tokio::net::UdpSocket>,
    cipher: Arc<UdpVideoCipher>,
    peer_addr: Arc<StdMutex<Option<SocketAddr>>>,
    active: Arc<AtomicBool>,
    next_packet_seq: AtomicU64,
    tx_bytes: Arc<AtomicU64>,
    tx_packets: Arc<AtomicU64>,
    started_at: StdInstant,
    hello_task: JoinHandle<()>,
}

impl HostUdpVideoChannel {
    /// Binds an ephemeral raw UDP video socket on `local_ip:0`, generates fresh session
    /// credentials, spawns the authenticated `UDP_HELLO` listener, and returns the channel
    /// alongside the `UdpVideoOffer` to send over QUIC.
    pub fn bind(
        local_ip: Ipv4Addr,
        expected_peer_ip: Ipv4Addr,
        supports_rfi: bool,
    ) -> Result<(Self, UdpVideoOffer)> {
        let socket = bind_udp_video_socket(SocketAddrV4::new(local_ip, 0))?;
        let local_port = match socket.local_addr()? {
            SocketAddr::V4(addr) => addr.port(),
            _ => anyhow::bail!("Expected IPv4 UDP video socket."),
        };
        let (session_id, key) = UdpVideoCipher::generate_credentials()?;
        let cipher = Arc::new(UdpVideoCipher::new(session_id, key)?);
        let offer = UdpVideoOffer {
            udp_port: local_port,
            session_id,
            key,
            supports_rfi,
        };
        let peer_addr = Arc::new(StdMutex::new(None));
        let active = Arc::new(AtomicBool::new(false));
        let hello_task = tokio::spawn(host_hello_listener(
            socket.clone(),
            cipher.clone(),
            expected_peer_ip,
            peer_addr.clone(),
            active.clone(),
        ));
        Ok((
            Self {
                socket,
                cipher,
                peer_addr,
                active,
                next_packet_seq: AtomicU64::new(1),
                tx_bytes: Arc::new(AtomicU64::new(0)),
                tx_packets: Arc::new(AtomicU64::new(0)),
                started_at: StdInstant::now(),
                hello_task,
            },
            offer,
        ))
    }

    pub fn active_handle(&self) -> Arc<AtomicBool> {
        self.active.clone()
    }

    pub fn tx_bytes_handle(&self) -> Arc<AtomicU64> {
        self.tx_bytes.clone()
    }

    pub fn tx_packets_handle(&self) -> Arc<AtomicU64> {
        self.tx_packets.clone()
    }

    pub fn active_peer(&self) -> Option<SocketAddr> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        *self.peer_addr.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Encrypts one FEC shard into `scratch` and sends it to `peer`.
    pub async fn send_shard(
        &self,
        peer: SocketAddr,
        shard: &[u8],
        rfi_recovery: bool,
        scratch: &mut Vec<u8>,
    ) -> Result<usize> {
        let packet_seq = self.next_packet_seq.fetch_add(1, Ordering::Relaxed);
        let send_time_us = self.started_at.elapsed().as_micros() as u32;
        let flags = if rfi_recovery {
            UDP_FLAG_RFI_RECOVERY
        } else {
            0
        };
        self.cipher
            .seal_video_packet(packet_seq, send_time_us, flags, shard, scratch)?;
        let sent = send_datagram_fast(&self.socket, scratch, peer).await?;
        self.tx_bytes.fetch_add(sent as u64, Ordering::Relaxed);
        self.tx_packets.fetch_add(1, Ordering::Relaxed);
        Ok(sent)
    }
}

impl Drop for HostUdpVideoChannel {
    fn drop(&mut self) {
        self.hello_task.abort();
    }
}

async fn host_hello_listener(
    socket: Arc<tokio::net::UdpSocket>,
    cipher: Arc<UdpVideoCipher>,
    expected_peer_ip: Ipv4Addr,
    peer_addr: Arc<StdMutex<Option<SocketAddr>>>,
    active: Arc<AtomicBool>,
) {
    let mut buf = [0u8; 128];
    loop {
        let Ok((len, src)) = socket.recv_from(&mut buf).await else {
            return;
        };
        let SocketAddr::V4(src_v4) = src else {
            continue;
        };
        if !network::is_allowed_peer(src) || *src_v4.ip() != expected_peer_ip {
            continue;
        }
        if cipher.verify_hello(&buf[..len]).is_ok() {
            *peer_addr.lock().unwrap_or_else(|e| e.into_inner()) = Some(src);
            active.store(true, Ordering::Release);
        }
    }
}

/// Viewer-side raw UDP video receiver + spaced `UDP_HELLO` probe sender.
pub struct ViewerUdpVideoChannel {
    socket: Arc<tokio::net::UdpSocket>,
    host_addr: SocketAddr,
    cipher: Arc<UdpVideoCipher>,
    replay: UdpReplayFilter,
    probe_task: JoinHandle<()>,
}

impl ViewerUdpVideoChannel {
    /// Binds a local IPv4 UDP socket (`local_ip:0`, 4 MiB recv buffer) and spawns 3 spaced
    /// authenticated `UDP_HELLO` probes to `host_addr` so the host learns the viewer's exact
    /// UDP port and punches stateful firewalls.
    pub fn connect(local_ip: Ipv4Addr, host_ip: Ipv4Addr, offer: UdpVideoOffer) -> Result<Self> {
        ensure!(offer.udp_port != 0, "UDP video offer has zero port.");
        let socket = bind_udp_video_socket(SocketAddrV4::new(local_ip, 0))?;
        let host_addr = SocketAddr::V4(SocketAddrV4::new(host_ip, offer.udp_port));
        let cipher = Arc::new(UdpVideoCipher::new(offer.session_id, offer.key)?);
        let probe_socket = socket.clone();
        let probe_cipher = cipher.clone();
        let probe_task = tokio::spawn(async move {
            for delay in UDP_HELLO_PROBE_DELAYS {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let Ok(nonce) = UdpVideoCipher::random_nonce() else {
                    break;
                };
                let Ok(hello) = probe_cipher.seal_hello(nonce) else {
                    break;
                };
                let _ = probe_socket.send_to(&hello, host_addr).await;
            }
        });
        Ok(Self {
            socket,
            host_addr,
            cipher,
            replay: UdpReplayFilter::default(),
            probe_task,
        })
    }

    pub async fn recv_raw(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.socket.recv_from(buf).await
    }

    pub fn try_recv_raw(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.socket.try_recv_from(buf)
    }

    /// Validates source address, authenticates & decrypts a raw UDP video packet in place,
    /// and rejects replayed sequence numbers.
    pub fn open_from<'a>(
        &mut self,
        src: SocketAddr,
        buf: &'a mut [u8],
    ) -> Option<OpenedUdpVideoPacket<'a>> {
        if src != self.host_addr {
            return None;
        }
        let opened = self.cipher.open_video_packet(buf).ok()?;
        if !self.replay.check_and_record(opened.packet_seq) {
            return None;
        }
        Some(opened)
    }
}

impl Drop for ViewerUdpVideoChannel {
    fn drop(&mut self) {
        self.probe_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udp_video_offer_round_trips_and_rejects_invalid() {
        let (session_id, key) = UdpVideoCipher::generate_credentials().unwrap();
        let offer = UdpVideoOffer {
            udp_port: 54321,
            session_id,
            key,
            supports_rfi: true,
        };
        let encoded = offer.encode();
        assert_eq!(encoded.len(), UDP_VIDEO_OFFER_SIZE);
        assert_eq!(UdpVideoOffer::decode(&encoded).unwrap(), offer);

        let mut bad_tag = encoded;
        bad_tag[0] = 0x99;
        assert!(UdpVideoOffer::decode(&bad_tag).is_err());

        let mut bad_rfi = encoded;
        bad_rfi[43] = 2;
        assert!(UdpVideoOffer::decode(&bad_rfi).is_err());
        assert!(UdpVideoOffer::decode(&encoded[..10]).is_err());
    }

    #[test]
    fn udp_hello_authenticates_and_rejects_tampering() {
        let (session_id, key) = UdpVideoCipher::generate_credentials().unwrap();
        let cipher = UdpVideoCipher::new(session_id, key).unwrap();
        let nonce = 0x0123_4567_89AB_CDEF;
        let hello = cipher.seal_hello(nonce).unwrap();
        assert_eq!(hello.len(), UDP_HELLO_SIZE);
        assert_eq!(hello[0], UDP_HELLO_MAGIC);
        assert_eq!(cipher.verify_hello(&hello).unwrap(), nonce);

        // Flip every region: magic, session_id, nonce, tag.
        for idx in [0usize, 1, 8, 9, 16, 17, UDP_HELLO_SIZE - 1] {
            let mut tampered = hello;
            tampered[idx] ^= 0x01;
            assert!(
                cipher.verify_hello(&tampered).is_err(),
                "tampered UDP_HELLO byte {idx} must be rejected"
            );
        }

        // Wrong key must reject.
        let mut wrong_key = key;
        wrong_key[0] ^= 0x80;
        let other = UdpVideoCipher::new(session_id, wrong_key).unwrap();
        assert!(other.verify_hello(&hello).is_err());
    }

    #[test]
    fn udp_video_packet_aead_round_trip_and_tamper_rejection() {
        let (session_id, key) = UdpVideoCipher::generate_credentials().unwrap();
        let sender = UdpVideoCipher::new(session_id, key).unwrap();
        let receiver = UdpVideoCipher::new(session_id, key).unwrap();

        let plaintext = b"\xFEfake-fec-video-shard-payload-0123456789abcdef";
        let wire = sender
            .seal_video_to_vec(42, 987_654, UDP_FLAG_RFI_RECOVERY, plaintext)
            .unwrap();
        assert_eq!(wire.len(), UDP_VIDEO_OVERHEAD + plaintext.len());
        assert_eq!(wire[0], UDP_VIDEO_MAGIC);
        // Ciphertext must not leak plaintext verbatim.
        assert_ne!(
            &wire[UDP_VIDEO_HEADER_SIZE..UDP_VIDEO_HEADER_SIZE + plaintext.len()],
            plaintext
        );

        let mut buf = wire.clone();
        let opened = receiver.open_video_packet(&mut buf).unwrap();
        assert_eq!(opened.packet_seq, 42);
        assert_eq!(opened.send_time_us, 987_654);
        assert_eq!(opened.flags, UDP_FLAG_RFI_RECOVERY);
        assert_eq!(opened.payload, plaintext);

        // Tampering any header byte (AAD), ciphertext byte, or tag byte must fail authentication.
        for idx in [
            0usize,
            1,
            8,
            9,
            16,
            17,
            20,
            21,
            UDP_VIDEO_HEADER_SIZE,
            UDP_VIDEO_HEADER_SIZE + plaintext.len() / 2,
            wire.len() - 1,
        ] {
            let mut tampered = wire.clone();
            tampered[idx] ^= 0x40;
            assert!(
                receiver.open_video_packet(&mut tampered).is_err(),
                "tampered UDP video byte {idx} must fail AEAD open"
            );
        }

        // Truncated packet must fail.
        let mut truncated = wire[..UDP_VIDEO_OVERHEAD].to_vec();
        assert!(receiver.open_video_packet(&mut truncated).is_err());

        // Different key must fail.
        let mut wrong_key = key;
        wrong_key[31] ^= 0x01;
        let wrong_receiver = UdpVideoCipher::new(session_id, wrong_key).unwrap();
        let mut copy = wire.clone();
        assert!(wrong_receiver.open_video_packet(&mut copy).is_err());
    }

    #[test]
    fn replay_filter_allows_reordering_and_rejects_duplicates() {
        let mut filter = UdpReplayFilter::default();
        assert!(filter.check_and_record(10));
        assert!(!filter.check_and_record(10));
        assert!(filter.check_and_record(12));
        assert!(filter.check_and_record(11));
        assert!(!filter.check_and_record(11));
        assert!(filter.check_and_record(1));
        assert!(!filter.check_and_record(1));
        assert!(filter.check_and_record(2000));
        // Sequence 10 is now > 1024 packets behind 2000 and must be rejected.
        assert!(!filter.check_and_record(10));
        assert!(filter.check_and_record(1500));
        assert!(!filter.check_and_record(1500));
    }
}
