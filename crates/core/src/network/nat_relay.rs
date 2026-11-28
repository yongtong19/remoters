//! NAT traversal (STUN-like reflexive address discovery, simultaneous UDP hole-punching)
//! and end-to-end encrypted UDP relay transport for Remote.rs.
//!
//! Security model:
//! - Every relay registration and forwarded datagram is authenticated with HMAC-SHA256
//!   tickets issued by the account server (`SignedRelayTicket`).
//! - `ProbeResp` is strictly smaller than `ProbeReq` (zero UDP amplification).
//! - Unauthenticated, expired, or malformed packets are dropped silently.
//! - The relay server only forwards opaque UDP payloads; QUIC TLS 1.3 (with pinned host
//!   certificates and 24-byte pairing secret) remains strictly end-to-end between Host and
//!   Viewer so the relay server never sees plaintext video, audio, clipboard, or input.

use std::{
    collections::HashSet,
    fmt,
    future::Future,
    io::{self, IoSliceMut},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll, ready},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use quinn::{AsyncUdpSocket, UdpPoller, udp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use subtle::ConstantTimeEq;
use tokio::{net::UdpSocket, sync::watch, time::timeout};

/// Default UDP relay port advertised by `remoters-server`.
pub const DEFAULT_RELAY_PORT: u16 = 47822;
/// Compact 4-byte wire magic prefix (`0x12, 'R', 'M', 'R'`).
///
/// First byte `0x12` has both top bits clear (`0x12 & 0xC0 == 0`), so it never collides
/// with QUIC long/short headers, STUN (`0x00..=0x03`), DTLS (`0x14..=0x3F`), or raw
/// UDP video packets (`0xFA`/`0xFB`).
pub const RELAY_MAGIC: [u8; 4] = [0x12, b'R', b'M', b'R'];
/// Current binary relay wire protocol version.
pub const RELAY_PROTOCOL_VERSION: u8 = 1;
/// Common binary packet header length: `[magic: 4][version: 1][type: 1]`.
pub const RELAY_HEADER_LEN: usize = 6;
/// Fixed binary session ID length (16 bytes = 32 lowercase hex characters).
pub const RELAY_SESSION_ID_LEN: usize = 16;
/// Truncated per-ticket HMAC-SHA256 authentication tag attached to `RelayData`/`Keepalive`.
pub const RELAY_AUTH_TAG_LEN: usize = 16;
/// Fixed `RelayData` header size: `[hdr: 6][sid: 16][role: 1][auth_tag: 16]`.
pub const RELAY_DATA_HEADER_LEN: usize = RELAY_HEADER_LEN + RELAY_SESSION_ID_LEN + 1 + RELAY_AUTH_TAG_LEN;
/// Maximum JSON byte length accepted inside a `Register` packet.
pub const RELAY_MAX_TICKET_JSON_LEN: usize = 1024;
/// Maximum opaque datagram payload relayed inside a single `RelayData` packet.
pub const RELAY_MAX_PAYLOAD_LEN: usize = 1450;
/// Maximum total wire size of any relay UDP packet (`39 + 1450 = 1489` bytes).
pub const RELAY_MAX_PACKET_LEN: usize = RELAY_DATA_HEADER_LEN + RELAY_MAX_PAYLOAD_LEN;
/// Reflexive probe transaction ID length.
pub const PROBE_TX_ID_LEN: usize = 12;
/// Minimum wire size of `ProbeReq` (`6 + 12 + 24` pad bytes = 42 bytes).
///
/// `ProbeResp` is 25 bytes (IPv4) or 37 bytes (IPv6), strictly smaller than `ProbeReq`,
/// eliminating UDP amplification vectors.
pub const PROBE_REQ_MIN_LEN: usize = RELAY_HEADER_LEN + PROBE_TX_ID_LEN + 24;
/// Direct P2P hole-punch nonce length.
pub const PUNCH_NONCE_LEN: usize = 8;
/// Direct P2P hole-punch MAC length.
pub const PUNCH_MAC_LEN: usize = 16;
/// Fixed wire size of `PunchProbe` and `PunchAck` packets (47 bytes).
pub const PUNCH_PACKET_LEN: usize =
    RELAY_HEADER_LEN + RELAY_SESSION_ID_LEN + 1 + PUNCH_NONCE_LEN + PUNCH_MAC_LEN;
/// Default interval for relay NAT-pinhole / session-idle keepalives.
pub const RELAY_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// Default timeout for relay registration handshake.
pub const DEFAULT_REGISTER_TIMEOUT: Duration = Duration::from_secs(3);
/// Default timeout for simultaneous direct UDP hole-punching before relay fallback.
pub const DEFAULT_PUNCH_TIMEOUT: Duration = Duration::from_millis(1500);

const TICKET_SIGNING_DOMAIN: &[u8] = b"remoters-relay-ticket-v1";
const PUNCH_KEY_DOMAIN: &[u8] = b"remoters-punch-v1\0";
const MAX_DEVICE_ID_LEN: usize = 128;
const MAX_NONCE_LEN: usize = 64;
const UDP_SOCKET_BUFFER_SIZES: [usize; 3] = [4 * 1024 * 1024, 2 * 1024 * 1024, 1024 * 1024];

/// Returns the synthetic peer `SocketAddr` presented to Quinn when running over a relay.
pub fn relay_virtual_peer_addr() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, DEFAULT_RELAY_PORT))
}

/// Returns current UNIX timestamp in milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Computes RFC 2104 HMAC-SHA256 using `sha2::Sha256`.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// Generates a random 16-byte relay session ID formatted as 32 lowercase hex characters.
pub fn generate_relay_session_id() -> Result<String> {
    let mut bytes = [0u8; RELAY_SESSION_ID_LEN];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow!("Randomness unavailable for relay session ID: {error}"))?;
    Ok(encode_hex(&bytes))
}

/// Generates a random 16-byte relay ticket nonce formatted as 32 lowercase hex characters.
pub fn generate_relay_nonce() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow!("Randomness unavailable for relay nonce: {error}"))?;
    Ok(encode_hex(&bytes))
}

/// Parses a 32-character hex relay session ID into its 16-byte wire representation.
pub fn parse_session_id_bytes(session_id: &str) -> Result<[u8; RELAY_SESSION_ID_LEN]> {
    ensure!(
        session_id.len() == RELAY_SESSION_ID_LEN * 2,
        "Relay session_id must be 32 hex characters."
    );
    let mut out = [0u8; RELAY_SESSION_ID_LEN];
    let raw = session_id.as_bytes();
    for (slot, pair) in out.iter_mut().zip(raw.chunks_exact(2)) {
        let hi = decode_hex_nibble(pair[0])?;
        let lo = decode_hex_nibble(pair[1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

/// Encodes bytes as lowercase hexadecimal.
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}

fn decode_hex_nibble(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => bail!("Invalid hexadecimal character in relay session_id."),
    }
}

/// Endpoint role inside a paired relay session.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayRole {
    Host,
    Viewer,
}

impl RelayRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Viewer => "viewer",
        }
    }

    pub const fn to_wire_byte(self) -> u8 {
        match self {
            Self::Host => 0,
            Self::Viewer => 1,
        }
    }

    pub const fn from_wire_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Host),
            1 => Some(Self::Viewer),
            _ => None,
        }
    }

    pub const fn opposite(self) -> Self {
        match self {
            Self::Host => Self::Viewer,
            Self::Viewer => Self::Host,
        }
    }
}

/// Unsigned relay session ticket payload before HMAC-SHA256 signing.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayTicket {
    pub session_id: String,
    pub device_id: String,
    pub role: RelayRole,
    pub expires_at_unix_ms: u64,
    pub nonce: String,
}

