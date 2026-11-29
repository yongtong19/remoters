//! Establishes direct remote desktop sessions and exposes their media and input.
use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body, Frame, Incoming},
    header::{
        ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
        CACHE_CONTROL, CONTENT_TYPE, HeaderValue,
    },
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

use crate::{
    Input as DesktopInput, Point,
    account::IceServerConfig,
    network::{
        self, Pairing,
        signaling::{self, SignalingHost},
    },
    session::{
        AudioFrame, ClipboardData, DisplayPreference, HostInput as SessionHostInput,
        StreamPreference,
        input_queue::{CoalesceInputItem, MoveCoalescingBuffer},
    },
    video::{AccessUnit, Codec, Format, ReceivedFrame},
    webrtc::{
        AUDIO_QUEUE_CAPACITY, Command, Peer, PublishEvent, default_web_receive_dir,
        sdp_negotiated_video_codec, sdp_supports_codec,
    },
};

impl CoalesceInputItem for PublishEvent {
    fn as_move_point(&self) -> Option<Point> {
        match self {
            Self::Input(DesktopInput::Move(at)) => Some(*at),
            _ => None,
        }
    }

    fn from_move_point(at: Point) -> Self {
        Self::Input(DesktopInput::Move(at))
    }

    fn is_gamepad(&self) -> bool {
        matches!(self, Self::Input(DesktopInput::Gamepad(_)))
    }

    fn is_reliable_input(&self) -> bool {
        matches!(
            self,
            Self::Input(
                DesktopInput::Button { .. }
                    | DesktopInput::Key { .. }
                    | DesktopInput::Scroll { .. }
                    | DesktopInput::Release
            )
        )
    }

    fn flushes_pending_move(&self) -> bool {
        matches!(self, Self::Input(event) if !matches!(event, DesktopInput::Move(_)))
    }
}

fn drain_ready_publish_events(
    events: &mut mpsc::Receiver<PublishEvent>,
    coalesced: &mut MoveCoalescingBuffer<PublishEvent>,
) -> Option<PublishEvent> {
    while let Ok(event) = events.try_recv() {
        coalesced.push(event);
    }
    coalesced.pop()
}

pub use crate::webrtc::MAX_WEB_FILE_BYTES;

const SEND_TIMEOUT: Duration = Duration::from_millis(100);
const HTTP_OFFER_MAX_BYTES: usize = 128 * 1024;
const HTTP_PREVIEW_REQUEST_MAX_BYTES: usize = 4 * 1024;
const HTTP_PREVIEW_RESPONSE_MAX_BYTES: usize = 2 * 1024 * 1024;
const HTTP_OFFER_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_PREVIEW_TIMEOUT: Duration = Duration::from_millis(2500);
const JSON_CONTENT_TYPE: &str = "application/json";
const PNG_CONTENT_TYPE: &str = "image/png";
const NDJSON_CONTENT_TYPE: &str = "application/x-ndjson; charset=utf-8";
const DEFAULT_DEBUG_STREAM_INTERVAL_MS: u64 = 250;
const MIN_DEBUG_STREAM_INTERVAL_MS: u64 = 50;
const MAX_DEBUG_STREAM_INTERVAL_MS: u64 = 5_000;

/// Constant-time verification of a pairing code offered over HTTP signaling against
/// the host's active pairing code.
pub fn verify_pairing_code(expected_code: &str, offered_code: &str) -> bool {
    let (Ok(expected), Ok(offered)) = (Pairing::parse(expected_code), Pairing::parse(offered_code))
    else {
        return false;
    };
    bool::from(expected.secret().ct_eq(offered.secret()))
}

/// Returns true if the browser's SDP offer advertises `codec` in an active `m=video` section.
pub fn offer_supports_codec(offer_sdp: &str, codec: Codec) -> bool {
    sdp_supports_codec(offer_sdp, codec)
}

pub struct SessionHost {
    signal: SignalingHost,
    format: Format,
    view_only: bool,
}

impl SessionHost {
    pub fn bind(address: SocketAddrV4, format: Format, view_only: bool) -> Result<Self> {
        format.validate()?;
        Ok(Self {
            signal: SignalingHost::bind(address)?,
            format,
            view_only,
        })
    }

    pub fn address(&self) -> Result<SocketAddrV4> {
        self.signal.address()
    }

    pub fn pairing_code(&self) -> String {
        self.signal.pairing_code()
    }

    pub async fn accept(&self) -> Result<HostSession> {
        let mut peer = Peer::bind(*self.address()?.ip(), Some(self.format.codec)).await?;
        let address = self.signal.accept(|sdp| peer.accept_offer(&sdp)).await?;
        let (requests, feedback) = mpsc::channel(1);
        let (events, incoming) = mpsc::channel(96);
        let connection = peer
            .publish(self.format, requests.clone(), events, !self.view_only)
            .await?;
        Ok(HostSession {
            control: connection.control,
            worker: connection.worker,
            feedback,
            previous: None,
            requests,
            address,
            incoming,
            coalesced: MoveCoalescingBuffer::new(),
        })
    }
}

pub enum HostInput {
    Remote(DesktopInput),
    Keyframe,
}

pub struct HostSession {
    control: mpsc::Sender<Command>,
    worker: JoinHandle<Result<()>>,
    feedback: mpsc::Receiver<()>,
    previous: Option<u64>,
    requests: mpsc::Sender<()>,
    address: SocketAddr,
    incoming: mpsc::Receiver<PublishEvent>,
    coalesced: MoveCoalescingBuffer<PublishEvent>,
}

impl HostSession {
    pub fn peer_address(&self) -> SocketAddr {
        self.address
    }

    /// The host is the authority for whether a session admits input.
    pub async fn input(&mut self) -> Result<Option<DesktopInput>> {
        loop {
            if let Some(event) = drain_ready_publish_events(&mut self.incoming, &mut self.coalesced)
            {
                if let PublishEvent::Input(input) = event {
                    return Ok(Some(input));
                }
                continue;
            }
            match self.incoming.recv().await {
                Some(event) => {
                    self.coalesced.push(event);
                }
                None => {
                    (&mut self.worker).await??;
                    return Ok(None);
                }
            }
        }
    }

    pub async fn next_input(&mut self) -> Result<Option<HostInput>> {
        loop {
            if let Some(event) = drain_ready_publish_events(&mut self.incoming, &mut self.coalesced)
            {
                match event {
                    PublishEvent::Input(input) => return Ok(Some(HostInput::Remote(input))),
                    PublishEvent::Bitrate(_)
                    | PublishEvent::Clipboard(_)
                    | PublishEvent::FileReceived(_) => continue,
                }
            }
            tokio::select! {
                biased;
                Some(()) = self.feedback.recv() => return Ok(Some(HostInput::Keyframe)),
                event = self.incoming.recv() => match event {
                    Some(event) => {
                        self.coalesced.push(event);
                    }
                    None => {
                        (&mut self.worker).await??;
                        return Ok(None);
                    }
                },
            }
        }
    }

    /// Returns false when the queue is full or a fresh keyframe is needed.
    pub async fn send(&mut self, unit: &AccessUnit) -> Result<bool> {
        ensure!(
            self.previous
                .is_none_or(|previous| unit.sequence > previous),
            "Video sequence numbers must increase."
        );
        if self.previous.and_then(|previous| previous.checked_add(1)) != Some(unit.sequence)
            && !unit.is_random_access()
        {
            let _ = self.requests.try_send(());
            return Ok(false);
        }
        match timeout(
            SEND_TIMEOUT,
            self.control.send(Command::Frame(unit.clone())),
        )
        .await
        {
            Ok(result) => {
                result.context("The WebRTC sender stopped.")?;
                self.previous = Some(unit.sequence);
                Ok(true)
            }
            Err(_) => {
                let _ = self.requests.try_send(());
                Ok(false)
            }
        }
    }

    /// Waits for RTCP loss feedback or a request after a locally dropped frame.
    pub async fn keyframe_requested(&mut self) -> Result<()> {
        self.feedback
            .recv()
            .await
            .context("The WebRTC sender stopped.")
    }

