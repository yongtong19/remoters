//! Authenticated, encrypted raw UDP video data plane.
//!
//! Runs alongside QUIC so bulk FEC-protected video shards bypass QUIC's single-flow
//! congestion window and ACK state machine while QUIC retains handshake, pairing auth,
//! control, input, audio, clipboard, cursor, file transfer, and transparent fallback.

#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::io::IoSlice;
use std::{
    collections::VecDeque,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        Arc, Condvar, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant as StdInstant},
};

use anyhow::{Context, Result, anyhow, ensure};
use bytes::Bytes;
use rustls::{
    SupportedCipherSuite,
    crypto::{
        cipher::{AeadKey, Iv},
        ring::{cipher_suite::TLS13_CHACHA20_POLY1305_SHA256, default_provider},
    },
    quic::PacketKey,
};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use socket2::{MsgHdr, SockRef};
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

/// Bounded capacity (in FEC shards) of the dedicated OS pacer queue (~4–8 frames).
pub const UDP_PACER_QUEUE_CAPACITY: usize = 512;
/// Maximum consecutive same-size packets coalesced into one UDP GSO super-datagram.
pub const UDP_GSO_MAX_SEGMENTS: usize = 10;
/// Maximum total payload bytes coalesced into one UDP GSO super-datagram (<= 16 KiB).
pub const UDP_GSO_MAX_BYTES: usize = 16 * 1024;

/// Micro-burst pacing granularity (~0.6 ms) so every frame ships in 5–10 packet flights
/// rather than dumping 48–195 back-to-back UDP packets into consumer Wi-Fi AP/NIC queues.
pub(crate) const PACING_BURST_DURATION: Duration = Duration::from_micros(600);
/// Maximum elapsed sleep duration credited after a deliberate pacing wait oversleeps,
/// keeping wakeups bounded to 2x micro-burst (24 KiB WAN / 128 KiB LAN) so OS timer jitter
/// never reintroduces large multi-packet bursts.
const PACING_OVERSLEEP_CAP_DURATION: Duration = Duration::from_millis(4);
/// Pacing gain: 2.5x target bitrate so frames drain cleanly with headroom while preventing
/// unpaced line-rate blasts into Wi-Fi airtime.
const PACING_GAIN_NUM: u64 = 5;
const PACING_GAIN_DEN: u64 = 2;
pub(crate) const MIN_PACING_TARGET_BPS: u64 = 5_000_000;
pub(crate) const MAX_PACING_TARGET_BPS: u64 = 200_000_000;
const MIN_PACING_BURST_BYTES: usize = 6 * 1024;
const MAX_PACING_BURST_BYTES: usize = 12 * 1024;
const MAX_PACING_OVERSLEEP_BYTES: usize = MAX_PACING_BURST_BYTES * 2;

/// Path eligibility threshold for relaxed gigabit-LAN pacing (`min_rtt < 2 ms` and `loss == 0`).
pub(crate) const LAN_MAX_MIN_RTT: Duration = Duration::from_millis(2);
/// Cooldown after any loss or queuing spike before re-enabling relaxed LAN pacing.
pub(crate) const LAN_LOSS_COOLDOWN: Duration = Duration::from_secs(5);
/// Relaxed LAN pacing window (1 ms, 5x target bitrate, 32–64 KiB burst) so VBR drag
/// frames and keyframes drain across gigabit LAN without micro-burst stretching.
pub(crate) const LAN_PACING_BURST_DURATION: Duration = Duration::from_millis(1);
const LAN_PACING_GAIN_NUM: u64 = 5;
const LAN_PACING_GAIN_DEN: u64 = 1;
const LAN_MIN_PACING_BURST_BYTES: usize = 32 * 1024;
const LAN_MAX_PACING_BURST_BYTES: usize = 64 * 1024;
const LAN_MAX_PACING_OVERSLEEP_BYTES: usize = LAN_MAX_PACING_BURST_BYTES * 2;

/// Tracks whether the active network path qualifies for relaxed gigabit-LAN pacing
/// (`min_rtt < 2 ms` and zero recent packet loss or delay-gradient congestion).
#[derive(Debug, Default)]
pub(crate) struct LanPathTracker {
    last_lost_packets: u64,
    last_erased_frames: u64,
    last_recovered_frames: u64,
    last_loss_or_congestion: Option<StdInstant>,
}

impl LanPathTracker {
    pub(crate) fn observe(
        &mut self,
        min_rtt: Option<Duration>,
        lost_packets: Option<u64>,
        erased_frames: u64,
        recovered_frames: u64,
        delay_congested: bool,
        now: StdInstant,
    ) -> bool {
        let new_quic_loss = lost_packets.is_some_and(|lost| {
            let increased = lost > self.last_lost_packets;
            self.last_lost_packets = self.last_lost_packets.max(lost);
            increased
        });
        let new_fec_loss = erased_frames > self.last_erased_frames
            || recovered_frames > self.last_recovered_frames;
        self.last_erased_frames = self.last_erased_frames.max(erased_frames);
        self.last_recovered_frames = self.last_recovered_frames.max(recovered_frames);

        if new_quic_loss || new_fec_loss || delay_congested {
            self.last_loss_or_congestion = Some(now);
            return false;
        }

        let Some(rtt) = min_rtt else {
            return false;
        };
        if rtt >= LAN_MAX_MIN_RTT {
            return false;
        }

        match self.last_loss_or_congestion {
            None => true,
            Some(ts) => now.saturating_duration_since(ts) >= LAN_LOSS_COOLDOWN,
        }
    }
}

/// Application-layer token-bucket packet pacer emitting ~0.6 ms (6–12 KiB) micro-bursts
/// at 2.5x target bitrate on WAN/Wi-Fi, or relaxed 5x (32–64 KiB) bursts on loss-free
/// sub-2 ms gigabit LAN so VBR drag frames drain smoothly without stalling.
#[derive(Clone, Debug)]
pub(crate) struct PacketPacer {
    target_bitrate_bps: u64,
    lan_mode: bool,
    rate_bytes_per_sec: f64,
    burst_bytes: f64,
    tokens: f64,
    last_refill: StdInstant,
}