impl RelayTicket {
    /// Validates ticket field constraints before signing or verification.
    pub fn validate(&self) -> Result<()> {
        parse_session_id_bytes(&self.session_id)?;
        ensure!(
            !self.device_id.is_empty() && self.device_id.len() <= MAX_DEVICE_ID_LEN,
            "Relay ticket device_id must be 1..={MAX_DEVICE_ID_LEN} bytes."
        );
        ensure!(
            !self
                .device_id
                .bytes()
                .any(|b| b == b'\n' || b == b'\r' || b == 0),
            "Relay ticket device_id contains forbidden control characters."
        );
        ensure!(
            !self.nonce.is_empty() && self.nonce.len() <= MAX_NONCE_LEN,
            "Relay ticket nonce must be 1..={MAX_NONCE_LEN} bytes."
        );
        ensure!(
            self.nonce
                .bytes()
                .all(|b| b.is_ascii_graphic()),
            "Relay ticket nonce must contain printable ASCII characters."
        );
        ensure!(
            self.expires_at_unix_ms > 0,
            "Relay ticket expires_at_unix_ms must be non-zero."
        );
        Ok(())
    }

    /// Computes canonical signing input bytes for HMAC-SHA256.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(
            TICKET_SIGNING_DOMAIN.len()
                + self.session_id.len()
                + self.device_id.len()
                + self.nonce.len()
                + 32,
        );
        buf.extend_from_slice(TICKET_SIGNING_DOMAIN);
        buf.push(b'\n');
        buf.extend_from_slice(self.session_id.as_bytes());
        buf.push(b'\n');
        buf.extend_from_slice(self.device_id.as_bytes());
        buf.push(b'\n');
        buf.extend_from_slice(self.role.as_str().as_bytes());
        buf.push(b'\n');
        buf.extend_from_slice(self.expires_at_unix_ms.to_string().as_bytes());
        buf.push(b'\n');
        buf.extend_from_slice(self.nonce.as_bytes());
        buf
    }

    /// Signs this ticket using HMAC-SHA256 with the shared relay server secret.
    pub fn sign(&self, secret: &[u8]) -> Result<SignedRelayTicket> {
        ensure!(!secret.is_empty(), "Relay signing secret cannot be empty.");
        self.validate()?;
        let mac = hmac_sha256(secret, &self.signing_bytes());
        Ok(SignedRelayTicket {
            session_id: self.session_id.clone(),
            device_id: self.device_id.clone(),
            role: self.role,
            expires_at_unix_ms: self.expires_at_unix_ms,
            nonce: self.nonce.clone(),
            signature_b64: URL_SAFE_NO_PAD.encode(mac),
        })
    }
}

/// HMAC-SHA256 signed relay ticket exchanged over JSON APIs and UDP `Register` packets.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SignedRelayTicket {
    pub session_id: String,
    pub device_id: String,
    pub role: RelayRole,
    pub expires_at_unix_ms: u64,
    pub nonce: String,
    pub signature_b64: String,
}

impl SignedRelayTicket {
    /// Extracts the unsigned ticket fields.
    pub fn ticket(&self) -> RelayTicket {
        RelayTicket {
            session_id: self.session_id.clone(),
            device_id: self.device_id.clone(),
            role: self.role,
            expires_at_unix_ms: self.expires_at_unix_ms,
            nonce: self.nonce.clone(),
        }
    }

    /// Parses the 16-byte wire session ID.
    pub fn session_id_bytes(&self) -> Result<[u8; RELAY_SESSION_ID_LEN]> {
        parse_session_id_bytes(&self.session_id)
    }

    /// Decodes the raw 32-byte signature bytes from `signature_b64`.
    pub fn signature_bytes(&self) -> Result<[u8; 32]> {
        let decoded = URL_SAFE_NO_PAD
            .decode(self.signature_b64.as_bytes())
            .map_err(|_| anyhow!("Invalid relay ticket signature encoding."))?;
        decoded
            .try_into()
            .map_err(|_| anyhow!("Invalid relay ticket signature length."))
    }

    /// Returns the 16-byte per-packet authentication tag (`signature[..16]`).
    pub fn auth_tag(&self) -> Result<[u8; RELAY_AUTH_TAG_LEN]> {
        let sig = self.signature_bytes()?;
        let mut tag = [0u8; RELAY_AUTH_TAG_LEN];
        tag.copy_from_slice(&sig[..RELAY_AUTH_TAG_LEN]);
        Ok(tag)
    }

    /// Verifies ticket fields, expiry (`now_unix_ms <= expires_at_unix_ms`), and HMAC-SHA256
    /// signature in constant time. Returns the verified 32-byte signature on success.
    pub fn verify(&self, secret: &[u8], now_unix_ms: u64) -> Result<[u8; 32]> {
        ensure!(!secret.is_empty(), "Relay signing secret cannot be empty.");
        let unsigned = self.ticket();
        unsigned.validate()?;
        ensure!(
            now_unix_ms <= self.expires_at_unix_ms,
            "Relay ticket has expired."
        );
        let provided = self.signature_bytes()?;
        let expected = hmac_sha256(secret, &unsigned.signing_bytes());
        ensure!(
            bool::from(provided.ct_eq(&expected)),
            "Relay ticket signature verification failed."
        );
        Ok(expected)
    }
}

/// Relay server advertisement returned by `GET /api/v1/relay/info` and `RelayServer::info()`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayInfo {
    pub enabled: bool,
    pub bind_addr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_host: Option<String>,
    pub udp_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_addr: Option<String>,
}

/// Matched Host + Viewer signed relay tickets issued for a single session.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RelayTicketPair {
    pub session_id: String,
    pub relay_addr: String,
    pub host_ticket: SignedRelayTicket,
    pub viewer_ticket: SignedRelayTicket,
    pub expires_at_unix_ms: u64,
}

/// Binary wire packet type identifiers.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayPacketType {
    ProbeReq = 0x01,
    ProbeResp = 0x02,
    Register = 0x03,
    RegisterAck = 0x04,
    PeerPunchInfo = 0x05,
    RelayData = 0x06,
    Keepalive = 0x07,
    PunchProbe = 0x08,
    PunchAck = 0x09,
}

impl RelayPacketType {
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::ProbeReq),
            0x02 => Some(Self::ProbeResp),
            0x03 => Some(Self::Register),
            0x04 => Some(Self::RegisterAck),
            0x05 => Some(Self::PeerPunchInfo),
            0x06 => Some(Self::RelayData),
            0x07 => Some(Self::Keepalive),
            0x08 => Some(Self::PunchProbe),
            0x09 => Some(Self::PunchAck),
            _ => None,
        }
    }
}

/// Decoded zero-copy relay/NAT wire packet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayPacket<'a> {
    ProbeReq {
        tx_id: [u8; PROBE_TX_ID_LEN],
    },
    ProbeResp {
        tx_id: [u8; PROBE_TX_ID_LEN],
        observed_addr: SocketAddr,
    },
    Register {
        ticket_json: &'a [u8],
    },
    RegisterAck {
        session_id: [u8; RELAY_SESSION_ID_LEN],
        role: RelayRole,
        observed_addr: SocketAddr,
    },
    PeerPunchInfo {
        session_id: [u8; RELAY_SESSION_ID_LEN],
        peer_role: RelayRole,
        peer_addr: SocketAddr,
    },
    RelayData {
        session_id: [u8; RELAY_SESSION_ID_LEN],
        sender_role: RelayRole,
        auth_tag: [u8; RELAY_AUTH_TAG_LEN],
        payload: &'a [u8],
    },
    Keepalive {
        session_id: [u8; RELAY_SESSION_ID_LEN],
        sender_role: RelayRole,
        auth_tag: [u8; RELAY_AUTH_TAG_LEN],
    },
    PunchProbe {
        session_id: [u8; RELAY_SESSION_ID_LEN],
        sender_role: RelayRole,
        nonce: [u8; PUNCH_NONCE_LEN],
        mac: [u8; PUNCH_MAC_LEN],
    },
    PunchAck {
        session_id: [u8; RELAY_SESSION_ID_LEN],
        sender_role: RelayRole,
        nonce: [u8; PUNCH_NONCE_LEN],
        mac: [u8; PUNCH_MAC_LEN],
    },
}

fn write_header(buf: &mut [u8], kind: RelayPacketType) {
    buf[..4].copy_from_slice(&RELAY_MAGIC);
    buf[4] = RELAY_PROTOCOL_VERSION;
    buf[5] = kind as u8;
}