    /// Gives WebRTC a short window to flush packets and handle feedback.
    pub async fn finish(self) -> Result<()> {
        self.control
            .send(Command::Finish)
            .await
            .context("The WebRTC sender stopped.")?;
        self.worker.await?
    }
}

pub struct ViewerSession {
    control: mpsc::Sender<Command>,
    can_control: bool,
    worker: Option<JoinHandle<Result<()>>>,
    frames: mpsc::Receiver<ReceivedFrame>,
}

impl ViewerSession {
    pub async fn connect(address: SocketAddrV4, pairing: Pairing) -> Result<Self> {
        let local = network::local_route(address)?;
        let mut peer = Peer::bind(local, None).await?;
        let (offer, pending) = peer.video_offer()?;
        let answer = signaling::offer(address, &pairing, offer).await?;
        peer.accept_answer(pending, &answer)?;
        let (out, frames) = mpsc::channel(8);
        let connection = peer.subscribe(out).await?;
        Ok(Self {
            control: connection.control,
            can_control: connection.can_control,
            worker: Some(connection.worker),
            frames,
        })
    }

    pub fn can_control(&self) -> bool {
        self.can_control
    }

    pub async fn input(&self, input: DesktopInput) -> Result<()> {
        if self.can_control {
            timeout(SEND_TIMEOUT, self.control.send(Command::Input(input)))
                .await?
                .context("The WebRTC session stopped.")?;
        }
        Ok(())
    }

    pub async fn disconnect(self) {
        let _ = timeout(SEND_TIMEOUT, self.control.send(Command::Finish)).await;
        drop(self.control);
        if let Some(worker) = self.worker {
            let _ = worker.await;
        }
    }

    pub async fn recv(&mut self) -> Result<Option<ReceivedFrame>> {
        if let Some(frame) = self.frames.recv().await {
            return Ok(Some(frame));
        }
        if let Some(worker) = self.worker.take() {
            worker.await??;
        }
        Ok(None)
    }
}

/// Pending browser WebRTC peer awaiting format/access approval from the host broadcast loop.
pub struct PendingWebRtcPeer {
    offer_sdp: String,
    peer_address: SocketAddr,
    stream_preference: StreamPreference,
    view_only: bool,
    ice_servers: Vec<IceServerConfig>,
    allow_public_peers: bool,
    receive_dir: Option<PathBuf>,
}

impl PendingWebRtcPeer {
    pub fn new(
        offer_sdp: String,
        peer_address: SocketAddr,
        stream_preference: StreamPreference,
    ) -> Self {
        Self {
            offer_sdp,
            peer_address,
            stream_preference,
            view_only: false,
            ice_servers: Vec::new(),
            allow_public_peers: false,
            receive_dir: None,
        }
    }

    pub fn with_view_only(mut self, view_only: bool) -> Self {
        self.view_only = view_only;
        self
    }

    pub fn with_ice_servers(mut self, ice_servers: Vec<IceServerConfig>) -> Self {
        self.ice_servers = ice_servers;
        self
    }

    pub fn with_allow_public_peers(mut self, allow_public_peers: bool) -> Self {
        self.allow_public_peers = allow_public_peers;
        self
    }

    pub fn with_receive_dir(mut self, receive_dir: Option<PathBuf>) -> Self {
        self.receive_dir = receive_dir;
        self
    }

    pub fn view_only(&self) -> bool {
        self.view_only
    }

    pub fn receive_dir(&self) -> Option<&Path> {
        self.receive_dir.as_deref()
    }

    pub fn ice_servers(&self) -> &[IceServerConfig] {
        &self.ice_servers
    }

    pub fn allow_public_peers(&self) -> bool {
        self.allow_public_peers
    }

    pub fn peer_address(&self) -> SocketAddr {
        self.peer_address
    }

    pub fn display_preference(&self) -> Option<DisplayPreference> {
        self.stream_preference.display
    }

    pub fn stream_preference(&self) -> StreamPreference {
        self.stream_preference
    }

    pub fn supports_codec(&self, codec: Codec) -> bool {
        offer_supports_codec(&self.offer_sdp, codec)
    }

    /// Accepts the SDP offer, spawns the background WebRTC ICE/DTLS/RTP/SCTP worker,
    /// and returns `(answer_sdp, WebRtcHostSession)` immediately so HTTP signaling can reply.
    pub async fn start(
        self,
        bind_ip: Ipv4Addr,
        candidate_ips: &[Ipv4Addr],
        format: Format,
        view_only: bool,
    ) -> Result<(String, WebRtcHostSession)> {
        format.validate()?;
        ensure!(
            !format.hdr,
            "WebRTC browser sessions require SDR video format."
        );
        ensure!(
            matches!(format.codec, Codec::H264 | Codec::Hevc),
            "WebRTC browser sessions support H.264 and HEVC only."
        );

        let stun_urls = collect_stun_urls(&self.ice_servers);
        let allow_public = self.allow_public_peers || !stun_urls.is_empty();
        let mut peer = Peer::bind_with_options(
            bind_ip,
            candidate_ips,
            Some(format.codec),
            &stun_urls,
            allow_public,
        )
        .await?;
        let answer_sdp = peer
            .accept_offer(&self.offer_sdp)
            .context("Could not negotiate WebRTC SDP answer.")?;
        let negotiated = sdp_negotiated_video_codec(&answer_sdp);
        ensure!(
            negotiated == Some(format.codec),
            "Browser SDP offer did not negotiate {:?}.",
            format.codec
        );

        let (requests, feedback) = mpsc::channel(1);
        let (events_tx, events_rx) = mpsc::channel(96);
        let (audio_tx, audio_rx) = mpsc::channel(AUDIO_QUEUE_CAPACITY);
        let effective_view_only = view_only || self.view_only;
        let receive_dir = (!effective_view_only)
            .then(|| self.receive_dir.unwrap_or_else(default_web_receive_dir));
        let connection = peer.publish_async(
            format,
            requests.clone(),
            events_tx,
            audio_rx,
            !effective_view_only,
            receive_dir,
        );

        Ok((
            answer_sdp,
            WebRtcHostSession {
                video: WebRtcHostVideoSender {
                    control: connection.control,
                    audio: audio_tx,
                    requests,
                    connected: connection.connected,
                    previous: None,
                    peer_address: self.peer_address,
                },
                inputs: WebRtcHostInputReceiver {
                    worker: connection.worker,
                    events: events_rx,
                    feedback,
                    coalesced: MoveCoalescingBuffer::new(),
                },
            },
        ))
    }
}

/// Cloneable auxiliary sender for streaming audio and clipboard text to a WebRTC browser peer.
#[derive(Clone)]
pub struct WebRtcAuxSender {
    control: mpsc::Sender<Command>,
    audio: mpsc::Sender<AudioFrame>,
}

impl WebRtcAuxSender {
    /// Queues an audio frame for `"remoters-audio"`, dropping on full queue so video/input never stall.
    pub fn send_audio(&self, frame: AudioFrame) -> Result<()> {
        frame.validate()?;
        match self.audio.try_send(frame) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                bail!("WebRTC audio channel closed.")
            }
        }
    }

    /// Sends a UTF-8 clipboard text update over `"remoters-control"`, dropping if busy.
    pub fn send_clipboard_text(&self, text: String) {
        let _ = self.control.try_send(Command::ClipboardText(text));
    }
}

pub struct WebRtcHostVideoSender {
    control: mpsc::Sender<Command>,
    audio: mpsc::Sender<AudioFrame>,
    requests: mpsc::Sender<()>,
    connected: Arc<AtomicBool>,
    previous: Option<u64>,
    peer_address: SocketAddr,
}

impl WebRtcHostVideoSender {
    pub fn aux_sender(&self) -> WebRtcAuxSender {
        WebRtcAuxSender {
            control: self.control.clone(),
            audio: self.audio.clone(),
        }
    }

    pub fn peer_address(&self) -> SocketAddr {
        self.peer_address
    }