impl PacketPacer {
    pub(crate) fn new(target_bitrate_bps: u64, now: StdInstant) -> Self {
        let clamped = target_bitrate_bps.clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS);
        let (rate_bytes_per_sec, burst_bytes) = Self::compute_params(clamped, false);
        Self {
            target_bitrate_bps: clamped,
            lan_mode: false,
            rate_bytes_per_sec,
            burst_bytes,
            tokens: burst_bytes,
            last_refill: now,
        }
    }

    fn compute_params(target_bitrate_bps: u64, lan_mode: bool) -> (f64, f64) {
        let (gain_num, gain_den, burst_dur, min_burst, max_burst) = if lan_mode {
            (
                LAN_PACING_GAIN_NUM,
                LAN_PACING_GAIN_DEN,
                LAN_PACING_BURST_DURATION,
                LAN_MIN_PACING_BURST_BYTES,
                LAN_MAX_PACING_BURST_BYTES,
            )
        } else {
            (
                PACING_GAIN_NUM,
                PACING_GAIN_DEN,
                PACING_BURST_DURATION,
                MIN_PACING_BURST_BYTES,
                MAX_PACING_BURST_BYTES,
            )
        };
        let paced_bps = target_bitrate_bps.saturating_mul(gain_num) / gain_den;
        let rate_bytes_per_sec = (paced_bps as f64) / 8.0;
        let burst = (rate_bytes_per_sec * burst_dur.as_secs_f64())
            .clamp(min_burst as f64, max_burst as f64);
        (rate_bytes_per_sec, burst)
    }

    fn burst_duration(&self) -> Duration {
        if self.lan_mode {
            LAN_PACING_BURST_DURATION
        } else {
            PACING_BURST_DURATION
        }
    }

    pub(crate) fn set_lan_mode(&mut self, lan_mode: bool, now: StdInstant) {
        if self.lan_mode == lan_mode {
            return;
        }
        let idle = now.saturating_duration_since(self.last_refill) >= self.burst_duration();
        self.refill(now);
        self.lan_mode = lan_mode;
        let (rate_bytes_per_sec, burst_bytes) =
            Self::compute_params(self.target_bitrate_bps, lan_mode);
        self.rate_bytes_per_sec = rate_bytes_per_sec;
        self.burst_bytes = burst_bytes;
        if idle {
            self.tokens = self.burst_bytes;
        } else {
            self.tokens = self.tokens.min(self.burst_bytes);
        }
    }

    pub(crate) fn set_target_bitrate_bps(&mut self, target_bitrate_bps: u64, now: StdInstant) {
        let clamped = target_bitrate_bps.clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS);
        if clamped == self.target_bitrate_bps {
            return;
        }
        self.refill(now);
        let (rate_bytes_per_sec, burst_bytes) = Self::compute_params(clamped, self.lan_mode);
        self.target_bitrate_bps = clamped;
        self.rate_bytes_per_sec = rate_bytes_per_sec;
        self.burst_bytes = burst_bytes;
        self.tokens = self.tokens.min(self.burst_bytes);
    }

    pub(crate) fn rate_bytes_per_sec(&self) -> f64 {
        self.rate_bytes_per_sec
    }

    #[cfg(test)]
    pub(crate) fn is_lan_mode(&self) -> bool {
        self.lan_mode
    }

    #[cfg(test)]
    pub(crate) fn burst_bytes(&self) -> usize {
        self.burst_bytes as usize
    }

    #[cfg(test)]
    pub(crate) fn pacing_rate_bps(&self) -> u64 {
        (self.rate_bytes_per_sec * 8.0).round() as u64
    }

    fn oversleep_cap_bytes(&self) -> f64 {
        let max_oversleep = if self.lan_mode {
            LAN_MAX_PACING_OVERSLEEP_BYTES
        } else {
            MAX_PACING_OVERSLEEP_BYTES
        };
        (self.rate_bytes_per_sec * PACING_OVERSLEEP_CAP_DURATION.as_secs_f64())
            .clamp(self.burst_bytes, max_oversleep as f64)
    }

    fn refill(&mut self, now: StdInstant) {
        let elapsed = now.saturating_duration_since(self.last_refill);
        if !elapsed.is_zero() {
            // Preserve earned post-sleep catch-up credit while actively draining packets,
            // but clamp back to the configured burst ceiling after an idle gap so waking
            // from an idle desktop never dumps an unbounded burst.
            let cap = if elapsed >= self.burst_duration() {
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
    /// micro-burst, or the sleep duration required to accumulate a fresh ~0.6 ms burst
    /// before sending.
    pub(crate) fn take_or_delay(&mut self, bytes: usize, now: StdInstant) -> Duration {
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

    /// Consumes `bytes` tokens immediately without sleeping when the current micro-burst
    /// still has enough credit, leaving tokens untouched otherwise.
    pub(crate) fn try_take_immediate(&mut self, bytes: usize, now: StdInstant) -> bool {
        self.refill(now);
        let needed = bytes as f64;
        if self.tokens >= needed {
            self.tokens -= needed;
            true
        } else {
            false
        }
    }

    /// Consumes `bytes` tokens immediately after waking from the delay returned by
    /// [`Self::take_or_delay`].
    ///
    /// Credits the actual elapsed sleep duration up to the 24 KiB catch-up cap so normal
    /// timer jitter keeps throughput steady without unleashing multi-frame bursts.
    pub(crate) fn consume_after_sleep(&mut self, bytes: usize, now: StdInstant) {
        let elapsed = now.saturating_duration_since(self.last_refill);
        if !elapsed.is_zero() {
            let cap = self.oversleep_cap_bytes();
            self.tokens = (self.tokens + elapsed.as_secs_f64() * self.rate_bytes_per_sec).min(cap);
            self.last_refill = now;
        }
        self.tokens -= bytes as f64;
    }
}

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
    bind_udp_video_sockets(address).map(|(tokio_socket, _)| tokio_socket)
}

fn bind_udp_video_sockets(
    address: SocketAddrV4,
) -> io::Result<(Arc<tokio::net::UdpSocket>, std::net::UdpSocket)> {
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
    let pacer_socket = std_socket.try_clone()?;
    Ok((
        Arc::new(tokio::net::UdpSocket::from_std(std_socket)?),
        pacer_socket,
    ))
}

#[derive(Clone, Debug)]
struct QueuedUdpShard {
    frame_seq: Option<u64>,
    peer: SocketAddr,
    shard: Bytes,
    rfi_recovery: bool,
    deadline: StdInstant,
}

struct PacerQueueState {
    shards: VecDeque<QueuedUdpShard>,
    closed: bool,
}

struct UdpPacerShared {
    queue: StdMutex<PacerQueueState>,
    wake: Condvar,
    shutdown: AtomicBool,
    #[cfg(windows)]
    shutdown_event: Option<super::quic::WindowsShutdownEvent>,
    shutdown_lock: StdMutex<()>,
    shutdown_wake: Condvar,
    target_bitrate_bps: Arc<AtomicU64>,
    lan_mode: Arc<AtomicBool>,
    tx_bytes: Arc<AtomicU64>,
    tx_packets: Arc<AtomicU64>,
    gso_batches_sent: Arc<AtomicU64>,
    gso_enabled: AtomicBool,
    gso_fallback_active: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU64>,
    recovery_requested: Arc<AtomicBool>,
}

/// Reusable contiguous buffer holding 1..=N consecutive same-size encrypted UDP video
/// packets destined for the same `SocketAddr` within a single micro-burst.
#[derive(Clone, Debug)]
pub(crate) struct GsoBatch {
    pub(crate) peer: SocketAddr,
    pub(crate) segment_size: usize,
    pub(crate) packet_count: usize,
    pub(crate) buf: Vec<u8>,
}

impl GsoBatch {
    pub(crate) fn with_capacity(cap_bytes: usize) -> Self {
        Self {
            peer: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
            segment_size: 0,
            packet_count: 0,
            buf: Vec::with_capacity(cap_bytes),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.segment_size = 0;
        self.packet_count = 0;
        self.buf.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.packet_count == 0
    }

    #[cfg(test)]
    pub(crate) fn can_accept(
        &self,
        peer: SocketAddr,
        packet_len: usize,
        max_packets: usize,
        max_bytes: usize,
    ) -> bool {
        if packet_len == 0 {
            return false;
        }
        if self.packet_count == 0 {
            return max_packets >= 1;
        }
        self.peer == peer
            && self.segment_size == packet_len
            && self.packet_count < max_packets
            && self.buf.len() + packet_len <= max_bytes
    }

    pub(crate) fn push_packet(&mut self, peer: SocketAddr, packet: &[u8]) {
        if self.packet_count == 0 {
            self.peer = peer;
            self.segment_size = packet.len();
        } else {
            debug_assert_eq!(self.peer, peer);
            debug_assert_eq!(self.segment_size, packet.len());
        }
        self.buf.extend_from_slice(packet);
        self.packet_count += 1;
    }

    pub(crate) fn segments(&self) -> impl Iterator<Item = &[u8]> {
        let seg = self.segment_size.max(1);
        (0..self.packet_count).map(move |idx| {
            let start = idx * seg;
            &self.buf[start..start + self.segment_size]
        })
    }
}

/// Groups consecutive same-size packets destined for the same peer into GSO batches bounded
/// by `max_packets` and `max_bytes`.
#[cfg(test)]
pub(crate) fn plan_gso_batches(
    packets: &[(SocketAddr, &[u8])],
    max_packets: usize,
    max_bytes: usize,
) -> Vec<GsoBatch> {
    let mut batches = Vec::new();
    let mut current = GsoBatch::with_capacity(max_bytes);
    for &(peer, pkt) in packets {
        if pkt.is_empty() {
            continue;
        }
        if !current.is_empty() && !current.can_accept(peer, pkt.len(), max_packets, max_bytes) {
            batches.push(current);
            current = GsoBatch::with_capacity(max_bytes);
        }
        current.push_packet(peer, pkt);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

trait UdpBatchTransport {
    fn supports_gso(&self) -> bool;
    fn send_gso(&self, peer: SocketAddr, buf: &[u8], segment_size: usize) -> io::Result<usize>;
    fn send_single(&self, peer: SocketAddr, buf: &[u8]) -> io::Result<usize>;
}

struct SocketUdpBatchTransport<'a> {
    socket: &'a std::net::UdpSocket,
    shutdown: &'a AtomicBool,
}

impl SocketUdpBatchTransport<'_> {
    fn retry_nonblocking<F>(&self, mut op: F) -> io::Result<usize>
    where
        F: FnMut() -> io::Result<usize>,
    {
        const MAX_WOULDBLOCK_WAIT: Duration = Duration::from_millis(5);
        let mut waited = Duration::ZERO;
        loop {
            match op() {
                Ok(n) => return Ok(n),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if self.shutdown.load(Ordering::Acquire) || waited >= MAX_WOULDBLOCK_WAIT {
                        return Err(err);
                    }
                    let step = Duration::from_micros(50);
                    std::thread::sleep(step);
                    waited += step;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[repr(C, align(8))]
struct AlignedCmsgBuf([u8; 32]);

#[cfg(target_os = "linux")]
fn encode_linux_gso_cmsg(segment_size: u16, buf: &mut AlignedCmsgBuf) -> usize {
    const SOL_UDP: i32 = 17;
    const UDP_SEGMENT: i32 = 103;
    #[repr(C)]
    struct LinuxCmsgHdr {
        cmsg_len: usize,
        cmsg_level: i32,
        cmsg_type: i32,
    }
    const fn cmsg_align(len: usize) -> usize {
        let align = std::mem::align_of::<usize>();
        (len + align - 1) & !(align - 1)
    }
    let data_offset = cmsg_align(std::mem::size_of::<LinuxCmsgHdr>());
    let cmsg_len = data_offset + std::mem::size_of::<u16>();
    let cmsg_space = data_offset + cmsg_align(std::mem::size_of::<u16>());
    let hdr = LinuxCmsgHdr {
        cmsg_len,
        cmsg_level: SOL_UDP,
        cmsg_type: UDP_SEGMENT,
    };
    buf.0[..cmsg_space].fill(0);
    // SAFETY: `AlignedCmsgBuf` is 8-byte aligned and 32 bytes >= `cmsg_space` (<= 24 bytes).
    unsafe {
        std::ptr::write(buf.0.as_mut_ptr().cast::<LinuxCmsgHdr>(), hdr);
    }
    buf.0[data_offset..data_offset + 2].copy_from_slice(&segment_size.to_ne_bytes());
    cmsg_space
}

#[cfg(target_os = "windows")]
fn encode_windows_gso_cmsg(segment_size: u32, buf: &mut AlignedCmsgBuf) -> usize {
    const IPPROTO_UDP: i32 = 17;
    const UDP_SEND_MSG_SIZE: i32 = 2;
    #[repr(C)]
    struct WsaCmsgHdr {
        cmsg_len: usize,
        cmsg_level: i32,
        cmsg_type: i32,
    }
    const fn cmsghdr_align(len: usize) -> usize {
        let align = std::mem::align_of::<WsaCmsgHdr>();
        (len + align - 1) & !(align - 1)
    }
    const fn cmsgdata_align(len: usize) -> usize {
        let align = std::mem::align_of::<usize>();
        (len + align - 1) & !(align - 1)
    }
    let data_offset = cmsgdata_align(std::mem::size_of::<WsaCmsgHdr>());
    let cmsg_len = data_offset + std::mem::size_of::<u32>();
    let cmsg_space = cmsgdata_align(
        std::mem::size_of::<WsaCmsgHdr>() + cmsghdr_align(std::mem::size_of::<u32>()),
    );
    let hdr = WsaCmsgHdr {
        cmsg_len,
        cmsg_level: IPPROTO_UDP,
        cmsg_type: UDP_SEND_MSG_SIZE,
    };
    buf.0[..cmsg_space].fill(0);
    // SAFETY: `AlignedCmsgBuf` is 8-byte aligned and 32 bytes >= `cmsg_space` (<= 24 bytes).
    unsafe {
        std::ptr::write(buf.0.as_mut_ptr().cast::<WsaCmsgHdr>(), hdr);
    }
    buf.0[data_offset..data_offset + 4].copy_from_slice(&segment_size.to_ne_bytes());
    cmsg_space
}

impl UdpBatchTransport for SocketUdpBatchTransport<'_> {
    fn supports_gso(&self) -> bool {
        cfg!(any(target_os = "linux", target_os = "windows"))
    }

    #[cfg(target_os = "linux")]
    fn send_gso(&self, peer: SocketAddr, buf: &[u8], segment_size: usize) -> io::Result<usize> {
        let seg_u16 = u16::try_from(segment_size)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let sock_addr = SockAddr::from(peer);
        let iov = [IoSlice::new(buf)];
        let mut cmsg_buf = AlignedCmsgBuf([0u8; 32]);
        let cmsg_len = encode_linux_gso_cmsg(seg_u16, &mut cmsg_buf);
        let msg = MsgHdr::new()
            .with_addr(&sock_addr)
            .with_buffers(&iov)
            .with_control(&cmsg_buf.0[..cmsg_len]);
        let sock_ref = SockRef::from(self.socket);
        self.retry_nonblocking(|| sock_ref.sendmsg(&msg, 0))
    }

    #[cfg(target_os = "windows")]
    fn send_gso(&self, peer: SocketAddr, buf: &[u8], segment_size: usize) -> io::Result<usize> {
        let seg_u32 = u32::try_from(segment_size)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let sock_addr = SockAddr::from(peer);
        let iov = [IoSlice::new(buf)];
        let mut cmsg_buf = AlignedCmsgBuf([0u8; 32]);
        let cmsg_len = encode_windows_gso_cmsg(seg_u32, &mut cmsg_buf);
        let msg = MsgHdr::new()
            .with_addr(&sock_addr)
            .with_buffers(&iov)
            .with_control(&cmsg_buf.0[..cmsg_len]);
        let sock_ref = SockRef::from(self.socket);
        self.retry_nonblocking(|| sock_ref.sendmsg(&msg, 0))
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    fn send_gso(&self, _peer: SocketAddr, _buf: &[u8], _segment_size: usize) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    fn send_single(&self, peer: SocketAddr, buf: &[u8]) -> io::Result<usize> {
        self.retry_nonblocking(|| self.socket.send_to(buf, peer))
    }
}

fn is_gso_unsupported_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
    ) {
        return true;
    }
    matches!(
        err.raw_os_error(),
        Some(
            5     // Linux EIO
            | 22  // Linux EINVAL
            | 90  // Linux EMSGSIZE
            | 92  // Linux ENOPROTOOPT
            | 95  // Linux EOPNOTSUPP
            | 10022 // WSAEINVAL
            | 10040 // WSAEMSGSIZE
            | 10042 // WSAENOPROTOOPT
            | 10045 // WSAEOPNOTSUPP
        )
    )
}

fn dispatch_gso_batch(
    transport: &dyn UdpBatchTransport,
    batch: &GsoBatch,
    gso_enabled: &AtomicBool,
    gso_fallback_active: &AtomicBool,
    gso_batches_sent: &AtomicU64,
    tx_packets: &AtomicU64,
    tx_bytes: &AtomicU64,
) -> io::Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    if batch.packet_count >= 2 && transport.supports_gso() && gso_enabled.load(Ordering::Relaxed) {
        match transport.send_gso(batch.peer, &batch.buf, batch.segment_size) {
            Ok(sent) => {
                gso_batches_sent.fetch_add(1, Ordering::Relaxed);
                tx_packets.fetch_add(batch.packet_count as u64, Ordering::Relaxed);
                tx_bytes.fetch_add(sent as u64, Ordering::Relaxed);
                return Ok(());
            }
            Err(err) if is_gso_unsupported_error(&err) => {
                gso_enabled.store(false, Ordering::Release);
                gso_fallback_active.store(true, Ordering::Release);
            }
            Err(err) => return Err(err),
        }
    }

    for pkt in batch.segments() {
        let sent = transport.send_single(batch.peer, pkt)?;
        tx_packets.fetch_add(1, Ordering::Relaxed);
        tx_bytes.fetch_add(sent as u64, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn elevate_pacer_thread_priority() {
    const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
    const THREAD_PRIORITY_HIGHEST: i32 = 2;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn SetThreadPriority(hthread: *mut std::ffi::c_void, npriority: i32) -> i32;
    }
    unsafe {
        let thread = GetCurrentThread();
        if SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL) == 0 {
            let _ = SetThreadPriority(thread, THREAD_PRIORITY_HIGHEST);
        }
    }
}

#[cfg(target_os = "macos")]
fn elevate_pacer_thread_priority() {
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    unsafe {
        let _ = pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

#[cfg(target_os = "linux")]
fn elevate_pacer_thread_priority() {
    const PRIO_PROCESS: i32 = 0;
    const NICE_LEVEL: i32 = -5;
    unsafe extern "C" {
        fn setpriority(which: i32, who: u32, prio: i32) -> i32;
    }
    unsafe {
        let _ = setpriority(PRIO_PROCESS, 0, NICE_LEVEL);
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn elevate_pacer_thread_priority() {}

struct PacerSleepTimer {
    #[cfg(windows)]
    windows_timer: super::quic::BlockingPacerTimer,
}

impl PacerSleepTimer {
    fn new() -> Self {
        Self {
            #[cfg(windows)]
            windows_timer: super::quic::BlockingPacerTimer::new(),
        }
    }
}

fn sleep_pacing_until(deadline: StdInstant, shared: &UdpPacerShared, timer: &PacerSleepTimer) {
    while !shared.shutdown.load(Ordering::Acquire) {
        let now = StdInstant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        if remaining > Duration::from_millis(1) {
            let sleep_for = remaining - Duration::from_micros(600);
            #[cfg(windows)]
            {
                match timer
                    .windows_timer
                    .wait_for(sleep_for, shared.shutdown_event.as_ref())
                {
                    super::quic::TimerWaitOutcome::Elapsed => continue,
                    super::quic::TimerWaitOutcome::Shutdown => break,
                    super::quic::TimerWaitOutcome::FallbackRequired => {}
                }
            }
            #[cfg(not(windows))]
            let _ = timer;
            // Dedicated shutdown condvar (never notified by `enqueue_frame`) avoids both
            // spurious wakeups when new frames arrive and queue-lock contention.
            let guard = shared
                .shutdown_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if shared.shutdown.load(Ordering::Acquire) {
                break;
            }
            let _ = shared.shutdown_wake.wait_timeout(guard, sleep_for);
        } else if remaining > Duration::from_micros(250) {
            std::thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
}

fn drop_frame_from_front(shards: &mut VecDeque<QueuedUdpShard>, frame_seq: Option<u64>) {
    let Some(target_seq) = frame_seq else {
        return;
    };
    while let Some(front) = shards.front() {
        if front.frame_seq == Some(target_seq) {
            shards.pop_front();
        } else {
            break;
        }
    }
}

fn run_udp_pacer_thread(
    socket: std::net::UdpSocket,
    cipher: Arc<UdpVideoCipher>,
    next_packet_seq: Arc<AtomicU64>,
    started_at: StdInstant,
    shared: Arc<UdpPacerShared>,
) {
    elevate_pacer_thread_priority();

    let initial_bps = shared.target_bitrate_bps.load(Ordering::Relaxed);
    let mut pacer = PacketPacer::new(initial_bps, StdInstant::now());
    let sleep_timer = PacerSleepTimer::new();
    let mut collected: Vec<QueuedUdpShard> = Vec::with_capacity(UDP_GSO_MAX_SEGMENTS);
    let mut encrypt_scratch = Vec::with_capacity(RAW_UDP_MAX_FEC_SHARD_SIZE + UDP_VIDEO_OVERHEAD);
    let mut batch = GsoBatch::with_capacity(UDP_GSO_MAX_BYTES);
    let transport = SocketUdpBatchTransport {
        socket: &socket,
        shutdown: &shared.shutdown,
    };

    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }

        // Step 1: Wait until at least one shard is queued (or shutdown).
        let (first_wire_len, first_deadline, first_frame_seq) = {
            let mut state = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            while state.shards.is_empty() && !state.closed {
                state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            if state.closed || shared.shutdown.load(Ordering::Acquire) {
                break;
            }
            let front = state.shards.front().expect("non-empty queue");
            (
                front.shard.len() + UDP_VIDEO_OVERHEAD,
                front.deadline,
                front.frame_seq,
            )
        };

        let now = StdInstant::now();
        if now >= first_deadline {
            let mut state = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(front) = state.shards.front()
                && front.frame_seq == first_frame_seq
                && front.frame_seq.is_some()
            {
                drop_frame_from_front(&mut state.shards, first_frame_seq);
                shared.dropped_frames.fetch_add(1, Ordering::Relaxed);
                shared.recovery_requested.store(true, Ordering::Release);
            } else {
                state.shards.pop_front();
            }
            continue;
        }

        let target_bps = shared.target_bitrate_bps.load(Ordering::Relaxed);
        let lan_mode = shared.lan_mode.load(Ordering::Acquire);
        pacer.set_lan_mode(lan_mode, now);
        pacer.set_target_bitrate_bps(target_bps, now);
        let delay = pacer.take_or_delay(first_wire_len, now);
        if !delay.is_zero() {
            let wake_at = now + delay;
            if wake_at >= first_deadline {
                let mut state = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(front) = state.shards.front()
                    && front.frame_seq == first_frame_seq
                    && front.frame_seq.is_some()
                {
                    drop_frame_from_front(&mut state.shards, first_frame_seq);
                    shared.dropped_frames.fetch_add(1, Ordering::Relaxed);
                    shared.recovery_requested.store(true, Ordering::Release);
                } else {
                    state.shards.pop_front();
                }
                continue;
            }
            sleep_pacing_until(wake_at, &shared, &sleep_timer);
            if shared.shutdown.load(Ordering::Acquire) {
                break;
            }
            pacer.consume_after_sleep(first_wire_len, StdInstant::now());
        }

        // Step 2: Pop the first shard and coalesce consecutive same-size, same-peer shards
        // that fit within the active micro-burst token budget and GSO limits.
        collected.clear();
        let send_now = StdInstant::now();
        {
            let mut state = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed || shared.shutdown.load(Ordering::Acquire) {
                break;
            }
            let Some(first) = state.shards.pop_front() else {
                continue;
            };
            if send_now >= first.deadline {
                drop_frame_from_front(&mut state.shards, first.frame_seq);
                shared.dropped_frames.fetch_add(1, Ordering::Relaxed);
                shared.recovery_requested.store(true, Ordering::Release);
                continue;
            }
            let batch_peer = first.peer;
            let batch_shard_len = first.shard.len();
            let batch_wire_len = batch_shard_len + UDP_VIDEO_OVERHEAD;
            collected.push(first);

            while collected.len() < UDP_GSO_MAX_SEGMENTS
                && (collected.len() + 1) * batch_wire_len <= UDP_GSO_MAX_BYTES
            {
                let Some(next) = state.shards.front() else {
                    break;
                };
                if send_now >= next.deadline {
                    let expired_seq = next.frame_seq;
                    if expired_seq.is_some() {
                        drop_frame_from_front(&mut state.shards, expired_seq);
                    } else {
                        state.shards.pop_front();
                    }
                    shared.dropped_frames.fetch_add(1, Ordering::Relaxed);
                    shared.recovery_requested.store(true, Ordering::Release);
                    continue;
                }
                if next.peer != batch_peer || next.shard.len() != batch_shard_len {
                    break;
                }
                if !pacer.try_take_immediate(batch_wire_len, send_now) {
                    break;
                }
                collected.push(state.shards.pop_front().expect("checked front"));
            }
        }

        // Step 3: Encrypt each shard outside the queue lock with fresh transmit timestamp,
        // then send via UDP GSO (with automatic per-packet fallback).
        batch.clear();
        for item in collected.drain(..) {
            let packet_seq = next_packet_seq.fetch_add(1, Ordering::Relaxed);
            let send_time_us = started_at.elapsed().as_micros() as u32;
            let flags = if item.rfi_recovery {
                UDP_FLAG_RFI_RECOVERY
            } else {
                0
            };
            if cipher
                .seal_video_packet(
                    packet_seq,
                    send_time_us,
                    flags,
                    &item.shard,
                    &mut encrypt_scratch,
                )
                .is_ok()
            {
                batch.push_packet(item.peer, &encrypt_scratch);
            }
        }

        let _ = dispatch_gso_batch(
            &transport,
            &batch,
            &shared.gso_enabled,
            &shared.gso_fallback_active,
            &shared.gso_batches_sent,
            &shared.tx_packets,
            &shared.tx_bytes,
        );
    }
}

/// Host-side raw UDP video sender state + background authenticated `UDP_HELLO` listener
/// + dedicated high-priority OS micro-burst pacer thread.
pub struct HostUdpVideoChannel {
    _socket: Arc<tokio::net::UdpSocket>,
    peer_addr: Arc<StdMutex<Option<SocketAddr>>>,
    active: Arc<AtomicBool>,
    hello_task: JoinHandle<()>,
    pacer_shared: Arc<UdpPacerShared>,
    pacer_thread: Option<std::thread::JoinHandle<()>>,
}

impl HostUdpVideoChannel {
    /// Binds an ephemeral raw UDP video socket on `local_ip:0`, generates fresh session
    /// credentials, spawns the authenticated `UDP_HELLO` listener and dedicated OS pacer
    /// thread, and returns the channel alongside the `UdpVideoOffer` to send over QUIC.
    pub fn bind(
        local_ip: Ipv4Addr,
        expected_peer_ip: Ipv4Addr,
        supports_rfi: bool,
    ) -> Result<(Self, UdpVideoOffer)> {
        let (socket, pacer_socket) = bind_udp_video_sockets(SocketAddrV4::new(local_ip, 0))?;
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
        let started_at = StdInstant::now();
        let next_packet_seq = Arc::new(AtomicU64::new(1));
        let pacer_shared = Arc::new(UdpPacerShared {
            queue: StdMutex::new(PacerQueueState {
                shards: VecDeque::with_capacity(UDP_PACER_QUEUE_CAPACITY),
                closed: false,
            }),
            wake: Condvar::new(),
            shutdown: AtomicBool::new(false),
            #[cfg(windows)]
            shutdown_event: crate::session::quic::WindowsShutdownEvent::new(),
            shutdown_lock: StdMutex::new(()),
            shutdown_wake: Condvar::new(),
            target_bitrate_bps: Arc::new(AtomicU64::new(MIN_PACING_TARGET_BPS)),
            lan_mode: Arc::new(AtomicBool::new(false)),
            tx_bytes: Arc::new(AtomicU64::new(0)),
            tx_packets: Arc::new(AtomicU64::new(0)),
            gso_batches_sent: Arc::new(AtomicU64::new(0)),
            gso_enabled: AtomicBool::new(cfg!(any(target_os = "linux", target_os = "windows"))),
            gso_fallback_active: Arc::new(AtomicBool::new(false)),
            dropped_frames: Arc::new(AtomicU64::new(0)),
            recovery_requested: Arc::new(AtomicBool::new(false)),
        });
        let thread_shared = pacer_shared.clone();
        let pacer_thread = std::thread::Builder::new()
            .name("udp-video-pacer".to_string())
            .spawn(move || {
                run_udp_pacer_thread(
                    pacer_socket,
                    cipher,
                    next_packet_seq,
                    started_at,
                    thread_shared,
                );
            })
            .context("Failed to spawn UDP video pacer thread.")?;
        Ok((
            Self {
                _socket: socket,
                peer_addr,
                active,
                hello_task,
                pacer_shared,
                pacer_thread: Some(pacer_thread),
            },
            offer,
        ))
    }

    pub fn active_handle(&self) -> Arc<AtomicBool> {
        self.active.clone()
    }

    pub fn tx_bytes_handle(&self) -> Arc<AtomicU64> {
        self.pacer_shared.tx_bytes.clone()
    }

    pub fn tx_packets_handle(&self) -> Arc<AtomicU64> {
        self.pacer_shared.tx_packets.clone()
    }

    pub fn target_bitrate_bps_handle(&self) -> Arc<AtomicU64> {
        self.pacer_shared.target_bitrate_bps.clone()
    }

    pub fn lan_mode_handle(&self) -> Arc<AtomicBool> {
        self.pacer_shared.lan_mode.clone()
    }

    pub fn gso_batches_sent_handle(&self) -> Arc<AtomicU64> {
        self.pacer_shared.gso_batches_sent.clone()
    }

    pub fn gso_fallback_active_handle(&self) -> Arc<AtomicBool> {
        self.pacer_shared.gso_fallback_active.clone()
    }

    pub fn dropped_frames_handle(&self) -> Arc<AtomicU64> {
        self.pacer_shared.dropped_frames.clone()
    }

    pub fn recovery_requested_handle(&self) -> Arc<AtomicBool> {
        self.pacer_shared.recovery_requested.clone()
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn gso_batches_sent(&self) -> u64 {
        self.pacer_shared.gso_batches_sent.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn gso_fallback_active(&self) -> bool {
        self.pacer_shared
            .gso_fallback_active
            .load(Ordering::Relaxed)
    }

    pub fn active_peer(&self) -> Option<SocketAddr> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        *self.peer_addr.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Non-blockingly enqueues all FEC shards of one video frame onto the dedicated OS
    /// pacer thread, evicting the oldest stale frame(s) if the bounded queue is full.
    /// Returns the number of stale frames evicted.
    pub fn enqueue_frame(
        &self,
        frame_seq: u64,
        peer: SocketAddr,
        shards: Vec<Bytes>,
        rfi_recovery: bool,
        deadline: StdInstant,
    ) -> usize {
        if shards.is_empty() {
            return 0;
        }
        let incoming_len = shards.len();
        let mut evicted_frames = 0usize;
        {
            let mut state = self
                .pacer_shared
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return 0;
            }
            while state.shards.len() + incoming_len > UDP_PACER_QUEUE_CAPACITY {
                let Some(oldest_seq) = state.shards.front().and_then(|s| s.frame_seq) else {
                    break;
                };
                if oldest_seq >= frame_seq {
                    break;
                }
                drop_frame_from_front(&mut state.shards, Some(oldest_seq));
                evicted_frames += 1;
            }
            for shard in shards {
                state.shards.push_back(QueuedUdpShard {
                    frame_seq: Some(frame_seq),
                    peer,
                    shard,
                    rfi_recovery,
                    deadline,
                });
            }
        }
        self.pacer_shared.wake.notify_one();
        evicted_frames
    }

    /// Enqueues one FEC shard onto the dedicated OS pacer thread for transmission to `peer`.
    #[cfg(test)]
    pub async fn send_shard(
        &self,
        peer: SocketAddr,
        shard: &[u8],
        rfi_recovery: bool,
        _scratch: &mut Vec<u8>,
    ) -> Result<usize> {
        let wire_len = shard.len() + UDP_VIDEO_OVERHEAD;
        let deadline = StdInstant::now() + Duration::from_secs(1);
        {
            let mut state = self
                .pacer_shared
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            ensure!(!state.closed, "UDP video pacer channel closed.");
            while state.shards.len() >= UDP_PACER_QUEUE_CAPACITY {
                let Some(oldest_seq) = state.shards.front().and_then(|s| s.frame_seq) else {
                    state.shards.pop_front();
                    continue;
                };
                drop_frame_from_front(&mut state.shards, Some(oldest_seq));
                self.pacer_shared
                    .dropped_frames
                    .fetch_add(1, Ordering::Relaxed);
                self.pacer_shared
                    .recovery_requested
                    .store(true, Ordering::Release);
            }
            state.shards.push_back(QueuedUdpShard {
                frame_seq: None,
                peer,
                shard: Bytes::copy_from_slice(shard),
                rfi_recovery,
                deadline,
            });
        }
        self.pacer_shared.wake.notify_one();
        Ok(wire_len)
    }
}

impl Drop for HostUdpVideoChannel {
    fn drop(&mut self) {
        self.hello_task.abort();
        {
            let mut state = self
                .pacer_shared
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.shards.clear();
        }
        self.pacer_shared.shutdown.store(true, Ordering::Release);
        self.pacer_shared.wake.notify_all();
        #[cfg(windows)]
        if let Some(event) = self.pacer_shared.shutdown_event.as_ref() {
            event.signal();
        }
        {
            let _guard = self
                .pacer_shared
                .shutdown_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.pacer_shared.shutdown_wake.notify_all();
        }
        if let Some(handle) = self.pacer_thread.take() {
            let _ = handle.join();
        }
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

    #[test]
    fn gso_batch_grouping_respects_size_peer_caps_and_tail_flush() {
        let peer_a: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let peer_b: SocketAddr = "127.0.0.1:5001".parse().unwrap();
        let p1200 = vec![0xAAu8; 1200];
        let p800 = vec![0xBBu8; 800];
        let p6000 = vec![0xCCu8; 6000];

        // 1) Consecutive same-size packets split at max_packets (10) and flush tail (3).
        let mut packets = Vec::new();
        for _ in 0..13 {
            packets.push((peer_a, p1200.as_slice()));
        }
        let batches = plan_gso_batches(&packets, UDP_GSO_MAX_SEGMENTS, UDP_GSO_MAX_BYTES);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].packet_count, 10);
        assert_eq!(batches[0].segment_size, 1200);
        assert_eq!(batches[0].buf.len(), 12_000);
        assert_eq!(batches[1].packet_count, 3);
        assert_eq!(batches[1].segment_size, 1200);
        assert_eq!(batches[1].buf.len(), 3_600);

        // 2) Mixed sizes and mixed destinations split cleanly at boundaries.
        let mixed = vec![
            (peer_a, p1200.as_slice()),
            (peer_a, p1200.as_slice()),
            (peer_a, p800.as_slice()),
            (peer_a, p800.as_slice()),
            (peer_b, p800.as_slice()),
        ];
        let batches = plan_gso_batches(&mixed, UDP_GSO_MAX_SEGMENTS, UDP_GSO_MAX_BYTES);
        assert_eq!(batches.len(), 3);
        assert_eq!(
            (
                batches[0].peer,
                batches[0].packet_count,
                batches[0].segment_size
            ),
            (peer_a, 2, 1200)
        );
        assert_eq!(
            (
                batches[1].peer,
                batches[1].packet_count,
                batches[1].segment_size
            ),
            (peer_a, 2, 800)
        );
        assert_eq!(
            (
                batches[2].peer,
                batches[2].packet_count,
                batches[2].segment_size
            ),
            (peer_b, 1, 800)
        );

        // 3) Byte cap (16 KiB) caps 6000-byte packets at 2 per batch (12 KiB <= 16 KiB < 18 KiB).
        let large = vec![
            (peer_a, p6000.as_slice()),
            (peer_a, p6000.as_slice()),
            (peer_a, p6000.as_slice()),
        ];
        let batches = plan_gso_batches(&large, UDP_GSO_MAX_SEGMENTS, UDP_GSO_MAX_BYTES);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].packet_count, 2);
        assert_eq!(batches[1].packet_count, 1);
    }

    struct MockBatchTransport {
        gso_supported: bool,
        gso_error_raw: Option<i32>,
        gso_calls: StdMutex<Vec<(SocketAddr, usize, usize)>>,
        single_calls: StdMutex<Vec<(SocketAddr, Vec<u8>)>>,
    }

    impl MockBatchTransport {
        fn new(gso_supported: bool, gso_error_raw: Option<i32>) -> Self {
            Self {
                gso_supported,
                gso_error_raw,
                gso_calls: StdMutex::new(Vec::new()),
                single_calls: StdMutex::new(Vec::new()),
            }
        }
    }

    impl UdpBatchTransport for MockBatchTransport {
        fn supports_gso(&self) -> bool {
            self.gso_supported
        }

        fn send_gso(&self, peer: SocketAddr, buf: &[u8], segment_size: usize) -> io::Result<usize> {
            self.gso_calls
                .lock()
                .unwrap()
                .push((peer, buf.len(), segment_size));
            if let Some(code) = self.gso_error_raw {
                return Err(io::Error::from_raw_os_error(code));
            }
            Ok(buf.len())
        }

        fn send_single(&self, peer: SocketAddr, buf: &[u8]) -> io::Result<usize> {
            self.single_calls.lock().unwrap().push((peer, buf.to_vec()));
            Ok(buf.len())
        }
    }

    #[test]
    fn gso_batch_dispatch_counts_every_packet_and_falls_back_zero_loss() {
        let peer: SocketAddr = "127.0.0.1:6000".parse().unwrap();
        let mut batch = GsoBatch::with_capacity(UDP_GSO_MAX_BYTES);
        for i in 0..4u8 {
            batch.push_packet(peer, &[i; 64]);
        }

        // Case 1: GSO succeeds.
        let ok_transport = MockBatchTransport::new(true, None);
        let gso_enabled = AtomicBool::new(true);
        let fallback_active = AtomicBool::new(false);
        let gso_batches = AtomicU64::new(0);
        let tx_packets = AtomicU64::new(0);
        let tx_bytes = AtomicU64::new(0);
        dispatch_gso_batch(
            &ok_transport,
            &batch,
            &gso_enabled,
            &fallback_active,
            &gso_batches,
            &tx_packets,
            &tx_bytes,
        )
        .unwrap();
        assert_eq!(gso_batches.load(Ordering::Relaxed), 1);
        assert_eq!(tx_packets.load(Ordering::Relaxed), 4);
        assert_eq!(tx_bytes.load(Ordering::Relaxed), 256);
        assert!(!fallback_active.load(Ordering::Relaxed));
        assert!(gso_enabled.load(Ordering::Relaxed));
        assert_eq!(ok_transport.gso_calls.lock().unwrap().len(), 1);
        assert!(ok_transport.single_calls.lock().unwrap().is_empty());

        // Case 2: Unsupported error (e.g. Linux EIO=5 / EINVAL=22 / ENOPROTOOPT=92 or Windows WSAEINVAL=10022)
        // disables GSO permanently on sender and immediately resends all 4 packets with 0 loss.
        for err_code in [5, 22, 90, 92, 95, 10022, 10040, 10042, 10045] {
            let err_transport = MockBatchTransport::new(true, Some(err_code));
            let gso_enabled = AtomicBool::new(true);
            let fallback_active = AtomicBool::new(false);
            let gso_batches = AtomicU64::new(0);
            let tx_packets = AtomicU64::new(0);
            let tx_bytes = AtomicU64::new(0);

            dispatch_gso_batch(
                &err_transport,
                &batch,
                &gso_enabled,
                &fallback_active,
                &gso_batches,
                &tx_packets,
                &tx_bytes,
            )
            .unwrap();
            assert!(!gso_enabled.load(Ordering::Relaxed));
            assert!(fallback_active.load(Ordering::Relaxed));
            assert_eq!(gso_batches.load(Ordering::Relaxed), 0);
            assert_eq!(tx_packets.load(Ordering::Relaxed), 4);
            assert_eq!(tx_bytes.load(Ordering::Relaxed), 256);
            assert_eq!(err_transport.gso_calls.lock().unwrap().len(), 1);
            assert_eq!(err_transport.single_calls.lock().unwrap().len(), 4);

            // Next batch skips send_gso completely.
            dispatch_gso_batch(
                &err_transport,
                &batch,
                &gso_enabled,
                &fallback_active,
                &gso_batches,
                &tx_packets,
                &tx_bytes,
            )
            .unwrap();
            assert_eq!(err_transport.gso_calls.lock().unwrap().len(), 1);
            assert_eq!(err_transport.single_calls.lock().unwrap().len(), 8);
            assert_eq!(tx_packets.load(Ordering::Relaxed), 8);
        }
    }

    #[tokio::test]
    async fn host_udp_pacer_thread_delivers_burst_and_shuts_down_cleanly() -> Result<()> {
        let (channel, offer) =
            HostUdpVideoChannel::bind(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST, false)?;
        let mut viewer =
            ViewerUdpVideoChannel::connect(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST, offer)?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while channel.active_peer().is_none() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let peer = channel.active_peer().expect("UDP_HELLO peer discovery");

        let shards: Vec<bytes::Bytes> = (0..18u8)
            .map(|i| bytes::Bytes::from(vec![i.wrapping_add(1); 1200]))
            .collect();
        let evicted = channel.enqueue_frame(
            1,
            peer,
            shards.clone(),
            false,
            StdInstant::now() + Duration::from_secs(1),
        );
        assert_eq!(evicted, 0);

        let mut received = 0usize;
        let mut buf = [0u8; RAW_UDP_RECV_BUFFER_CAPACITY];
        let recv_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while received < shards.len() && tokio::time::Instant::now() < recv_deadline {
            let remaining = recv_deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(Ok((len, src))) =
                tokio::time::timeout(remaining, viewer.recv_raw(&mut buf)).await
            else {
                break;
            };
            if let Some(opened) = viewer.open_from(src, &mut buf[..len]) {
                assert_eq!(opened.payload.len(), 1200);
                received += 1;
            }
        }
        assert_eq!(received, shards.len());
        assert_eq!(
            channel.tx_packets_handle().load(Ordering::Relaxed),
            shards.len() as u64
        );
        assert!(!channel.gso_fallback_active());
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        assert_eq!(channel.gso_batches_sent(), 0);

        // Drop channel and confirm thread join completes promptly without hanging.
        let drop_start = StdInstant::now();
        drop(channel);
        assert!(drop_start.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    #[tokio::test]
    async fn host_udp_pacer_queue_evicts_oldest_stale_frame_without_blocking() -> Result<()> {
        let (channel, _offer) =
            HostUdpVideoChannel::bind(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST, false)?;
        let dummy_peer: SocketAddr = "127.0.0.1:49999".parse().unwrap();

        // Throttle bitrate to minimum so the pacer leaves queued frames pending briefly
        // while we push > UDP_PACER_QUEUE_CAPACITY (512) shards across multiple frames.
        channel
            .target_bitrate_bps_handle()
            .store(MIN_PACING_TARGET_BPS, Ordering::Relaxed);
        let deadline = StdInstant::now() + Duration::from_secs(2);
        let mut total_evicted = 0usize;
        for frame_seq in 1..=6u64 {
            let shards = vec![bytes::Bytes::from(vec![frame_seq as u8; 1200]); 120];
            total_evicted += channel.enqueue_frame(frame_seq, dummy_peer, shards, false, deadline);
        }
        assert!(
            total_evicted >= 1,
            "expected oldest stale frame eviction when exceeding {UDP_PACER_QUEUE_CAPACITY} shards"
        );
        {
            let state = channel.pacer_shared.queue.lock().unwrap();
            assert!(state.shards.len() <= UDP_PACER_QUEUE_CAPACITY);
        }

        let drop_start = StdInstant::now();
        drop(channel);
        assert!(drop_start.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    #[test]
    fn sleep_pacing_until_ignores_shard_wake_notifications_and_exits_on_shutdown() {
        let shared = Arc::new(UdpPacerShared {
            queue: StdMutex::new(PacerQueueState {
                shards: VecDeque::new(),
                closed: false,
            }),
            wake: Condvar::new(),
            shutdown: AtomicBool::new(false),
            #[cfg(windows)]
            shutdown_event: crate::session::quic::WindowsShutdownEvent::new(),
            shutdown_lock: StdMutex::new(()),
            shutdown_wake: Condvar::new(),
            target_bitrate_bps: Arc::new(AtomicU64::new(MIN_PACING_TARGET_BPS)),
            lan_mode: Arc::new(AtomicBool::new(false)),
            tx_bytes: Arc::new(AtomicU64::new(0)),
            tx_packets: Arc::new(AtomicU64::new(0)),
            gso_batches_sent: Arc::new(AtomicU64::new(0)),
            gso_enabled: AtomicBool::new(false),
            gso_fallback_active: Arc::new(AtomicBool::new(false)),
            dropped_frames: Arc::new(AtomicU64::new(0)),
            recovery_requested: Arc::new(AtomicBool::new(false)),
        });

        // 1. Spurious `shared.wake.notify_all()` (as triggered by `enqueue_frame`) must NOT
        //    wake `sleep_pacing_until` early before `deadline`.
        let shared_notifier = Arc::clone(&shared);
        let notifier = std::thread::spawn(move || {
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(2));
                let _guard = shared_notifier.queue.lock().unwrap();
                shared_notifier.wake.notify_all();
            }
        });
        let sleep_timer = PacerSleepTimer::new();
        let target = Duration::from_millis(16);
        let start = StdInstant::now();
        sleep_pacing_until(start + target, &shared, &sleep_timer);
        let elapsed = start.elapsed();
        notifier.join().unwrap();
        assert!(
            elapsed >= target,
            "sleep_pacing_until woke prematurely ({elapsed:?} < {target:?}) on enqueue wake"
        );

        // 2. Shutdown signal must interrupt a long pacing sleep immediately.
        let shared_shutdown = Arc::clone(&shared);
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            shared_shutdown.shutdown.store(true, Ordering::Release);
            #[cfg(windows)]
            if let Some(event) = shared_shutdown.shutdown_event.as_ref() {
                event.signal();
            }
            let _guard = shared_shutdown.shutdown_lock.lock().unwrap();
            shared_shutdown.shutdown_wake.notify_all();
        });
        let cancel_start = StdInstant::now();
        sleep_pacing_until(cancel_start + Duration::from_secs(5), &shared, &sleep_timer);
        let cancel_elapsed = cancel_start.elapsed();
        killer.join().unwrap();
        assert!(
            cancel_elapsed < Duration::from_millis(200),
            "shutdown must wake sleep_pacing_until promptly, took {cancel_elapsed:?}"
        );
    }
}