fn encode_socket_addr_into(addr: SocketAddr, out: &mut [u8]) -> usize {
    match addr {
        SocketAddr::V4(v4) => {
            out[0] = 4;
            out[1..5].copy_from_slice(&v4.ip().octets());
            out[5..7].copy_from_slice(&v4.port().to_be_bytes());
            7
        }
        SocketAddr::V6(v6) => {
            out[0] = 6;
            out[1..17].copy_from_slice(&v6.ip().octets());
            out[17..19].copy_from_slice(&v6.port().to_be_bytes());
            19
        }
    }
}

fn decode_socket_addr(buf: &[u8]) -> Option<(SocketAddr, usize)> {
    let family = *buf.first()?;
    match family {
        4 => {
            if buf.len() < 7 {
                return None;
            }
            let ip = Ipv4Addr::new(buf[1], buf[2], buf[3], buf[4]);
            let port = u16::from_be_bytes([buf[5], buf[6]]);
            Some((SocketAddr::V4(SocketAddrV4::new(ip, port)), 7))
        }
        6 => {
            if buf.len() < 19 {
                return None;
            }
            let octets: [u8; 16] = buf[1..17].try_into().ok()?;
            let port = u16::from_be_bytes([buf[17], buf[18]]);
            Some((SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(octets), port, 0, 0)), 19))
        }
        _ => None,
    }
}

/// Encodes a padded `ProbeReq` (42 bytes >= max `ProbeResp` 37 bytes).
pub fn encode_probe_req(tx_id: [u8; PROBE_TX_ID_LEN]) -> [u8; PROBE_REQ_MIN_LEN] {
    let mut buf = [0u8; PROBE_REQ_MIN_LEN];
    write_header(&mut buf, RelayPacketType::ProbeReq);
    buf[RELAY_HEADER_LEN..RELAY_HEADER_LEN + PROBE_TX_ID_LEN].copy_from_slice(&tx_id);
    buf
}

/// Encodes a compact `ProbeResp` (25 bytes for IPv4, 37 bytes for IPv6).
pub fn encode_probe_resp(
    tx_id: [u8; PROBE_TX_ID_LEN],
    observed_addr: SocketAddr,
    out: &mut [u8; 64],
) -> usize {
    write_header(out, RelayPacketType::ProbeResp);
    out[RELAY_HEADER_LEN..RELAY_HEADER_LEN + PROBE_TX_ID_LEN].copy_from_slice(&tx_id);
    let addr_offset = RELAY_HEADER_LEN + PROBE_TX_ID_LEN;
    let addr_len = encode_socket_addr_into(observed_addr, &mut out[addr_offset..]);
    addr_offset + addr_len
}

/// Encodes a `Register` packet containing a JSON-serialized `SignedRelayTicket`.
pub fn encode_register(ticket: &SignedRelayTicket) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(ticket)?;
    ensure!(
        json.len() <= RELAY_MAX_TICKET_JSON_LEN,
        "Serialized relay ticket exceeds maximum wire size ({} > {}).",
        json.len(),
        RELAY_MAX_TICKET_JSON_LEN
    );
    let mut buf = vec![0u8; RELAY_HEADER_LEN + 2 + json.len()];
    write_header(&mut buf, RelayPacketType::Register);
    buf[RELAY_HEADER_LEN..RELAY_HEADER_LEN + 2]
        .copy_from_slice(&(json.len() as u16).to_be_bytes());
    buf[RELAY_HEADER_LEN + 2..].copy_from_slice(&json);
    Ok(buf)
}

/// Encodes a `RegisterAck` packet.
pub fn encode_register_ack(
    session_id: [u8; RELAY_SESSION_ID_LEN],
    role: RelayRole,
    observed_addr: SocketAddr,
    out: &mut [u8; 64],
) -> usize {
    write_header(out, RelayPacketType::RegisterAck);
    let mut off = RELAY_HEADER_LEN;
    out[off..off + RELAY_SESSION_ID_LEN].copy_from_slice(&session_id);
    off += RELAY_SESSION_ID_LEN;
    out[off] = role.to_wire_byte();
    off += 1;
    off += encode_socket_addr_into(observed_addr, &mut out[off..]);
    off
}

/// Encodes a `PeerPunchInfo` packet.
pub fn encode_peer_punch_info(
    session_id: [u8; RELAY_SESSION_ID_LEN],
    peer_role: RelayRole,
    peer_addr: SocketAddr,
    out: &mut [u8; 64],
) -> usize {
    write_header(out, RelayPacketType::PeerPunchInfo);
    let mut off = RELAY_HEADER_LEN;
    out[off..off + RELAY_SESSION_ID_LEN].copy_from_slice(&session_id);
    off += RELAY_SESSION_ID_LEN;
    out[off] = peer_role.to_wire_byte();
    off += 1;
    off += encode_socket_addr_into(peer_addr, &mut out[off..]);
    off
}

/// Encodes a `RelayData` packet directly into `out` without heap allocation.
pub fn encode_relay_data_into(
    out: &mut [u8],
    session_id: &[u8; RELAY_SESSION_ID_LEN],
    sender_role: RelayRole,
    auth_tag: &[u8; RELAY_AUTH_TAG_LEN],
    payload: &[u8],
) -> Result<usize> {
    ensure!(!payload.is_empty(), "RelayData payload cannot be empty.");
    ensure!(
        payload.len() <= RELAY_MAX_PAYLOAD_LEN,
        "RelayData payload exceeds maximum size ({} > {}).",
        payload.len(),
        RELAY_MAX_PAYLOAD_LEN
    );
    let total = RELAY_DATA_HEADER_LEN + payload.len();
    ensure!(out.len() >= total, "Output buffer too small for RelayData.");
    write_header(out, RelayPacketType::RelayData);
    let mut off = RELAY_HEADER_LEN;
    out[off..off + RELAY_SESSION_ID_LEN].copy_from_slice(session_id);
    off += RELAY_SESSION_ID_LEN;
    out[off] = sender_role.to_wire_byte();
    off += 1;
    out[off..off + RELAY_AUTH_TAG_LEN].copy_from_slice(auth_tag);
    off += RELAY_AUTH_TAG_LEN;
    out[off..off + payload.len()].copy_from_slice(payload);
    Ok(total)
}

/// Encodes a fixed 39-byte `Keepalive` packet.
pub fn encode_keepalive(
    session_id: &[u8; RELAY_SESSION_ID_LEN],
    sender_role: RelayRole,
    auth_tag: &[u8; RELAY_AUTH_TAG_LEN],
) -> [u8; RELAY_DATA_HEADER_LEN] {
    let mut out = [0u8; RELAY_DATA_HEADER_LEN];
    write_header(&mut out, RelayPacketType::Keepalive);
    let mut off = RELAY_HEADER_LEN;
    out[off..off + RELAY_SESSION_ID_LEN].copy_from_slice(session_id);
    off += RELAY_SESSION_ID_LEN;
    out[off] = sender_role.to_wire_byte();
    off += 1;
    out[off..off + RELAY_AUTH_TAG_LEN].copy_from_slice(auth_tag);
    out
}

/// Derives a symmetric 32-byte key for authenticating direct P2P UDP hole-punch probes.
pub fn derive_punch_key(session_id: &[u8; RELAY_SESSION_ID_LEN], shared_secret: Option<&[u8]>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(PUNCH_KEY_DOMAIN);
    hasher.update(session_id);
    if let Some(secret) = shared_secret {
        hasher.update(secret);
    }
    hasher.finalize().into()
}

fn compute_punch_mac(
    punch_key: &[u8; 32],
    kind: RelayPacketType,
    session_id: &[u8; RELAY_SESSION_ID_LEN],
    sender_role: RelayRole,
    nonce: &[u8; PUNCH_NONCE_LEN],
) -> [u8; PUNCH_MAC_LEN] {
    let mut input = [0u8; 1 + RELAY_SESSION_ID_LEN + 1 + PUNCH_NONCE_LEN];
    input[0] = kind as u8;
    input[1..1 + RELAY_SESSION_ID_LEN].copy_from_slice(session_id);
    input[1 + RELAY_SESSION_ID_LEN] = sender_role.to_wire_byte();
    input[2 + RELAY_SESSION_ID_LEN..].copy_from_slice(nonce);
    let full = hmac_sha256(punch_key, &input);
    let mut mac = [0u8; PUNCH_MAC_LEN];
    mac.copy_from_slice(&full[..PUNCH_MAC_LEN]);
    mac
}