    pub fn send_audio(&self, frame: AudioFrame) -> Result<()> {
        self.aux_sender().send_audio(frame)
    }

    /// Sends an encoded video access unit to the WebRTC peer.
    /// Returns `Ok(false)` while ICE/DTLS is still connecting or when a fresh keyframe is needed.
    pub async fn send(&mut self, unit: &AccessUnit) -> Result<bool> {
        ensure!(
            self.previous
                .is_none_or(|previous| unit.sequence > previous),
            "Video sequence numbers must increase."
        );
        if self.control.is_closed() {
            bail!("The WebRTC sender stopped.");
        }
        if !self.connected.load(Ordering::Acquire) {
            return Ok(false);
        }
        if self.previous.and_then(|previous| previous.checked_add(1)) != Some(unit.sequence)
            && !unit.is_random_access()
        {
            let _ = self.requests.try_send(());
            return Ok(false);
        }
        match timeout(
            SEND_TIMEOUT,
            self.control.send(Command::Frame(unit.clone())),
        )
        .await
        {
            Ok(result) => {
                result.context("The WebRTC sender stopped.")?;
                self.previous = Some(unit.sequence);
                Ok(true)
            }
            Err(_) => {
                let _ = self.requests.try_send(());
                Ok(false)
            }
        }
    }
}

pub struct WebRtcHostInputReceiver {
    worker: JoinHandle<Result<()>>,
    events: mpsc::Receiver<PublishEvent>,
    feedback: mpsc::Receiver<()>,
    coalesced: MoveCoalescingBuffer<PublishEvent>,
}

impl WebRtcHostInputReceiver {
    pub async fn next_input(&mut self) -> Result<Option<SessionHostInput>> {
        loop {
            if let Some(event) = drain_ready_publish_events(&mut self.events, &mut self.coalesced) {
                return Ok(Some(match event {
                    PublishEvent::Input(remote) => SessionHostInput::Remote(remote),
                    PublishEvent::Bitrate(mbps) => SessionHostInput::Bitrate(mbps),
                    PublishEvent::Clipboard(text) => {
                        SessionHostInput::Clipboard(ClipboardData::Text(text))
                    }
                    PublishEvent::FileReceived(file) => SessionHostInput::FileReceived(file),
                }));
            }
            tokio::select! {
                biased;
                Some(()) = self.feedback.recv() => return Ok(Some(SessionHostInput::Keyframe)),
                event = self.events.recv() => match event {
                    Some(event) => {
                        self.coalesced.push(event);
                    }
                    None => {
                        (&mut self.worker).await??;
                        return Ok(None);
                    }
                },
            }
        }
    }
}

impl Drop for WebRtcHostInputReceiver {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

/// Active browser WebRTC host session mirroring QUIC's `HostSession` split & N-to-1 interface.
pub struct WebRtcHostSession {
    video: WebRtcHostVideoSender,
    inputs: WebRtcHostInputReceiver,
}

impl WebRtcHostSession {
    pub fn split(self) -> (WebRtcHostVideoSender, WebRtcHostInputReceiver) {
        (self.video, self.inputs)
    }

    pub fn aux_sender(&self) -> WebRtcAuxSender {
        self.video.aux_sender()
    }

    pub fn peer_address(&self) -> SocketAddr {
        self.video.peer_address()
    }

    pub fn send_audio(&self, frame: AudioFrame) -> Result<()> {
        self.video.send_audio(frame)
    }

    pub async fn send(&mut self, unit: &AccessUnit) -> Result<bool> {
        self.video.send(unit).await
    }

    pub async fn next_input(&mut self) -> Result<Option<SessionHostInput>> {
        self.inputs.next_input().await
    }
}

// ---------------------------------------------------------------------------
// Lightweight HTTP/1.1 Signaling & Static PWA Asset Server
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct WebRtcStaticAsset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub body: &'static [u8],
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WebRtcOfferRequest {
    pub code: String,
    pub sdp: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub max_fps: Option<u16>,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub bitrate_mbps: Option<u16>,
    #[serde(default)]
    pub view_only: bool,
    #[serde(default)]
    pub ice_servers: Vec<IceServerConfig>,
    #[serde(default)]
    pub allow_public_peers: bool,
}

// ---------------------------------------------------------------------------
// Lightweight RFC 5389 STUN Binding Client (Host srflx Public ICE Gathering)
// ---------------------------------------------------------------------------

const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS_RESPONSE: u16 = 0x0101;
const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_MAGIC_COOKIE_BYTES: [u8; 4] = STUN_MAGIC_COOKIE.to_be_bytes();
const STUN_ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const STUN_ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const STUN_FAMILY_IPV4: u8 = 0x01;
const STUN_FAMILY_IPV6: u8 = 0x02;
const DEFAULT_STUN_PORT: u16 = 3478;
const MAX_STUN_TARGETS: usize = 4;
const STUN_DNS_TIMEOUT: Duration = Duration::from_millis(600);
const STUN_RETRANSMIT_DELAY: Duration = Duration::from_millis(350);

/// Extracts deduplicated UDP `stun:` URLs from an `IceServerConfig` list.
pub fn collect_stun_urls(ice_servers: &[IceServerConfig]) -> Vec<String> {
    let mut urls = Vec::new();
    for server in ice_servers {
        for raw in &server.urls {
            let trimmed = raw.trim();
            if parse_stun_url(trimmed).is_some() && !urls.iter().any(|u| u == trimmed) {
                urls.push(trimmed.to_owned());
            }
        }
    }
    urls
}

/// Parses a UDP STUN URL (`stun:host[:port]` or `stun://host[:port][?transport=udp]`) into `(host, port)`.
/// Returns `None` for non-STUN schemes (`turn:`, `turns:`, `stuns:`) or TCP transport.
pub fn parse_stun_url(raw: &str) -> Option<(String, u16)> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("stun://") {
        &trimmed[7..]
    } else if lower.starts_with("stun:") {
        &trimmed[5..]
    } else {
        return None;
    };

    let (authority_raw, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    if let Some(q) = query {
        for param in q.split('&') {
            if let Some((k, v)) = param.split_once('=')
                && k.eq_ignore_ascii_case("transport")
                && !v.eq_ignore_ascii_case("udp")
            {
                return None;
            }
        }
    }

    let authority = authority_raw.trim_end_matches('/').trim();
    if authority.is_empty() {
        return None;
    }

    if let Some(after_bracket) = authority.strip_prefix('[') {
        let (host, tail) = after_bracket.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = if tail.is_empty() {
            DEFAULT_STUN_PORT
        } else if let Some(port_str) = tail.strip_prefix(':') {
            let p: u16 = port_str.parse().ok()?;
            if p == 0 {
                return None;
            }
            p
        } else {
            return None;
        };
        return Some((host.to_owned(), port));
    }

    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            return None;
        }
        let port: u16 = port_str.parse().ok()?;
        if port == 0 {
            return None;
        }
        Some((host.to_owned(), port))
    } else {
        Some((authority.to_owned(), DEFAULT_STUN_PORT))
    }
}

/// Encodes a 20-byte RFC 5389 STUN Binding Request with the given 12-byte Transaction ID.
pub fn build_stun_binding_request(transaction_id: [u8; 12]) -> [u8; 20] {
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes());
    pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE_BYTES);
    pkt[8..20].copy_from_slice(&transaction_id);
    pkt
}

/// Parses an RFC 5389 STUN Binding Success Response and extracts the reflexive `SocketAddr`
/// from `XOR-MAPPED-ADDRESS` (preferred) or `MAPPED-ADDRESS` (fallback).
pub fn parse_stun_binding_response(packet: &[u8], expected_tx_id: &[u8; 12]) -> Option<SocketAddr> {
    if packet.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([packet[0], packet[1]]);
    if msg_type != STUN_BINDING_SUCCESS_RESPONSE {
        return None;
    }
    let msg_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if !msg_len.is_multiple_of(4) || 20 + msg_len > packet.len() {
        return None;
    }
    if packet[4..8] != STUN_MAGIC_COOKIE_BYTES {
        return None;
    }
    if &packet[8..20] != expected_tx_id {
        return None;
    }

    let end = 20 + msg_len;
    let mut offset = 20usize;
    let mut mapped_fallback: Option<SocketAddr> = None;

    while offset + 4 <= end {
        let attr_type = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let attr_len = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
        let val_start = offset + 4;
        let Some(val_end) = val_start.checked_add(attr_len) else {
            break;
        };
        if val_end > end {
            break;
        }
        let val = &packet[val_start..val_end];

        match attr_type {
            STUN_ATTR_XOR_MAPPED_ADDRESS => {
                if let Some(addr) = parse_stun_address_attr(val, true, expected_tx_id) {
                    return Some(addr);
                }
            }
            STUN_ATTR_MAPPED_ADDRESS if mapped_fallback.is_none() => {
                mapped_fallback = parse_stun_address_attr(val, false, expected_tx_id);
            }
            _ => {}
        }

        let padded = (attr_len + 3) & !3;
        offset = match val_start.checked_add(padded) {
            Some(next) => next,
            None => break,
        };
    }

    mapped_fallback
}

fn parse_stun_address_attr(val: &[u8], xor: bool, tx_id: &[u8; 12]) -> Option<SocketAddr> {
    if val.len() < 4 {
        return None;
    }
    let family = val[1];
    let raw_port = u16::from_be_bytes([val[2], val[3]]);
    let port = if xor {
        raw_port ^ (STUN_MAGIC_COOKIE >> 16) as u16
    } else {
        raw_port
    };
    if port == 0 {
        return None;
    }
    match family {
        STUN_FAMILY_IPV4 => {
            if val.len() < 8 {
                return None;
            }
            let raw_ip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]);
            let ip = if xor {
                raw_ip ^ STUN_MAGIC_COOKIE
            } else {
                raw_ip
            };
            Some(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(ip), port)))
        }
        STUN_FAMILY_IPV6 => {
            if val.len() < 20 {
                return None;
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&val[4..20]);
            if xor {
                for i in 0..4 {
                    octets[i] ^= STUN_MAGIC_COOKIE_BYTES[i];
                }
                for i in 0..12 {
                    octets[4 + i] ^= tx_id[i];
                }
            }
            Some(SocketAddr::V6(std::net::SocketAddrV6::new(
                std::net::Ipv6Addr::from(octets),
                port,
                0,
                0,
            )))
        }
        _ => None,
    }
}

/// Performs a lightweight RFC 5389 STUN Binding query directly on `socket` (the Host's `str0m`
/// UDP socket) against the provided STUN URLs and returns `(srflx_addr, stun_server_addr)` for
/// the first valid IPv4 reflexive mapping discovered before `gather_timeout`.
pub async fn gather_stun_srflx_on_socket(
    socket: &tokio::net::UdpSocket,
    stun_urls: &[String],
    gather_timeout: Duration,
) -> Option<(SocketAddrV4, SocketAddrV4)> {
    let mut host_ports: Vec<(String, u16)> = Vec::new();
    for raw in stun_urls {
        if let Some(hp) = parse_stun_url(raw)
            && !host_ports.contains(&hp)
        {
            host_ports.push(hp);
            if host_ports.len() >= MAX_STUN_TARGETS {
                break;
            }
        }
    }
    if host_ports.is_empty() {
        return None;
    }

    let deadline = tokio::time::Instant::now() + gather_timeout;
    let mut targets: Vec<SocketAddrV4> = Vec::new();
    for (host, port) in &host_ports {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline
            .saturating_duration_since(now)
            .min(STUN_DNS_TIMEOUT);
        if let Ok(ip) = host.parse::<Ipv4Addr>() {
            let sa = SocketAddrV4::new(ip, *port);
            if !targets.contains(&sa) {
                targets.push(sa);
            }
            continue;
        }
        if let Ok(Ok(addrs)) =
            timeout(remaining, tokio::net::lookup_host((host.as_str(), *port))).await
        {
            for addr in addrs {
                if let SocketAddr::V4(v4) = addr
                    && !targets.contains(&v4)
                {
                    targets.push(v4);
                    if targets.len() >= MAX_STUN_TARGETS {
                        break;
                    }
                }
            }
        }
        if targets.len() >= MAX_STUN_TARGETS {
            break;
        }
    }
    if targets.is_empty() {
        return None;
    }

    let mut tx_id = [0u8; 12];
    if getrandom::fill(&mut tx_id).is_err() {
        return None;
    }
    let request = build_stun_binding_request(tx_id);

    let mut sent_any = false;
    for &target in &targets {
        if socket.send_to(&request, target).await.is_ok() {
            sent_any = true;
        }
    }
    if !sent_any {
        return None;
    }

    let mut retransmitted = false;
    let retransmit_at = tokio::time::Instant::now() + STUN_RETRANSMIT_DELAY;
    let mut buf = [0u8; 512];

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return None;
        }
        let next_wait = if !retransmitted && retransmit_at < deadline {
            retransmit_at.saturating_duration_since(now)
        } else {
            deadline.saturating_duration_since(now)
        };
        match timeout(next_wait, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, SocketAddr::V4(from_v4)))) => {
                if let Some(SocketAddr::V4(mapped)) =
                    parse_stun_binding_response(&buf[..len], &tx_id)
                    && !mapped.ip().is_unspecified()
                {
                    return Some((mapped, from_v4));
                }
            }
            Ok(Ok(_)) => continue,
            Ok(Err(_)) => return None,
            Err(_) => {
                if !retransmitted && tokio::time::Instant::now() < deadline {
                    retransmitted = true;
                    for &target in &targets {
                        let _ = socket.send_to(&request, target).await;
                    }
                } else {
                    return None;
                }
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WebRtcOfferFormat {
    pub codec: String,
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub hdr: bool,
}

impl WebRtcOfferFormat {
    pub fn from_format(format: Format) -> Self {
        let codec = match format.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        };
        Self {
            codec: codec.to_owned(),
            width: format.width,
            height: format.height,
            fps: format.frames_per_second,
            hdr: format.hdr,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WebRtcOfferResponse {
    pub sdp: String,
    pub format: WebRtcOfferFormat,
    pub can_control: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebRtcOfferError {
    pub status: u16,
    pub message: String,
}

impl WebRtcOfferError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST.as_u16(),
            message: message.into(),
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN.as_u16(),
            message: message.into(),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT.as_u16(),
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE.as_u16(),
            message: message.into(),
        }
    }
}

pub struct IncomingWebRtcOffer {
    pub peer_address: SocketAddr,
    pub request: WebRtcOfferRequest,
    pub reply: oneshot::Sender<std::result::Result<WebRtcOfferResponse, WebRtcOfferError>>,
}

#[derive(Serialize)]
struct HttpErrorBody<'a> {
    error: &'a str,
}

/// Optional read-only HTTP GET handler for `/api/debug/*` diagnostic endpoints.
pub type DebugHttpHandler = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// Optional authenticated HTTP POST handler for `/api/preview` desktop thumbnails.
pub type PreviewHttpHandler = Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;

#[derive(Deserialize)]
struct PreviewRequest {
    code: String,
}

#[derive(Serialize)]
struct PreviewRequestOut<'a> {
    code: &'a str,
}