/// Encodes an authenticated 47-byte `PunchProbe` or `PunchAck` packet.
pub fn encode_punch_packet(
    is_ack: bool,
    session_id: &[u8; RELAY_SESSION_ID_LEN],
    sender_role: RelayRole,
    nonce: &[u8; PUNCH_NONCE_LEN],
    punch_key: &[u8; 32],
) -> [u8; PUNCH_PACKET_LEN] {
    let kind = if is_ack {
        RelayPacketType::PunchAck
    } else {
        RelayPacketType::PunchProbe
    };
    let mac = compute_punch_mac(punch_key, kind, session_id, sender_role, nonce);
    let mut out = [0u8; PUNCH_PACKET_LEN];
    write_header(&mut out, kind);
    let mut off = RELAY_HEADER_LEN;
    out[off..off + RELAY_SESSION_ID_LEN].copy_from_slice(session_id);
    off += RELAY_SESSION_ID_LEN;
    out[off] = sender_role.to_wire_byte();
    off += 1;
    out[off..off + PUNCH_NONCE_LEN].copy_from_slice(nonce);
    off += PUNCH_NONCE_LEN;
    out[off..off + PUNCH_MAC_LEN].copy_from_slice(&mac);
    out
}

/// Decodes a binary relay/NAT wire packet, returning `None` for any malformed or unknown packet.
pub fn decode_relay_packet(buf: &[u8]) -> Option<RelayPacket<'_>> {
    if buf.len() < RELAY_HEADER_LEN || buf.len() > RELAY_MAX_PACKET_LEN {
        return None;
    }
    if buf[..4] != RELAY_MAGIC || buf[4] != RELAY_PROTOCOL_VERSION {
        return None;
    }
    let kind = RelayPacketType::from_byte(buf[5])?;
    let body = &buf[RELAY_HEADER_LEN..];
    match kind {
        RelayPacketType::ProbeReq => {
            if buf.len() < PROBE_REQ_MIN_LEN {
                return None;
            }
            let tx_id: [u8; PROBE_TX_ID_LEN] = body[..PROBE_TX_ID_LEN].try_into().ok()?;
            Some(RelayPacket::ProbeReq { tx_id })
        }
        RelayPacketType::ProbeResp => {
            if body.len() < PROBE_TX_ID_LEN + 7 {
                return None;
            }
            let tx_id: [u8; PROBE_TX_ID_LEN] = body[..PROBE_TX_ID_LEN].try_into().ok()?;
            let (observed_addr, consumed) = decode_socket_addr(&body[PROBE_TX_ID_LEN..])?;
            if PROBE_TX_ID_LEN + consumed != body.len() {
                return None;
            }
            Some(RelayPacket::ProbeResp {
                tx_id,
                observed_addr,
            })
        }
        RelayPacketType::Register => {
            if body.len() < 2 {
                return None;
            }
            let json_len = usize::from(u16::from_be_bytes([body[0], body[1]]));
            if json_len == 0 || json_len > RELAY_MAX_TICKET_JSON_LEN || body.len() != 2 + json_len {
                return None;
            }
            Some(RelayPacket::Register {
                ticket_json: &body[2..],
            })
        }
        RelayPacketType::RegisterAck => {
            if body.len() < RELAY_SESSION_ID_LEN + 1 + 7 {
                return None;
            }
            let session_id: [u8; RELAY_SESSION_ID_LEN] =
                body[..RELAY_SESSION_ID_LEN].try_into().ok()?;
            let role = RelayRole::from_wire_byte(body[RELAY_SESSION_ID_LEN])?;
            let (observed_addr, consumed) = decode_socket_addr(&body[RELAY_SESSION_ID_LEN + 1..])?;
            if RELAY_SESSION_ID_LEN + 1 + consumed != body.len() {
                return None;
            }
            Some(RelayPacket::RegisterAck {
                session_id,
                role,
                observed_addr,
            })
        }
        RelayPacketType::PeerPunchInfo => {
            if body.len() < RELAY_SESSION_ID_LEN + 1 + 7 {
                return None;
            }
            let session_id: [u8; RELAY_SESSION_ID_LEN] =
                body[..RELAY_SESSION_ID_LEN].try_into().ok()?;
            let peer_role = RelayRole::from_wire_byte(body[RELAY_SESSION_ID_LEN])?;
            let (peer_addr, consumed) = decode_socket_addr(&body[RELAY_SESSION_ID_LEN + 1..])?;
            if RELAY_SESSION_ID_LEN + 1 + consumed != body.len() {
                return None;
            }
            Some(RelayPacket::PeerPunchInfo {
                session_id,
                peer_role,
                peer_addr,
            })
        }
        RelayPacketType::RelayData => {
            if buf.len() <= RELAY_DATA_HEADER_LEN {
                return None;
            }
            let session_id: [u8; RELAY_SESSION_ID_LEN] =
                body[..RELAY_SESSION_ID_LEN].try_into().ok()?;
            let sender_role = RelayRole::from_wire_byte(body[RELAY_SESSION_ID_LEN])?;
            let auth_tag_start = RELAY_SESSION_ID_LEN + 1;
            let auth_tag: [u8; RELAY_AUTH_TAG_LEN] = body
                [auth_tag_start..auth_tag_start + RELAY_AUTH_TAG_LEN]
                .try_into()
                .ok()?;
            let payload = &body[auth_tag_start + RELAY_AUTH_TAG_LEN..];
            if payload.is_empty() || payload.len() > RELAY_MAX_PAYLOAD_LEN {
                return None;
            }
            Some(RelayPacket::RelayData {
                session_id,
                sender_role,
                auth_tag,
                payload,
            })
        }
        RelayPacketType::Keepalive => {
            if buf.len() != RELAY_DATA_HEADER_LEN {
                return None;
            }
            let session_id: [u8; RELAY_SESSION_ID_LEN] =
                body[..RELAY_SESSION_ID_LEN].try_into().ok()?;
            let sender_role = RelayRole::from_wire_byte(body[RELAY_SESSION_ID_LEN])?;
            let auth_tag_start = RELAY_SESSION_ID_LEN + 1;
            let auth_tag: [u8; RELAY_AUTH_TAG_LEN] = body
                [auth_tag_start..auth_tag_start + RELAY_AUTH_TAG_LEN]
                .try_into()
                .ok()?;
            Some(RelayPacket::Keepalive {
                session_id,
                sender_role,
                auth_tag,
            })
        }
        RelayPacketType::PunchProbe | RelayPacketType::PunchAck => {
            if buf.len() != PUNCH_PACKET_LEN {
                return None;
            }
            let session_id: [u8; RELAY_SESSION_ID_LEN] =
                body[..RELAY_SESSION_ID_LEN].try_into().ok()?;
            let sender_role = RelayRole::from_wire_byte(body[RELAY_SESSION_ID_LEN])?;
            let nonce_start = RELAY_SESSION_ID_LEN + 1;
            let nonce: [u8; PUNCH_NONCE_LEN] =
                body[nonce_start..nonce_start + PUNCH_NONCE_LEN].try_into().ok()?;
            let mac_start = nonce_start + PUNCH_NONCE_LEN;
            let mac: [u8; PUNCH_MAC_LEN] =
                body[mac_start..mac_start + PUNCH_MAC_LEN].try_into().ok()?;
            if matches!(kind, RelayPacketType::PunchProbe) {
                Some(RelayPacket::PunchProbe {
                    session_id,
                    sender_role,
                    nonce,
                    mac,
                })
            } else {
                Some(RelayPacket::PunchAck {
                    session_id,
                    sender_role,
                    nonce,
                    mac,
                })
            }
        }
    }
}