/// Fetches a host desktop preview PNG from `quic_address` (`ip:(port+1)` `/api/preview`)
/// authenticated with `pairing_code`.
pub async fn fetch_host_preview_png(
    quic_address: SocketAddrV4,
    pairing_code: &str,
) -> Result<Vec<u8>> {
    let http_port = quic_address
        .port()
        .checked_add(1)
        .context("Host QUIC port has no HTTP port + 1 for preview.")?;
    let http_addr = SocketAddrV4::new(*quic_address.ip(), http_port);
    let payload = serde_json::to_vec(&PreviewRequestOut { code: pairing_code })
        .context("Could not serialize preview request.")?;
    timeout(HTTP_PREVIEW_TIMEOUT, async move {
        let stream = TcpStream::connect(http_addr)
            .await
            .with_context(|| format!("Could not connect to preview endpoint at {http_addr}."))?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .context("Preview HTTP handshake failed.")?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/preview")
            .header(hyper::header::HOST, http_addr.to_string())
            .header(CONTENT_TYPE, JSON_CONTENT_TYPE)
            .body(Full::new(Bytes::from(payload)))
            .context("Could not build preview HTTP request.")?;
        let resp = sender
            .send_request(req)
            .await
            .context("Preview HTTP request failed.")?;
        let status = resp.status();
        let body = Limited::new(resp.into_body(), HTTP_PREVIEW_RESPONSE_MAX_BYTES)
            .collect()
            .await
            .map_err(|_| anyhow::anyhow!("Preview response exceeded max allowed size."))?
            .to_bytes();
        ensure!(
            status == StatusCode::OK,
            "Preview endpoint returned HTTP {status}."
        );
        ensure!(
            !body.is_empty(),
            "Preview endpoint returned an empty image."
        );
        Ok(body.to_vec())
    })
    .await
    .context("Timed out fetching host desktop preview.")?
}

/// Lightweight HTTP/1.1 WebRTC signaling & static PWA server bound alongside QUIC on `ip:(port+1)`.
pub struct WebRtcHttpServer {
    address: SocketAddrV4,
    task: JoinHandle<()>,
}

impl WebRtcHttpServer {
    pub fn bind(
        address: SocketAddrV4,
        pairing_code: String,
        assets: &'static [WebRtcStaticAsset],
    ) -> Result<(Self, mpsc::Receiver<IncomingWebRtcOffer>)> {
        Self::bind_with_handlers(address, pairing_code, assets, None, None)
    }

    pub fn bind_with_debug(
        address: SocketAddrV4,
        pairing_code: String,
        assets: &'static [WebRtcStaticAsset],
        debug_handler: Option<DebugHttpHandler>,
    ) -> Result<(Self, mpsc::Receiver<IncomingWebRtcOffer>)> {
        Self::bind_with_handlers(address, pairing_code, assets, debug_handler, None)
    }

    pub fn bind_with_handlers(
        address: SocketAddrV4,
        pairing_code: String,
        assets: &'static [WebRtcStaticAsset],
        debug_handler: Option<DebugHttpHandler>,
        preview_handler: Option<PreviewHttpHandler>,
    ) -> Result<(Self, mpsc::Receiver<IncomingWebRtcOffer>)> {
        ensure!(
            network::is_allowed_ip(*address.ip()),
            "WebRTC HTTP signaling requires a private, shared VPN, link-local, or loopback IPv4 address."
        );
        let std_listener = std::net::TcpListener::bind(address)?;
        std_listener.set_nonblocking(true)?;
        let bound_addr = match std_listener.local_addr()? {
            SocketAddr::V4(addr) => addr,
            _ => bail!("Expected an IPv4 WebRTC HTTP listener."),
        };
        let listener = TcpListener::from_std(std_listener)?;
        let (offers_tx, offers_rx) = mpsc::channel::<IncomingWebRtcOffer>(16);
        let expected_code = Arc::new(pairing_code);

        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, peer_addr)) = listener.accept().await else {
                    break;
                };
                if !network::is_allowed_peer(peer_addr) {
                    continue;
                }
                let expected = expected_code.clone();
                let offers = offers_tx.clone();
                let debug_handler = debug_handler.clone();
                let preview_handler = preview_handler.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request| {
                        let expected = expected.clone();
                        let offers = offers.clone();
                        let debug_handler = debug_handler.clone();
                        let preview_handler = preview_handler.clone();
                        async move {
                            Ok::<_, Infallible>(
                                handle_http_request(
                                    request,
                                    peer_addr,
                                    &expected,
                                    &offers,
                                    assets,
                                    debug_handler.as_ref(),
                                    preview_handler.as_ref(),
                                )
                                .await,
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });

        Ok((
            Self {
                address: bound_addr,
                task,
            },
            offers_rx,
        ))
    }

    pub fn address(&self) -> SocketAddrV4 {
        self.address
    }
}

impl Drop for WebRtcHttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct NdjsonStreamBody {
    handler: DebugHttpHandler,
    target_path: &'static str,
    interval: tokio::time::Interval,
}

impl NdjsonStreamBody {
    fn new(handler: DebugHttpHandler, target_path: &'static str, interval_ms: u64) -> Self {
        let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self {
            handler,
            target_path,
            interval,
        }
    }
}

impl Body for NdjsonStreamBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        match self.interval.poll_tick(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(_) => {
                let Some(mut payload) = (self.handler)(self.target_path) else {
                    return Poll::Ready(None);
                };
                payload.push(b'\n');
                Poll::Ready(Some(Ok(Frame::data(Bytes::from(payload)))))
            }
        }
    }
}

fn parse_stream_interval_ms(query: Option<&str>) -> u64 {
    let parsed = query.and_then(|q| {
        q.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "interval_ms")
                .then(|| v.parse::<u64>().ok())
                .flatten()
        })
    });
    parsed
        .unwrap_or(DEFAULT_DEBUG_STREAM_INTERVAL_MS)
        .clamp(MIN_DEBUG_STREAM_INTERVAL_MS, MAX_DEBUG_STREAM_INTERVAL_MS)
}

fn boxed_response(response: Response<Full<Bytes>>) -> Response<BoxBody<Bytes, Infallible>> {
    response.map(|body| body.boxed())
}

async fn handle_http_request(
    request: Request<Incoming>,
    peer_address: SocketAddr,
    expected_code: &str,
    offers: &mpsc::Sender<IncomingWebRtcOffer>,
    assets: &'static [WebRtcStaticAsset],
    debug_handler: Option<&DebugHttpHandler>,
    preview_handler: Option<&PreviewHttpHandler>,
) -> Response<BoxBody<Bytes, Infallible>> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let query = parts.uri.query();
    let method = parts.method;

    if path == "/api/webrtc/offer" {
        return boxed_response(match method {
            Method::OPTIONS => cors_preflight_response(),
            Method::POST => handle_webrtc_offer(body, peer_address, expected_code, offers).await,
            _ => json_error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed."),
        });
    }

    if path == "/api/preview" {
        return boxed_response(match method {
            Method::OPTIONS => cors_preflight_response(),
            Method::POST => handle_preview_request(body, expected_code, preview_handler).await,
            _ => json_error_response(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed."),
        });
    }

    if method == Method::GET
        && let Some(handler) = debug_handler
    {
        let stream_target = match path {
            "/api/debug/stream" => Some("/api/debug/stats"),
            "/api/debug/viewer/stream" => Some("/api/debug/viewer"),
            _ => None,
        };
        if let Some(target_path) = stream_target
            && handler(target_path).is_some()
        {
            let interval_ms = parse_stream_interval_ms(query);
            let stream_body = NdjsonStreamBody::new(handler.clone(), target_path, interval_ms);
            let mut resp = Response::new(stream_body.boxed());
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(NDJSON_CONTENT_TYPE));
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert("x-accel-buffering", HeaderValue::from_static("no"));
            add_cors_headers(&mut resp);
            return resp;
        }
        if path.starts_with("/api/debug/")
            && let Some(payload) = handler(path)
        {
            let mut resp = Response::new(Full::new(Bytes::from(payload)).boxed());
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(JSON_CONTENT_TYPE));
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            add_cors_headers(&mut resp);
            return resp;
        }
    }

    if method == Method::GET || method == Method::HEAD {
        let lookup_path = if path == "/index.html" { "/" } else { path };
        if let Some(asset) = assets.iter().find(|a| a.path == lookup_path) {
            let payload = if method == Method::HEAD {
                Bytes::new()
            } else {
                Bytes::from_static(asset.body)
            };
            let mut resp = Response::new(Full::new(payload).boxed());
            *resp.status_mut() = StatusCode::OK;
            if let Ok(ct) = HeaderValue::from_str(asset.content_type) {
                resp.headers_mut().insert(CONTENT_TYPE, ct);
            }
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            return resp;
        }
    }

    boxed_response(json_error_response(StatusCode::NOT_FOUND, "Not found."))
}