/// Discovers this UDP socket's external/reflexive `SocketAddr` by probing a `RelayServer`.
pub async fn discover_reflexive_addr(
    socket: &UdpSocket,
    relay_addr: SocketAddr,
    probe_timeout: Duration,
) -> Result<SocketAddr> {
    let mut tx_id = [0u8; PROBE_TX_ID_LEN];
    getrandom::fill(&mut tx_id)
        .map_err(|error| anyhow!("Randomness unavailable for reflexive probe: {error}"))?;
    let packet = encode_probe_req(tx_id);
    let deadline = Instant::now() + probe_timeout.max(Duration::from_millis(50));
    let retry_interval = (probe_timeout / 3).clamp(Duration::from_millis(40), Duration::from_millis(250));
    let mut buf = [0u8; 256];

    loop {
        socket
            .send_to(&packet, relay_addr)
            .await
            .context("Failed to send reflexive probe to relay server.")?;
        let now = Instant::now();
        if now >= deadline {
            bail!("Timed out waiting for reflexive address probe response.");
        }
        let wait_for = (deadline - now).min(retry_interval);
        let step_deadline = now + wait_for;
        while Instant::now() < step_deadline {
            let remaining = step_deadline.saturating_duration_since(Instant::now());
            match timeout(remaining, socket.recv_from(&mut buf)).await {
                Ok(Ok((n, src))) if src == relay_addr => {
                    if let Some(RelayPacket::ProbeResp {
                        tx_id: resp_tx,
                        observed_addr,
                    }) = decode_relay_packet(&buf[..n])
                        && resp_tx == tx_id
                    {
                        return Ok(observed_addr);
                    }
                }
                Ok(Ok(_)) => continue,
                Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionReset => continue,
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => break,
            }
        }
        if Instant::now() >= deadline {
            bail!("Timed out waiting for reflexive address probe response.");
        }
    }
}

/// Result of registering a UDP socket with a `RelayServer`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelayRegistration {
    pub observed_addr: SocketAddr,
    pub peer_addr: Option<SocketAddr>,
}

/// Registers `socket` with `relay_addr` using a server-signed `SignedRelayTicket`.
pub async fn register_with_relay(
    socket: &UdpSocket,
    relay_addr: SocketAddr,
    ticket: &SignedRelayTicket,
    register_timeout: Duration,
) -> Result<RelayRegistration> {
    let expected_sid = ticket.session_id_bytes()?;
    let packet = encode_register(ticket)?;
    let deadline = Instant::now() + register_timeout.max(Duration::from_millis(50));
    let retry_interval =
        (register_timeout / 3).clamp(Duration::from_millis(40), Duration::from_millis(250));
    let mut buf = [0u8; 256];

    loop {
        socket
            .send_to(&packet, relay_addr)
            .await
            .context("Failed to send Register packet to relay server.")?;
        let now = Instant::now();
        if now >= deadline {
            bail!("Timed out waiting for relay RegisterAck.");
        }
        let step_deadline = now + (deadline - now).min(retry_interval);
        let mut peer_addr = None;
        while Instant::now() < step_deadline {
            let remaining = step_deadline.saturating_duration_since(Instant::now());
            match timeout(remaining, socket.recv_from(&mut buf)).await {
                Ok(Ok((n, src))) if src == relay_addr => match decode_relay_packet(&buf[..n]) {
                    Some(RelayPacket::RegisterAck {
                        session_id,
                        role,
                        observed_addr,
                    }) if session_id == expected_sid && role == ticket.role => {
                        // Drain any immediately queued PeerPunchInfo packet without blocking.
                        while let Ok((m, src2)) = socket.try_recv_from(&mut buf) {
                            if src2 == relay_addr
                                && let Some(RelayPacket::PeerPunchInfo {
                                    session_id: sid2,
                                    peer_role,
                                    peer_addr: discovered_peer,
                                }) = decode_relay_packet(&buf[..m])
                                && sid2 == expected_sid
                                && peer_role == ticket.role.opposite()
                            {
                                peer_addr = Some(discovered_peer);
                            }
                        }
                        return Ok(RelayRegistration {
                            observed_addr,
                            peer_addr,
                        });
                    }
                    Some(RelayPacket::PeerPunchInfo {
                        session_id,
                        peer_role,
                        peer_addr: discovered_peer,
                    }) if session_id == expected_sid && peer_role == ticket.role.opposite() => {
                        peer_addr = Some(discovered_peer);
                    }
                    _ => {}
                },
                Ok(Ok(_)) => continue,
                Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionReset => continue,
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => break,
            }
        }
        if Instant::now() >= deadline {
            bail!("Timed out waiting for relay RegisterAck.");
        }
    }
}

/// Attempts simultaneous authenticated UDP hole-punching against `peer_candidates`.
///
/// Returns `Ok(Some(direct_peer_addr))` when bidirectional direct UDP reachability is
/// verified, or `Ok(None)` if no candidate responded within `punch_timeout`.
pub async fn attempt_udp_hole_punch(
    socket: &UdpSocket,
    session_id: [u8; RELAY_SESSION_ID_LEN],
    local_role: RelayRole,
    punch_key: [u8; 32],
    peer_candidates: &[SocketAddr],
    punch_timeout: Duration,
) -> Result<Option<SocketAddr>> {
    attempt_udp_hole_punch_with_rendezvous(
        socket,
        session_id,
        local_role,
        punch_key,
        peer_candidates,
        None,
        punch_timeout,
    )
    .await
}

/// Simultaneous UDP hole-punching that also absorbs live `PeerPunchInfo` candidates
/// arriving from `relay_addr` mid-punch.
pub async fn attempt_udp_hole_punch_with_rendezvous(
    socket: &UdpSocket,
    session_id: [u8; RELAY_SESSION_ID_LEN],
    local_role: RelayRole,
    punch_key: [u8; 32],
    peer_candidates: &[SocketAddr],
    relay_addr: Option<SocketAddr>,
    punch_timeout: Duration,
) -> Result<Option<SocketAddr>> {
    if punch_timeout.is_zero() {
        return Ok(None);
    }
    let local_is_v4 = matches!(socket.local_addr()?, SocketAddr::V4(_));
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    for &candidate in peer_candidates {
        if is_usable_candidate(candidate, local_is_v4) && seen.insert(candidate) {
            targets.push(candidate);
        }
    }
    if targets.is_empty() && relay_addr.is_none() {
        return Ok(None);
    }

    let mut local_nonce = [0u8; PUNCH_NONCE_LEN];
    getrandom::fill(&mut local_nonce)
        .map_err(|error| anyhow!("Randomness unavailable for hole-punch nonce: {error}"))?;
    let probe = encode_punch_packet(false, &session_id, local_role, &local_nonce, &punch_key);

    let peer_role = local_role.opposite();
    let deadline = Instant::now() + punch_timeout;
    let probe_interval = Duration::from_millis(50);
    let mut next_probe_at = Instant::now();
    let mut buf = [0u8; 256];
    let mut acked_peer: Option<(SocketAddr, Instant)> = None;
    let mut sent_ack_to: Option<SocketAddr> = None;

    while Instant::now() < deadline {
        let now = Instant::now();
        if now >= next_probe_at {
            for &target in &targets {
                let _ = socket.send_to(&probe, target).await;
            }
            next_probe_at = now + probe_interval;
        }

        if let Some((peer, acked_at)) = acked_peer
            && (sent_ack_to == Some(peer) || now.duration_since(acked_at) >= Duration::from_millis(80))
        {
            return Ok(Some(peer));
        }

        let wait_until = next_probe_at.min(deadline);
        let remaining = wait_until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            continue;
        }
        match timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, src))) => match decode_relay_packet(&buf[..n]) {
                Some(RelayPacket::PeerPunchInfo {
                    session_id: sid,
                    peer_role: announced_role,
                    peer_addr,
                }) if relay_addr == Some(src) && sid == session_id && announced_role == peer_role => {
                    if is_usable_candidate(peer_addr, local_is_v4) && seen.insert(peer_addr) {
                        targets.push(peer_addr);
                        let _ = socket.send_to(&probe, peer_addr).await;
                    }
                }
                Some(RelayPacket::PunchProbe {
                    session_id: sid,
                    sender_role,
                    nonce,
                    mac,
                }) if sid == session_id && sender_role == peer_role => {
                    let expected = compute_punch_mac(
                        &punch_key,
                        RelayPacketType::PunchProbe,
                        &session_id,
                        sender_role,
                        &nonce,
                    );
                    if bool::from(mac.ct_eq(&expected)) {
                        let ack = encode_punch_packet(
                            true,
                            &session_id,
                            local_role,
                            &nonce,
                            &punch_key,
                        );
                        let _ = socket.send_to(&ack, src).await;
                        sent_ack_to = Some(src);
                        if seen.insert(src) {
                            targets.push(src);
                            let _ = socket.send_to(&probe, src).await;
                        }
                        if let Some((peer, _)) = acked_peer
                            && peer == src
                        {
                            // Send one redundant ack so peer completes symmetrically even under loss.
                            let _ = socket.send_to(&ack, src).await;
                            return Ok(Some(src));
                        }
                    }
                }
                Some(RelayPacket::PunchAck {
                    session_id: sid,
                    sender_role,
                    nonce,
                    mac,
                }) if sid == session_id && sender_role == peer_role && nonce == local_nonce => {
                    let expected = compute_punch_mac(
                        &punch_key,
                        RelayPacketType::PunchAck,
                        &session_id,
                        sender_role,
                        &nonce,
                    );
                    if bool::from(mac.ct_eq(&expected)) {
                        if acked_peer.is_none() {
                            acked_peer = Some((src, Instant::now()));
                        }
                        if sent_ack_to == Some(src) {
                            return Ok(Some(src));
                        }
                    }
                }
                _ => {}
            },
            Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionReset => continue,
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => {}
        }
    }

    Ok(acked_peer.map(|(peer, _)| peer))
}

fn is_usable_candidate(addr: SocketAddr, local_is_v4: bool) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match (addr.ip(), local_is_v4) {
        (IpAddr::V4(ip), true) => !ip.is_unspecified() && !ip.is_broadcast() && !ip.is_multicast(),
        (IpAddr::V6(ip), false) => !ip.is_unspecified() && !ip.is_multicast(),
        _ => false,
    }
}

/// Snapshot of datagram counters observed on a `RelayFramedUdpSocket`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RelaySocketStats {
    pub tx_packets: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub rx_bytes: u64,
}

/// `quinn::AsyncUdpSocket` implementation that transparently frames QUIC TLS 1.3
/// datagrams into authenticated `RelayData` UDP packets through `RelayServer`.
pub struct RelayFramedUdpSocket {
    io: Arc<UdpSocket>,
    relay_addr: SocketAddr,
    virtual_peer_addr: SocketAddr,
    session_id: [u8; RELAY_SESSION_ID_LEN],
    local_role: RelayRole,
    expected_peer_role: RelayRole,
    auth_tag: [u8; RELAY_AUTH_TAG_LEN],
    tx_packets: AtomicU64,
    tx_bytes: AtomicU64,
    rx_packets: AtomicU64,
    rx_bytes: AtomicU64,
    keepalive_stop: watch::Sender<bool>,
}

impl fmt::Debug for RelayFramedUdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayFramedUdpSocket")
            .field("relay_addr", &self.relay_addr)
            .field("virtual_peer_addr", &self.virtual_peer_addr)
            .field("local_role", &self.local_role)
            .finish()
    }
}

impl Drop for RelayFramedUdpSocket {
    fn drop(&mut self) {
        let _ = self.keepalive_stop.send(true);
    }
}

impl RelayFramedUdpSocket {
    /// Wraps a registered `tokio::net::UdpSocket` as a `quinn::AsyncUdpSocket` over `relay_addr`.
    pub fn new(
        socket: UdpSocket,
        relay_addr: SocketAddr,
        ticket: &SignedRelayTicket,
    ) -> Result<Self> {
        Self::with_virtual_peer_addr(socket, relay_addr, relay_virtual_peer_addr(), ticket)
    }

    /// Wraps a registered `tokio::net::UdpSocket` with an explicit virtual peer address for Quinn.
    pub fn with_virtual_peer_addr(
        socket: UdpSocket,
        relay_addr: SocketAddr,
        virtual_peer_addr: SocketAddr,
        ticket: &SignedRelayTicket,
    ) -> Result<Self> {
        let session_id = ticket.session_id_bytes()?;
        let auth_tag = ticket.auth_tag()?;
        let local_role = ticket.role;
        let expected_peer_role = local_role.opposite();
        let io = Arc::new(socket);
        let (keepalive_stop, mut stop_rx) = watch::channel(false);

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let keepalive_io = io.clone();
            let keepalive_pkt = encode_keepalive(&session_id, local_role, &auth_tag);
            handle.spawn(async move {
                let mut interval = tokio::time::interval(RELAY_KEEPALIVE_INTERVAL);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    tokio::select! {
                        changed = stop_rx.changed() => {
                            if changed.is_err() || *stop_rx.borrow() {
                                break;
                            }
                        }
                        _ = interval.tick() => {
                            let _ = keepalive_io.send_to(&keepalive_pkt, relay_addr).await;
                        }
                    }
                }
            });
        }

        Ok(Self {
            io,
            relay_addr,
            virtual_peer_addr,
            session_id,
            local_role,
            expected_peer_role,
            auth_tag,
            tx_packets: AtomicU64::new(0),
            tx_bytes: AtomicU64::new(0),
            rx_packets: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            keepalive_stop,
        })
    }

    pub fn relay_addr(&self) -> SocketAddr {
        self.relay_addr
    }

    pub fn virtual_peer_addr(&self) -> SocketAddr {
        self.virtual_peer_addr
    }

    pub fn stats(&self) -> RelaySocketStats {
        RelaySocketStats {
            tx_packets: self.tx_packets.load(Ordering::Relaxed),
            tx_bytes: self.tx_bytes.load(Ordering::Relaxed),
            rx_packets: self.rx_packets.load(Ordering::Relaxed),
            rx_bytes: self.rx_bytes.load(Ordering::Relaxed),
        }
    }
}

type WritableFuture = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

struct RelayUdpPoller {
    socket: Arc<RelayFramedUdpSocket>,
    fut: StdMutex<Option<WritableFuture>>,
}

impl fmt::Debug for RelayUdpPoller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayUdpPoller")
            .field("relay_addr", &self.socket.relay_addr)
            .finish()
    }
}

impl UdpPoller for RelayUdpPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut guard = self.fut.lock().unwrap_or_else(|e| e.into_inner());
        let fut = guard.get_or_insert_with(|| {
            let io = self.socket.io.clone();
            Box::pin(async move { io.writable().await })
        });
        let result = fut.as_mut().poll(cx);
        if result.is_ready() {
            *guard = None;
        }
        result
    }
}