async fn handle_preview_request(
    body: Incoming,
    expected_code: &str,
    preview_handler: Option<&PreviewHttpHandler>,
) -> Response<Full<Bytes>> {
    let bytes = match Limited::new(body, HTTP_PREVIEW_REQUEST_MAX_BYTES)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "Preview request body is too large or unreadable.",
            );
        }
    };
    let payload: PreviewRequest = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid JSON body: {error}"),
            );
        }
    };
    if !verify_pairing_code(expected_code, &payload.code) {
        return json_error_response(StatusCode::FORBIDDEN, "Invalid pairing code.");
    }
    let Some(handler) = preview_handler.cloned() else {
        return json_error_response(StatusCode::NOT_FOUND, "Preview endpoint unavailable.");
    };
    let captured = tokio::task::spawn_blocking(move || (handler)()).await;
    match captured {
        Ok(Some(png_bytes)) if !png_bytes.is_empty() => {
            let mut resp = Response::new(Full::new(Bytes::from(png_bytes)));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(PNG_CONTENT_TYPE));
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            add_cors_headers(&mut resp);
            resp
        }
        _ => json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Desktop preview is temporarily unavailable.",
        ),
    }
}

async fn handle_webrtc_offer(
    body: Incoming,
    peer_address: SocketAddr,
    expected_code: &str,
    offers: &mpsc::Sender<IncomingWebRtcOffer>,
) -> Response<Full<Bytes>> {
    let bytes = match Limited::new(body, HTTP_OFFER_MAX_BYTES).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "WebRTC offer request body is too large or unreadable.",
            );
        }
    };
    let payload: WebRtcOfferRequest = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid JSON body: {error}"),
            );
        }
    };
    if !verify_pairing_code(expected_code, &payload.code) {
        return json_error_response(StatusCode::FORBIDDEN, "Invalid pairing code.");
    }
    if payload.sdp.trim().is_empty() {
        return json_error_response(StatusCode::BAD_REQUEST, "Missing SDP offer.");
    }

    let (reply_tx, reply_rx) = oneshot::channel();
    if offers
        .send(IncomingWebRtcOffer {
            peer_address,
            request: payload,
            reply: reply_tx,
        })
        .await
        .is_err()
    {
        return json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Host is no longer accepting WebRTC sessions.",
        );
    }

    match timeout(HTTP_OFFER_TIMEOUT, reply_rx).await {
        Ok(Ok(Ok(answer))) => json_ok_response(&answer),
        Ok(Ok(Err(error))) => {
            let status =
                StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            json_error_response(status, &error.message)
        }
        Ok(Err(_)) => json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Host closed before answering the WebRTC offer.",
        ),
        Err(_) => json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Timed out waiting for host WebRTC answer.",
        ),
    }
}

fn cors_preflight_response() -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = StatusCode::NO_CONTENT;
    add_cors_headers(&mut response);
    response.headers_mut().insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST, OPTIONS"),
    );
    response.headers_mut().insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type"),
    );
    response
}

fn add_cors_headers<B>(response: &mut Response<B>) {
    response
        .headers_mut()
        .insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
}

fn json_ok_response<T: Serialize>(body: &T) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let mut response = Response::new(Full::new(Bytes::from(bytes)));
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(JSON_CONTENT_TYPE));
    add_cors_headers(&mut response);
    response
}