impl AsyncUdpSocket for RelayFramedUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(RelayUdpPoller {
            socket: self,
            fut: StdMutex::new(None),
        })
    }

    fn try_send(&self, transmit: &udp::Transmit<'_>) -> io::Result<()> {
        let contents = transmit.contents;
        if contents.is_empty() {
            return Ok(());
        }
        let seg_size = transmit
            .segment_size
            .filter(|&size| size > 0)
            .unwrap_or(contents.len());
        let mut frame = [0u8; RELAY_MAX_PACKET_LEN];
        for chunk in contents.chunks(seg_size) {
            let framed_len = encode_relay_data_into(
                &mut frame,
                &self.session_id,
                self.local_role,
                &self.auth_tag,
                chunk,
            )
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
            self.io.try_send_to(&frame[..framed_len], self.relay_addr)?;
            self.tx_packets.fetch_add(1, Ordering::Relaxed);
            self.tx_bytes
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if bufs.is_empty() || meta.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let mut raw = [0u8; RELAY_MAX_PACKET_LEN];
        loop {
            ready!(self.io.poll_recv_ready(cx))?;
            match self.io.try_recv_from(&mut raw) {
                Ok((n, src)) => {
                    if src != self.relay_addr {
                        continue;
                    }
                    let Some(RelayPacket::RelayData {
                        session_id,
                        sender_role,
                        auth_tag,
                        payload,
                    }) = decode_relay_packet(&raw[..n])
                    else {
                        continue;
                    };
                    if session_id != self.session_id
                        || sender_role != self.expected_peer_role
                        || !bool::from(auth_tag.ct_eq(&self.auth_tag))
                    {
                        continue;
                    }
                    if payload.len() > bufs[0].len() {
                        continue;
                    }
                    bufs[0][..payload.len()].copy_from_slice(payload);
                    meta[0] = udp::RecvMeta {
                        addr: self.virtual_peer_addr,
                        len: payload.len(),
                        stride: payload.len(),
                        ecn: None,
                        dst_ip: None,
                    };
                    self.rx_packets.fetch_add(1, Ordering::Relaxed);
                    self.rx_bytes
                        .fetch_add(payload.len() as u64, Ordering::Relaxed);
                    return Poll::Ready(Ok(1));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => continue,
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

/// Configuration for NAT hole-punching and UDP relay fallback.
#[derive(Clone, Debug)]
pub struct RelayConnectionConfig {
    pub relay_addr: SocketAddr,
    pub ticket: SignedRelayTicket,
    pub peer_candidates: Vec<SocketAddr>,
    pub punch_timeout: Duration,
    pub register_timeout: Duration,
    pub punch_shared_secret: Option<Vec<u8>>,
}

impl RelayConnectionConfig {
    pub fn new(relay_addr: SocketAddr, ticket: SignedRelayTicket) -> Self {
        Self {
            relay_addr,
            ticket,
            peer_candidates: Vec::new(),
            punch_timeout: DEFAULT_PUNCH_TIMEOUT,
            register_timeout: DEFAULT_REGISTER_TIMEOUT,
            punch_shared_secret: None,
        }
    }

    pub fn with_peer_candidates(mut self, candidates: Vec<SocketAddr>) -> Self {
        self.peer_candidates = candidates;
        self
    }

    pub fn with_punch_timeout(mut self, timeout: Duration) -> Self {
        self.punch_timeout = timeout;
        self
    }

    pub fn with_register_timeout(mut self, timeout: Duration) -> Self {
        self.register_timeout = timeout;
        self
    }

    pub fn with_punch_shared_secret(mut self, secret: Vec<u8>) -> Self {
        self.punch_shared_secret = Some(secret);
        self
    }
}

/// Describes the active network path selected for a QUIC session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportPath {
    Direct(SocketAddr),
    Relayed {
        relay_addr: SocketAddr,
        virtual_peer_addr: SocketAddr,
    },
}

/// Negotiated UDP transport ready to be attached to a `quinn::Endpoint`.
pub enum NegotiatedTransport {
    Direct {
        socket: std::net::UdpSocket,
        peer_addr: SocketAddr,
        observed_addr: SocketAddr,
    },
    Relayed {
        socket: Arc<RelayFramedUdpSocket>,
        relay_addr: SocketAddr,
        virtual_peer_addr: SocketAddr,
        observed_addr: SocketAddr,
    },
}

/// Binds a non-blocking UDP socket with tuned OS send/receive buffers for QUIC/relay use.
pub fn bind_tuned_udp_socket(bind_addr: SocketAddr) -> io::Result<std::net::UdpSocket> {
    let domain = match bind_addr {
        SocketAddr::V4(_) => Domain::IPV4,
        SocketAddr::V6(_) => Domain::IPV6,
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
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
    socket.bind(&SockAddr::from(bind_addr))?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

/// Registers with `config.relay_addr`, attempts direct P2P UDP hole-punching first,
/// and seamlessly falls back to `RelayFramedUdpSocket` on timeout.
pub async fn negotiate_p2p_or_relay(
    config: &RelayConnectionConfig,
) -> Result<NegotiatedTransport> {
    let bind_addr = match config.relay_addr {
        SocketAddr::V4(_) => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0)),
    };
    let std_socket = bind_tuned_udp_socket(bind_addr)?;
    let tokio_socket = UdpSocket::from_std(std_socket)?;
    let registration = register_with_relay(
        &tokio_socket,
        config.relay_addr,
        &config.ticket,
        config.register_timeout,
    )
    .await?;

    let mut candidates = config.peer_candidates.clone();
    if let Some(peer_addr) = registration.peer_addr
        && !candidates.contains(&peer_addr)
    {
        candidates.push(peer_addr);
    }

    if !config.punch_timeout.is_zero() {
        let session_id = config.ticket.session_id_bytes()?;
        let punch_key = derive_punch_key(&session_id, config.punch_shared_secret.as_deref());
        if let Some(peer_addr) = attempt_udp_hole_punch_with_rendezvous(
            &tokio_socket,
            session_id,
            config.ticket.role,
            punch_key,
            &candidates,
            Some(config.relay_addr),
            config.punch_timeout,
        )
        .await?
        {
            let std_socket = tokio_socket.into_std()?;
            std_socket.set_nonblocking(true)?;
            return Ok(NegotiatedTransport::Direct {
                socket: std_socket,
                peer_addr,
                observed_addr: registration.observed_addr,
            });
        }
    }

    let framed = Arc::new(RelayFramedUdpSocket::new(
        tokio_socket,
        config.relay_addr,
        &config.ticket,
    )?);
    let virtual_peer_addr = framed.virtual_peer_addr();
    Ok(NegotiatedTransport::Relayed {
        socket: framed,
        relay_addr: config.relay_addr,
        virtual_peer_addr,
        observed_addr: registration.observed_addr,
    })
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    use std::time::Duration;

    use tokio::net::UdpSocket;

    use super::{
        PROBE_REQ_MIN_LEN, PUNCH_PACKET_LEN, RELAY_DATA_HEADER_LEN, RelayPacket, RelayRole,
        RelayTicket, attempt_udp_hole_punch, decode_relay_packet, derive_punch_key,
        discover_reflexive_addr, encode_hex, encode_keepalive, encode_peer_punch_info,
        encode_probe_req, encode_probe_resp, encode_register, encode_register_ack,
        encode_relay_data_into, generate_relay_nonce, generate_relay_session_id, hmac_sha256,
        now_unix_ms,
    };

    #[test]
    fn hmac_sha256_matches_rfc_4231_test_vectors() {
        // RFC 4231 Test Case 1
        let key1 = [0x0bu8; 20];
        let mac1 = hmac_sha256(&key1, b"Hi There");
        assert_eq!(
            encode_hex(&mac1),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );

        // RFC 4231 Test Case 2
        let mac2 = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            encode_hex(&mac2),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        // RFC 4231 Test Case 6 (key > 64-byte block size)
        let key6 = [0xaau8; 131];
        let mac6 = hmac_sha256(
            &key6,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            encode_hex(&mac6),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn signed_relay_ticket_verifies_and_rejects_tampering_or_expiry() {
        let secret = b"super-secret-relay-key-32-bytes!";
        let now = now_unix_ms();
        let ticket = RelayTicket {
            session_id: generate_relay_session_id().unwrap(),
            device_id: "device-macbook-01".to_owned(),
            role: RelayRole::Host,
            expires_at_unix_ms: now + 60_000,
            nonce: generate_relay_nonce().unwrap(),
        };
        let signed = ticket.sign(secret).unwrap();
        assert!(signed.verify(secret, now).is_ok());

        // Wrong secret fails
        assert!(signed.verify(b"wrong-secret", now).is_err());
        // Expired fails
        assert!(signed.verify(secret, now + 60_001).is_err());

        // Role tamper fails
        let mut tampered_role = signed.clone();
        tampered_role.role = RelayRole::Viewer;
        assert!(tampered_role.verify(secret, now).is_err());

        // Session ID tamper fails
        let mut tampered_sid = signed.clone();
        tampered_sid.session_id = generate_relay_session_id().unwrap();
        assert!(tampered_sid.verify(secret, now).is_err());

        // Expiry tamper fails
        let mut tampered_exp = signed.clone();
        tampered_exp.expires_at_unix_ms += 1;
        assert!(tampered_exp.verify(secret, now).is_err());

        // Signature tamper fails (flip first byte deterministically)
        let mut tampered_sig = signed;
        let mut raw_sig = tampered_sig.signature_bytes().unwrap();
        raw_sig[0] ^= 0x01;
        tampered_sig.signature_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            raw_sig,
        );
        assert!(tampered_sig.verify(secret, now).is_err());
    }

    #[test]
    fn wire_codec_round_trips_and_enforces_zero_amplification() {
        let tx_id = [0x42u8; 12];
        let req = encode_probe_req(tx_id);
        assert_eq!(req.len(), PROBE_REQ_MIN_LEN);
        assert_eq!(decode_relay_packet(&req), Some(RelayPacket::ProbeReq { tx_id }));
        // Truncated probe rejected (prevents amplification)
        assert_eq!(decode_relay_packet(&req[..PROBE_REQ_MIN_LEN - 1]), None);

        let mut resp_buf = [0u8; 64];
        let v4_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 54321));
        let v4_len = encode_probe_resp(tx_id, v4_addr, &mut resp_buf);
        assert!(v4_len <= req.len());
        assert_eq!(
            decode_relay_packet(&resp_buf[..v4_len]),
            Some(RelayPacket::ProbeResp {
                tx_id,
                observed_addr: v4_addr
            })
        );

        let v6_addr: SocketAddr = "[2001:db8::42]:54321".parse().unwrap();
        let v6_len = encode_probe_resp(tx_id, v6_addr, &mut resp_buf);
        assert!(v6_len <= req.len());
        assert_eq!(
            decode_relay_packet(&resp_buf[..v6_len]),
            Some(RelayPacket::ProbeResp {
                tx_id,
                observed_addr: v6_addr
            })
        );

        let secret = b"test-secret-key";
        let ticket = RelayTicket {
            session_id: generate_relay_session_id().unwrap(),
            device_id: "dev-1".to_owned(),
            role: RelayRole::Viewer,
            expires_at_unix_ms: now_unix_ms() + 30_000,
            nonce: generate_relay_nonce().unwrap(),
        }
        .sign(secret)
        .unwrap();
        let reg = encode_register(&ticket).unwrap();
        let Some(RelayPacket::Register { ticket_json }) = decode_relay_packet(&reg) else {
            panic!("expected Register");
        };
        let parsed: super::SignedRelayTicket = serde_json::from_slice(ticket_json).unwrap();
        assert_eq!(parsed, ticket);

        let sid = ticket.session_id_bytes().unwrap();
        let tag = ticket.auth_tag().unwrap();
        let ack_len = encode_register_ack(sid, RelayRole::Viewer, v4_addr, &mut resp_buf);
        assert_eq!(
            decode_relay_packet(&resp_buf[..ack_len]),
            Some(RelayPacket::RegisterAck {
                session_id: sid,
                role: RelayRole::Viewer,
                observed_addr: v4_addr,
            })
        );

        let punch_len = encode_peer_punch_info(sid, RelayRole::Host, v4_addr, &mut resp_buf);
        assert_eq!(
            decode_relay_packet(&resp_buf[..punch_len]),
            Some(RelayPacket::PeerPunchInfo {
                session_id: sid,
                peer_role: RelayRole::Host,
                peer_addr: v4_addr,
            })
        );

        let mut data_buf = [0u8; 256];
        let payload = b"opaque-quic-ciphertext";
        let data_len =
            encode_relay_data_into(&mut data_buf, &sid, RelayRole::Viewer, &tag, payload).unwrap();
        assert_eq!(data_len, RELAY_DATA_HEADER_LEN + payload.len());
        assert_eq!(
            decode_relay_packet(&data_buf[..data_len]),
            Some(RelayPacket::RelayData {
                session_id: sid,
                sender_role: RelayRole::Viewer,
                auth_tag: tag,
                payload,
            })
        );

        let ka = encode_keepalive(&sid, RelayRole::Host, &tag);
        assert_eq!(
            decode_relay_packet(&ka),
            Some(RelayPacket::Keepalive {
                session_id: sid,
                sender_role: RelayRole::Host,
                auth_tag: tag,
            })
        );

        let key = derive_punch_key(&sid, Some(b"pairing-secret"));
        let probe = super::encode_punch_packet(false, &sid, RelayRole::Host, &[7u8; 8], &key);
        assert_eq!(probe.len(), PUNCH_PACKET_LEN);
        assert!(matches!(
            decode_relay_packet(&probe),
            Some(RelayPacket::PunchProbe { .. })
        ));
    }

    #[tokio::test]
    async fn direct_udp_hole_punch_succeeds_between_reachable_peers_and_rejects_wrong_key() {
        let host_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let viewer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let host_addr = host_sock.local_addr().unwrap();
        let viewer_addr = viewer_sock.local_addr().unwrap();

        let sid = super::parse_session_id_bytes(&generate_relay_session_id().unwrap()).unwrap();
        let key = derive_punch_key(&sid, Some(b"shared-pairing-secret"));

        let host_targets = [viewer_addr];
        let viewer_targets = [host_addr];

        let (host_res, viewer_res) = tokio::join!(
            attempt_udp_hole_punch(
                &host_sock,
                sid,
                RelayRole::Host,
                key,
                &host_targets,
                Duration::from_secs(2),
            ),
            attempt_udp_hole_punch(
                &viewer_sock,
                sid,
                RelayRole::Viewer,
                key,
                &viewer_targets,
                Duration::from_secs(2),
            )
        );

        assert_eq!(host_res.unwrap(), Some(viewer_addr));
        assert_eq!(viewer_res.unwrap(), Some(host_addr));

        // Mismatched key must time out without authenticating
        let wrong_key = derive_punch_key(&sid, Some(b"different-secret"));
        let (h2, v2) = tokio::join!(
            attempt_udp_hole_punch(
                &host_sock,
                sid,
                RelayRole::Host,
                key,
                &host_targets,
                Duration::from_millis(180),
            ),
            attempt_udp_hole_punch(
                &viewer_sock,
                sid,
                RelayRole::Viewer,
                wrong_key,
                &viewer_targets,
                Duration::from_millis(180),
            )
        );
        assert_eq!(h2.unwrap(), None);
        assert_eq!(v2.unwrap(), None);
    }

    #[tokio::test]
    async fn viewer_connect_with_relay_fallback_prefers_direct_path_when_reachable() {
        use crate::{
            network::Pairing,
            session::{SessionHost, StreamPreference, TransportPath, ViewerSession},
            video::{Codec, Format},
        };

        let format = Format {
            width: 1280,
            height: 720,
            frames_per_second: 60,
            codec: Codec::H264,
            hdr: false,
        };
        let host = SessionHost::bind(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            format,
            false,
        )
        .unwrap();
        let addr = host.address().unwrap();
        let pairing = Pairing::parse(&host.pairing_code()).unwrap();
        let host_task = tokio::spawn(async move { host.accept().await.unwrap() });

        let viewer = ViewerSession::connect_with_relay_fallback(
            &[addr],
            pairing,
            StreamPreference::default(),
            None,
        )
        .await
        .unwrap();
        let _host_session = host_task.await.unwrap();
        assert_eq!(viewer.transport_path(), TransportPath::Direct(addr.into()));
        viewer.disconnect().await;
    }

    #[tokio::test]
    async fn discover_reflexive_addr_returns_bound_socket_addr() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let expected_client_addr = client.local_addr().unwrap();

        let responder = tokio::spawn(async move {
            let mut buf = [0u8; 128];
            let (n, src) = server.recv_from(&mut buf).await.unwrap();
            let Some(RelayPacket::ProbeReq { tx_id }) = decode_relay_packet(&buf[..n]) else {
                panic!("expected ProbeReq");
            };
            let mut resp = [0u8; 64];
            let len = encode_probe_resp(tx_id, src, &mut resp);
            assert!(len <= n);
            server.send_to(&resp[..len], src).await.unwrap();
        });

        let observed = discover_reflexive_addr(&client, server_addr, Duration::from_secs(2))
            .await
            .unwrap();
        responder.await.unwrap();
        assert_eq!(observed, expected_client_addr);
    }
}