fn json_error_response(status: StatusCode, message: &str) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(&HttpErrorBody { error: message }).unwrap_or_default();
    let mut response = Response::new(Full::new(Bytes::from(bytes)));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(JSON_CONTENT_TYPE));
    add_cors_headers(&mut response);
    response
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr, SocketAddrV4},
        sync::Arc,
    };

    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper::{Method, Request, StatusCode, client::conn::http1, header::CONTENT_TYPE};
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpStream;

    use super::{
        DebugHttpHandler, PendingWebRtcPeer, WebRtcHttpServer, WebRtcOfferError, WebRtcOfferFormat,
        WebRtcOfferResponse, WebRtcStaticAsset, offer_supports_codec, verify_pairing_code,
    };
    use crate::{
        network::Pairing,
        session::StreamPreference,
        video::{Codec, Format},
    };

    const SAFARI_OFFER: &str = concat!(
        "v=0\r\n",
        "o=- 987654321098765 2 IN IP4 127.0.0.1\r\n",
        "s=-\r\n",
        "t=0 0\r\n",
        "a=group:BUNDLE 0 1\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=ice-ufrag:safaritest1\r\n",
        "a=ice-pwd:safaritestpassword1234567890\r\n",
        "a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n",
        "a=setup:actpass\r\n",
        "a=mid:0\r\n",
        "a=recvonly\r\n",
        "a=rtcp-mux\r\n",
        "a=rtpmap:96 H264/90000\r\n",
        "a=rtcp-fb:96 nack\r\n",
        "a=rtcp-fb:96 nack pli\r\n",
        "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n",
        "a=rtpmap:97 rtx/90000\r\n",
        "a=fmtp:97 apt=96\r\n",
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=ice-ufrag:safaritest1\r\n",
        "a=ice-pwd:safaritestpassword1234567890\r\n",
        "a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n",
        "a=setup:actpass\r\n",
        "a=mid:1\r\n",
        "a=sctp-port:5000\r\n",
    );

    static TEST_ASSETS: &[WebRtcStaticAsset] = &[WebRtcStaticAsset {
        path: "/",
        content_type: "text/html; charset=utf-8",
        body: b"<!doctype html><title>Remoters</title>",
    }];

    async fn send_http(
        addr: SocketAddrV4,
        method: Method,
        path: &str,
        body: &'static str,
    ) -> (StatusCode, hyper::HeaderMap, String) {
        let stream = TcpStream::connect(addr).await.unwrap();
        let (mut sender, conn) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("Host", addr.to_string());
        if !body.is_empty() {
            builder = builder.header(CONTENT_TYPE, "application/json");
        }
        let req = builder.body(Full::new(Bytes::from(body))).unwrap();
        let resp = sender.send_request(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&body_bytes).into_owned(),
        )
    }

    #[test]
    fn pairing_code_verification_matches_valid_and_rejects_wrong_codes() {
        let (p1, _, _) = Pairing::identity().unwrap();
        let (p2, _, _) = Pairing::identity().unwrap();
        let code1 = p1.code();
        let code2 = p2.code();
        assert!(verify_pairing_code(&code1, &code1));
        assert!(verify_pairing_code(&code1, &format!("  {code1}\n")));
        assert!(!verify_pairing_code(&code1, &code2));
        assert!(!verify_pairing_code(&code1, "not-a-valid-code"));
    }

    #[tokio::test]
    async fn pending_webrtc_peer_starts_and_returns_safari_h264_answer() {
        let pending = PendingWebRtcPeer::new(
            SAFARI_OFFER.to_owned(),
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 55555)),
            StreamPreference::default(),
        );
        assert!(pending.supports_codec(Codec::H264));
        assert!(!pending.supports_codec(Codec::Hevc));
        assert!(offer_supports_codec(SAFARI_OFFER, Codec::H264));

        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let (answer, session) = pending
            .start(Ipv4Addr::LOCALHOST, &[Ipv4Addr::LOCALHOST], format, false)
            .await
            .expect("start WebRtcHostSession");
        assert!(answer.contains("H264/90000"));
        assert!(answer.contains("webrtc-datachannel"));
        assert_eq!(
            session.peer_address(),
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 55555))
        );
        drop(session);
    }

    #[tokio::test]
    async fn webrtc_http_server_handles_cors_auth_offer_and_static_assets() {
        let (pairing, _, _) = Pairing::identity().unwrap();
        let code = pairing.code();
        let (server, mut rx) = WebRtcHttpServer::bind(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            code.clone(),
            TEST_ASSETS,
        )
        .expect("bind signaling server");
        let addr = server.address();

        // Static asset check
        let (status, headers, body) = send_http(addr, Method::GET, "/", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get(CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        assert!(body.contains("Remoters"));

        // CORS preflight
        let (status, headers, _) = send_http(addr, Method::OPTIONS, "/api/webrtc/offer", "").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");

        // Invalid pairing code -> 403
        let (status, _, body) = send_http(
            addr,
            Method::POST,
            "/api/webrtc/offer",
            r#"{"code":"wrong","sdp":"v=0"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains("Invalid pairing code"));

        // Valid pairing code -> forwarded to handler and answered
        let handler = tokio::spawn(async move {
            let incoming = rx.recv().await.expect("incoming offer");
            assert_eq!(incoming.request.width, Some(2656));
            assert_eq!(incoming.request.height, Some(1220));
            assert_eq!(incoming.request.max_fps, Some(60));
            let _ = incoming.reply.send(Ok(WebRtcOfferResponse {
                sdp: "v=0\r\nm=video 9 ...".to_owned(),
                format: WebRtcOfferFormat {
                    codec: "h264".to_owned(),
                    width: 2656,
                    height: 1220,
                    fps: 60,
                    hdr: false,
                },
                can_control: true,
            }));

            let conflict = rx.recv().await.expect("second offer");
            let _ = conflict
                .reply
                .send(Err(WebRtcOfferError::conflict("active AV1 stream")));
        });

        let valid_json = serde_json::json!({
            "code": code,
            "sdp": SAFARI_OFFER,
            "width": 2656,
            "height": 1220,
            "max_fps": 60,
            "codec": "auto",
            "bitrate_mbps": null,
            "address": "127.0.0.1:47821"
        })
        .to_string();
        let valid_static: &'static str = Box::leak(valid_json.into_boxed_str());
        let (status, headers, body) =
            send_http(addr, Method::POST, "/api/webrtc/offer", valid_static).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers.get("access-control-allow-origin").unwrap(), "*");
        let parsed: WebRtcOfferResponse = serde_json::from_str(&body).unwrap();
        assert!(parsed.can_control);
        assert_eq!(parsed.format.codec, "h264");
        assert_eq!(parsed.format.width, 2656);

        let (status, _, body) =
            send_http(addr, Method::POST, "/api/webrtc/offer", valid_static).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.contains("active AV1 stream"));

        handler.await.unwrap();
        drop(server);
    }

    #[tokio::test]
    async fn webrtc_http_server_serves_debug_endpoints_and_404s_unknown_paths() {
        let (pairing, _, _) = Pairing::identity().unwrap();
        let debug_handler: DebugHttpHandler = Arc::new(|path| match path {
            "/api/debug/stats" => Some(br#"{"active":false,"fps":0}"#.to_vec()),
            _ => None,
        });
        let (server, _rx) = WebRtcHttpServer::bind_with_debug(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            pairing.code(),
            TEST_ASSETS,
            Some(debug_handler),
        )
        .expect("bind signaling server with debug");
        let addr = server.address();

        let (status, headers, body) = send_http(addr, Method::GET, "/api/debug/stats", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers.get(CONTENT_TYPE).unwrap(), "application/json");
        assert_eq!(headers.get("cache-control").unwrap(), "no-store");
        assert_eq!(body, r#"{"active":false,"fps":0}"#);

        let (status, _, _) = send_http(addr, Method::GET, "/api/debug/unknown", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        drop(server);
    }

    #[tokio::test]
    async fn webrtc_http_server_streams_ndjson_over_persistent_connection() {
        let (pairing, _, _) = Pairing::identity().unwrap();
        let seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let seq_handler = seq.clone();
        let debug_handler: DebugHttpHandler = Arc::new(move |path| match path {
            "/api/debug/stats" => {
                let n = seq_handler.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Some(format!(r#"{{"seq":{n}}}"#).into_bytes())
            }
            _ => None,
        });
        let (server, _rx) = WebRtcHttpServer::bind_with_debug(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            pairing.code(),
            TEST_ASSETS,
            Some(debug_handler),
        )
        .expect("bind signaling server with debug stream");
        let addr = server.address();

        let stream = TcpStream::connect(addr).await.unwrap();
        let (mut sender, conn) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let req = Request::builder()
            .method(Method::GET)
            .uri("/api/debug/stream?interval_ms=50")
            .header("Host", addr.to_string())
            .body(Full::new(Bytes::new()))
            .unwrap();
        let mut resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(CONTENT_TYPE).unwrap(),
            "application/x-ndjson; charset=utf-8"
        );

        let mut received = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while received.lines().count() < 3 && tokio::time::Instant::now() < deadline {
            if let Ok(Some(Ok(frame))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), resp.frame()).await
                && let Ok(data) = frame.into_data()
            {
                received.push_str(&String::from_utf8_lossy(&data));
            }
        }
        let lines: Vec<&str> = received.lines().collect();
        assert!(lines.len() >= 3, "expected >=3 NDJSON lines, got {lines:?}");
        for line in &lines {
            let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(parsed["seq"].is_u64());
        }
        drop(resp);
        drop(sender);
        drop(server);
    }

    #[tokio::test]
    async fn webrtc_http_server_serves_authenticated_preview_png() {
        let (pairing, _, _) = Pairing::identity().unwrap();
        let (wrong_pairing, _, _) = Pairing::identity().unwrap();
        let sample_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
        let png_for_handler = sample_png.clone();
        let preview_handler: super::PreviewHttpHandler =
            Arc::new(move || Some(png_for_handler.clone()));
        let (server, _rx) = WebRtcHttpServer::bind_with_handlers(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            pairing.code(),
            TEST_ASSETS,
            None,
            Some(preview_handler),
        )
        .expect("bind signaling server with preview");
        let addr = server.address();

        let bad_body: &'static str =
            Box::leak(format!(r#"{{"code":"{}"}}"#, wrong_pairing.code()).into_boxed_str());
        let (status, _, _) = send_http(addr, Method::POST, "/api/preview", bad_body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let fake_quic_addr = SocketAddrV4::new(*addr.ip(), addr.port() - 1);
        let fetched = super::fetch_host_preview_png(fake_quic_addr, &pairing.code())
            .await
            .expect("authenticated preview fetch succeeds");
        assert_eq!(fetched, sample_png);
        drop(server);
    }

    #[test]
    fn webrtc_offer_request_and_pending_peer_honor_per_offer_view_only() {
        let default_req: super::WebRtcOfferRequest =
            serde_json::from_str(r#"{"code":"abc","sdp":"v=0"}"#).unwrap();
        assert!(!default_req.view_only);

        let restricted_req: super::WebRtcOfferRequest =
            serde_json::from_str(r#"{"code":"abc","sdp":"v=0","view_only":true}"#).unwrap();
        assert!(restricted_req.view_only);

        let peer = PendingWebRtcPeer::new(
            "v=0".into(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 12345)),
            StreamPreference::default(),
        );
        assert!(!peer.view_only());
        let restricted_peer = peer.with_view_only(true);
        assert!(restricted_peer.view_only());
    }

    #[test]
    fn stun_url_parser_accepts_udp_stun_and_rejects_turn_or_tcp() {
        assert_eq!(
            super::parse_stun_url("stun:stun.cloudflare.com:3478"),
            Some(("stun.cloudflare.com".to_owned(), 3478))
        );
        assert_eq!(
            super::parse_stun_url("stun:stun.example.com"),
            Some(("stun.example.com".to_owned(), 3478))
        );
        assert_eq!(
            super::parse_stun_url("STUN://127.0.0.1:19302?transport=udp"),
            Some(("127.0.0.1".to_owned(), 19302))
        );
        assert_eq!(
            super::parse_stun_url("stun:[::1]:3478"),
            Some(("::1".to_owned(), 3478))
        );
        assert_eq!(
            super::parse_stun_url("stun:stun.example.com:3478?transport=tcp"),
            None
        );
        assert_eq!(
            super::parse_stun_url("turn:turn.cloudflare.com:3478?transport=udp"),
            None
        );
        assert_eq!(
            super::parse_stun_url("turns:turn.cloudflare.com:5349?transport=tcp"),
            None
        );
        assert_eq!(super::parse_stun_url("stun:host:0"), None);
        assert_eq!(super::parse_stun_url("stun:"), None);
    }

    #[test]
    fn stun_rfc5389_request_and_xor_mapped_response_roundtrip() {
        let tx_id: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let req = super::build_stun_binding_request(tx_id);
        assert_eq!(req.len(), 20);
        assert_eq!(&req[0..2], &[0x00, 0x01]); // Binding Request
        assert_eq!(&req[2..4], &[0x00, 0x00]); // Length = 0
        assert_eq!(&req[4..8], &[0x21, 0x12, 0xA4, 0x42]); // Magic Cookie
        assert_eq!(&req[8..20], &tx_id);

        // Build Binding Success Response with a SOFTWARE attribute (odd length to test padding)
        // followed by XOR-MAPPED-ADDRESS for 203.0.113.42:54321.
        let expected_ip = Ipv4Addr::new(203, 0, 113, 42);
        let expected_port: u16 = 54321;
        let xport = expected_port ^ 0x2112;
        let xip = u32::from(expected_ip) ^ 0x2112_A442;

        let mut attrs = Vec::new();
        // SOFTWARE (0x8022), len 5 ("hello"), padded to 8
        attrs.extend_from_slice(&0x8022u16.to_be_bytes());
        attrs.extend_from_slice(&5u16.to_be_bytes());
        attrs.extend_from_slice(b"hello\0\0\0");
        // XOR-MAPPED-ADDRESS (0x0020), len 8
        attrs.extend_from_slice(&0x0020u16.to_be_bytes());
        attrs.extend_from_slice(&8u16.to_be_bytes());
        attrs.push(0x00);
        attrs.push(0x01); // IPv4
        attrs.extend_from_slice(&xport.to_be_bytes());
        attrs.extend_from_slice(&xip.to_be_bytes());

        let mut resp = Vec::with_capacity(20 + attrs.len());
        resp.extend_from_slice(&0x0101u16.to_be_bytes());
        resp.extend_from_slice(&(attrs.len() as u16).to_be_bytes());
        resp.extend_from_slice(&[0x21, 0x12, 0xA4, 0x42]);
        resp.extend_from_slice(&tx_id);
        resp.extend_from_slice(&attrs);

        assert_eq!(
            super::parse_stun_binding_response(&resp, &tx_id),
            Some(SocketAddr::V4(SocketAddrV4::new(
                expected_ip,
                expected_port
            )))
        );

        // Wrong transaction ID must be rejected.
        let wrong_tx = [0xFFu8; 12];
        assert_eq!(super::parse_stun_binding_response(&resp, &wrong_tx), None);

        // Fallback MAPPED-ADDRESS (0x0001) without XOR-MAPPED-ADDRESS also parses cleanly.
        let mut mapped_resp = Vec::with_capacity(32);
        mapped_resp.extend_from_slice(&0x0101u16.to_be_bytes());
        mapped_resp.extend_from_slice(&12u16.to_be_bytes());
        mapped_resp.extend_from_slice(&[0x21, 0x12, 0xA4, 0x42]);
        mapped_resp.extend_from_slice(&tx_id);
        mapped_resp.extend_from_slice(&0x0001u16.to_be_bytes());
        mapped_resp.extend_from_slice(&8u16.to_be_bytes());
        mapped_resp.push(0x00);
        mapped_resp.push(0x01);
        mapped_resp.extend_from_slice(&expected_port.to_be_bytes());
        mapped_resp.extend_from_slice(&expected_ip.octets());
        assert_eq!(
            super::parse_stun_binding_response(&mapped_resp, &tx_id),
            Some(SocketAddr::V4(SocketAddrV4::new(
                expected_ip,
                expected_port
            )))
        );
    }

    #[tokio::test]
    async fn pending_webrtc_peer_gathers_stun_srflx_candidate_into_answer_sdp() {
        // Bind a mock local RFC 5389 STUN server on loopback that replies with synthetic public IP.
        let stun_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let stun_addr = stun_sock.local_addr().unwrap();
        let synthetic_public_ip = Ipv4Addr::new(198, 51, 100, 77);
        let synthetic_public_port: u16 = 49152;

        let stun_task = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let (len, from) = stun_sock.recv_from(&mut buf).await.unwrap();
            assert_eq!(len, 20);
            assert_eq!(&buf[0..2], &[0x00, 0x01]);
            assert_eq!(&buf[4..8], &[0x21, 0x12, 0xA4, 0x42]);
            let tx_id = &buf[8..20];

            let xport = synthetic_public_port ^ 0x2112;
            let xip = u32::from(synthetic_public_ip) ^ 0x2112_A442;
            let mut resp = Vec::with_capacity(32);
            resp.extend_from_slice(&0x0101u16.to_be_bytes());
            resp.extend_from_slice(&12u16.to_be_bytes());
            resp.extend_from_slice(&[0x21, 0x12, 0xA4, 0x42]);
            resp.extend_from_slice(tx_id);
            resp.extend_from_slice(&0x0020u16.to_be_bytes());
            resp.extend_from_slice(&8u16.to_be_bytes());
            resp.push(0x00);
            resp.push(0x01);
            resp.extend_from_slice(&xport.to_be_bytes());
            resp.extend_from_slice(&xip.to_be_bytes());
            stun_sock.send_to(&resp, from).await.unwrap();
        });

        let ice_servers = vec![crate::account::IceServerConfig {
            urls: vec![format!("stun:{stun_addr}")],
            username: None,
            credential: None,
        }];
        let pending = PendingWebRtcPeer::new(
            SAFARI_OFFER.to_owned(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 54321)),
            StreamPreference::default(),
        )
        .with_ice_servers(ice_servers)
        .with_allow_public_peers(true);

        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let (answer_sdp, session) = pending
            .start(Ipv4Addr::LOCALHOST, &[Ipv4Addr::LOCALHOST], format, false)
            .await
            .expect("start WebRtcHostSession with STUN srflx");
        stun_task.await.unwrap();

        assert!(
            answer_sdp.contains("198.51.100.77 49152 typ srflx"),
            "expected answer SDP to contain gathered srflx candidate, got:\n{answer_sdp}"
        );
        assert!(
            answer_sdp.contains("typ host"),
            "expected answer SDP to keep local host candidate alongside srflx"
        );
        drop(session);
    }

    #[test]
    fn webrtc_publish_events_coalesce_moves_around_clicks_and_keys() {
        use super::{
            DesktopInput, MoveCoalescingBuffer, Point, PublishEvent, drain_ready_publish_events,
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        let mut coalesced = MoveCoalescingBuffer::new();
        for i in 1..=10u16 {
            tx.try_send(PublishEvent::Input(DesktopInput::Move(Point {
                x: i,
                y: i,
            })))
            .unwrap();
        }
        let click = DesktopInput::Button {
            at: Point { x: 10, y: 10 },
            button: crate::Button::Left,
            down: true,
        };
        tx.try_send(PublishEvent::Input(click)).unwrap();
        for i in 20..=30u16 {
            tx.try_send(PublishEvent::Input(DesktopInput::Move(Point {
                x: i,
                y: i,
            })))
            .unwrap();
        }
        let key = DesktopInput::Key {
            code: 32,
            down: true,
        };
        tx.try_send(PublishEvent::Input(key)).unwrap();

        let mut drained = Vec::new();
        while let Some(ev) = drain_ready_publish_events(&mut rx, &mut coalesced) {
            if let PublishEvent::Input(input) = ev {
                drained.push(input);
            }
        }
        assert_eq!(
            drained,
            vec![
                DesktopInput::Move(Point { x: 10, y: 10 }),
                click,
                DesktopInput::Move(Point { x: 30, y: 30 }),
                key,
            ]
        );
    }
}
