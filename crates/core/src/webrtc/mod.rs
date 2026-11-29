//! Drives str0m's ICE, DTLS, RTP, RTCP, and data channel state.
mod file_transfer;
mod video;

use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol as SockProtocol, SockAddr, Socket, Type};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    change::{SdpAnswer, SdpOffer, SdpPendingOffer},
    channel::ChannelId,
    format::Codec as RtcCodec,
    media::{Direction, MediaKind, MediaTime, Mid},
    net::{Protocol, Receive},
};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{sleep_until, timeout},
};

use crate::{
    Input as DesktopInput,
    network::{is_allowed_ip, is_allowed_peer, local_route, local_route_any},
    protocol,
    session::{AudioFrame, MAX_CLIPBOARD_TEXT_BYTES, ReceivedFile},
    video::{AccessUnit, Codec, Format, ReceivedFrame},
};
pub use file_transfer::MAX_WEB_FILE_BYTES;
pub(crate) use file_transfer::default_web_receive_dir;
use file_transfer::{OutgoingFileAck, WebFileReceiver};
use video::VideoOutput;

pub(crate) const CONTROL: &str = "remoters-control";
pub(crate) const AUDIO: &str = "remoters-audio";
const RTP_CLOCK: u64 = 90_000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(7);
const BROWSER_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DRAIN_TIME: Duration = Duration::from_millis(400);
pub(crate) const AUDIO_QUEUE_CAPACITY: usize = 4;
const MAX_AUDIO_BUFFERED_BYTES: usize = 32 * 1024;
const MIN_BITRATE_MBPS: u16 = 5;
const MAX_BITRATE_MBPS: u16 = 150;
const UDP_SOCKET_BUFFER_SIZES: [usize; 3] = [4 * 1024 * 1024, 2 * 1024 * 1024, 1 * 1024 * 1024];
const WEBRTC_VIDEO_SEND_BUFFER: usize = 2048;
const RTP_BURST_PACING_PACKETS: usize = 10;
const RTP_BURST_PACING_DELAY: Duration = Duration::from_micros(250);
const STUN_GATHER_TIMEOUT: Duration = Duration::from_millis(1200);

pub(crate) struct Peer {
    rtc: Rtc,
    socket: UdpSocket,
    candidates: Vec<Ipv4Addr>,
    allow_public_peers: bool,
}

impl Peer {
    pub(crate) async fn bind(ip: Ipv4Addr, codec: Option<Codec>) -> Result<Self> {
        Self::bind_with_candidates(ip, &[ip], codec).await
    }

    pub(crate) async fn bind_with_candidates(
        bind_ip: Ipv4Addr,
        candidates: &[Ipv4Addr],
        codec: Option<Codec>,
    ) -> Result<Self> {
        Self::bind_with_options(bind_ip, candidates, codec, &[], false).await
    }

    pub(crate) async fn bind_with_options(
        bind_ip: Ipv4Addr,
        candidates: &[Ipv4Addr],
        codec: Option<Codec>,
        stun_urls: &[String],
        allow_public_peers: bool,
    ) -> Result<Self> {
        let mut cand_ips = Vec::new();
        if !bind_ip.is_unspecified() && is_allowed_ip(bind_ip) {
            cand_ips.push(bind_ip);
        }
        for &ip in candidates {
            if !ip.is_unspecified() && is_allowed_ip(ip) && !cand_ips.contains(&ip) {
                cand_ips.push(ip);
            }
        }
        if cand_ips.is_empty() {
            cand_ips.push(Ipv4Addr::LOCALHOST);
        }

        let socket_bind_ip =
            if (allow_public_peers || !stun_urls.is_empty()) && !bind_ip.is_loopback() {
                Ipv4Addr::UNSPECIFIED
            } else if !bind_ip.is_unspecified() && cand_ips.len() == 1 && cand_ips[0] == bind_ip {
                bind_ip
            } else {
                Ipv4Addr::UNSPECIFIED
            };
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(SockProtocol::UDP))?;
        for size in UDP_SOCKET_BUFFER_SIZES {
            if sock.set_send_buffer_size(size).is_ok() {
                break;
            }
        }
        for size in UDP_SOCKET_BUFFER_SIZES {
            if sock.set_recv_buffer_size(size).is_ok() {
                break;
            }
        }
        sock.bind(&SockAddr::from(SocketAddr::V4(SocketAddrV4::new(
            socket_bind_ip,
            0,
        ))))?;
        sock.set_nonblocking(true)?;
        let std_socket: std::net::UdpSocket = sock.into();
        let socket = UdpSocket::from_std(std_socket)?;
        let port = socket.local_addr()?.port();

        let mut config = Rtc::builder()
            .clear_codecs()
            .enable_h265(codec != Some(Codec::H264))
            .set_send_buffer_video(WEBRTC_VIDEO_SEND_BUFFER)
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()));
        if codec != Some(Codec::Hevc) {
            // Enable standard H.264 profiles (Baseline 42001f, Constrained Baseline 42e01f,
            // Main 4d001f, High 64001f; both packetization-mode 0 & 1) for Safari/browsers.
            config.codec_config().enable_h264(true);
            // Constrained High (640c1f) offered by iOS & macOS Safari hardware H.264.
            config
                .codec_config()
                .add_h264(116.into(), Some(117.into()), true, 0x640c1f);
            config
                .codec_config()
                .add_h264(112.into(), Some(113.into()), false, 0x640c1f);
            // Constrained Baseline Level 5.2 (42e034) for native Remoters WebRTC peers.
            config
                .codec_config()
                .add_h264(110.into(), Some(111.into()), true, 0x42e034);
        }

        let mut rtc = config.build(Instant::now());
        for &cand_ip in &cand_ips {
            let addr = SocketAddr::V4(SocketAddrV4::new(cand_ip, port));
            rtc.add_local_candidate(Candidate::host(addr, "udp")?)
                .with_context(|| format!("Could not add the local WebRTC candidate {addr}."))?;
        }

        if !stun_urls.is_empty()
            && let Some((srflx_addr, stun_server_addr)) =
                crate::session::webrtc::gather_stun_srflx_on_socket(
                    &socket,
                    stun_urls,
                    STUN_GATHER_TIMEOUT,
                )
                .await
        {
            let base_ip = local_route_any(stun_server_addr)
                .ok()
                .filter(|ip| !ip.is_unspecified())
                .or_else(|| cand_ips.first().copied())
                .unwrap_or(Ipv4Addr::LOCALHOST);
            let base_addr = SocketAddr::V4(SocketAddrV4::new(base_ip, port));
            if !cand_ips.contains(&base_ip) {
                cand_ips.push(base_ip);
                if let Ok(host_cand) = Candidate::host(base_addr, "udp") {
                    rtc.add_local_candidate(host_cand);
                }
            }
            let srflx_sock = SocketAddr::V4(srflx_addr);
            if srflx_sock != base_addr
                && let Ok(srflx_cand) = Candidate::server_reflexive(srflx_sock, base_addr, "udp")
            {
                rtc.add_local_candidate(srflx_cand);
            }
        }

        Ok(Self {
            rtc,
            socket,
            candidates: cand_ips,
            allow_public_peers,
        })
    }

    pub(crate) fn accept_offer(&mut self, offer: &str) -> Result<String> {
        let offer = SdpOffer::from_sdp_string(offer)?;
        Ok(self.rtc.sdp_api().accept_offer(offer)?.to_sdp_string())
    }

    pub(crate) fn video_offer(&mut self) -> Result<(String, SdpPendingOffer)> {
        let mut change = self.rtc.sdp_api();
        change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        change.add_channel(CONTROL.into());
        let (offer, pending) = change
            .apply()
            .context("Could not create a session offer.")?;
        Ok((offer.to_sdp_string(), pending))
    }

    pub(crate) fn accept_answer(&mut self, pending: SdpPendingOffer, answer: &str) -> Result<()> {
        self.rtc
            .sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(answer)?)?;
        Ok(())
    }

    pub(crate) async fn publish(
        self,
        format: Format,
        requests: mpsc::Sender<()>,
        events: mpsc::Sender<PublishEvent>,
        can_control: bool,
    ) -> Result<Connection> {
        let connected_flag = Arc::new(AtomicBool::new(false));
        let role = Role::Publish {
            format,
            mid: None,
            requests,
            events,
            can_control,
            wall_clock_rtp: None,
            file_receiver: WebFileReceiver::new(can_control, None),
        };
        start(
            self.rtc,
            self.socket,
            self.candidates,
            self.allow_public_peers,
            role,
            None,
            connected_flag,
        )
        .await
    }

    /// Starts publishing immediately in the background without blocking on ICE/DTLS/DataChannel,
    /// so HTTP signaling can return the SDP answer before the browser finishes connecting.
    pub(crate) fn publish_async(
        self,
        format: Format,
        requests: mpsc::Sender<()>,
        events: mpsc::Sender<PublishEvent>,
        audio_rx: mpsc::Receiver<AudioFrame>,
        can_control: bool,
        receive_dir: Option<PathBuf>,
    ) -> BackgroundConnection {
        let (control, commands) = mpsc::channel(2);
        let connected_flag = Arc::new(AtomicBool::new(false));
        let role = Role::Publish {
            format,
            mid: None,
            requests,
            events,
            can_control,
            wall_clock_rtp: Some(WallClockRtp::new()),
            file_receiver: WebFileReceiver::new(can_control, receive_dir),
        };
        let worker = tokio::spawn(run(
            self.rtc,
            self.socket,
            self.candidates,
            self.allow_public_peers,
            role,
            commands,
            Some(audio_rx),
            None,
            connected_flag.clone(),
            Some(Instant::now() + BROWSER_CONNECT_TIMEOUT),
        ));
        BackgroundConnection {
            control,
            worker,
            connected: connected_flag,
        }
    }

    pub(crate) async fn subscribe(self, frames: mpsc::Sender<ReceivedFrame>) -> Result<Connection> {
        let connected_flag = Arc::new(AtomicBool::new(false));
        start(
            self.rtc,
            self.socket,
            self.candidates,
            self.allow_public_peers,
            Role::Subscribe(VideoOutput::new(frames)),
            None,
            connected_flag,
        )
        .await
    }
}

pub(crate) struct Connection {
    pub(crate) control: mpsc::Sender<Command>,
    pub(crate) worker: JoinHandle<Result<()>>,
    pub(crate) can_control: bool,
}

pub(crate) struct BackgroundConnection {
    pub(crate) control: mpsc::Sender<Command>,
    pub(crate) worker: JoinHandle<Result<()>>,
    pub(crate) connected: Arc<AtomicBool>,
}

pub(crate) enum Command {
    Frame(AccessUnit),
    Input(DesktopInput),
    ClipboardText(String),
    Finish,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PublishEvent {
    Input(DesktopInput),
    Bitrate(Option<u16>),
    Clipboard(String),
    FileReceived(ReceivedFile),
}

struct WallClockRtp {
    origin: Option<Instant>,
    last_clock: u64,
}

impl WallClockRtp {
    fn new() -> Self {
        Self {
            origin: None,
            last_clock: 0,
        }
    }

    fn next_90khz(&mut self, now: Instant, host_latency_us: u64) -> u64 {
        let capture_time = now
            .checked_sub(Duration::from_micros(host_latency_us))
            .unwrap_or(now);
        let Some(origin) = self.origin else {
            self.origin = Some(capture_time);
            self.last_clock = 0;
            return 0;
        };
        let elapsed_ns = capture_time.saturating_duration_since(origin).as_nanos();
        let elapsed_90khz =
            u64::try_from((elapsed_ns * 90_000) / 1_000_000_000).unwrap_or(u64::MAX);
        let clock = elapsed_90khz.max(self.last_clock.saturating_add(1));
        self.last_clock = clock;
        clock
    }
}

enum Role {
    Publish {
        format: Format,
        mid: Option<Mid>,
        requests: mpsc::Sender<()>,
        events: mpsc::Sender<PublishEvent>,
        can_control: bool,
        wall_clock_rtp: Option<WallClockRtp>,
        file_receiver: WebFileReceiver,
    },
    Subscribe(VideoOutput),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WebControlMessage {
    Keyframe,
    Bitrate {
        #[serde(default)]
        mbps: Option<u16>,
    },
    Clipboard {
        text: String,
    },
    FileStart {
        id: String,
        name: String,
        size: u64,
    },
    FileChunk {
        id: String,
        data: String,
    },
    FileEnd {
        id: String,
    },
    FileCancel {
        id: String,
    },
}

#[derive(Serialize)]
struct OutgoingClipboardMessage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

/// Returns true if the SDP's active `m=video` section advertises `codec`.
pub(crate) fn sdp_supports_codec(sdp: &str, codec: Codec) -> bool {
    let needle = match codec {
        Codec::H264 => "h264/90000",
        Codec::Hevc => "h265/90000",
        Codec::Av1 => return false,
    };
    let mut in_video = false;
    let mut active_pts: Vec<&str> = Vec::new();
    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("m=") {
            in_video = false;
            active_pts.clear();
            if let Some(video_rest) = rest.strip_prefix("video ") {
                let mut parts = video_rest.split_whitespace();
                let port = parts.next().unwrap_or("0");
                let _proto = parts.next();
                if port != "0" {
                    in_video = true;
                    active_pts.extend(parts);
                }
            }
            continue;
        }
        if !in_video {
            continue;
        }
        if let Some(rtpmap) = line.strip_prefix("a=rtpmap:")
            && let Some((pt, spec)) = rtpmap.split_once(' ')
            && active_pts.contains(&pt)
            && spec.trim().to_ascii_lowercase().starts_with(needle)
        {
            return true;
        }
    }
    false
}

/// Returns the first negotiated video codec in an SDP answer's active `m=video` section.
pub(crate) fn sdp_negotiated_video_codec(sdp: &str) -> Option<Codec> {
    let mut in_video = false;
    let mut active_pts: Vec<&str> = Vec::new();
    let mut rtpmaps: Vec<(&str, Codec)> = Vec::new();
    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("m=") {
            if in_video {
                break;
            }
            if let Some(video_rest) = rest.strip_prefix("video ") {
                let mut parts = video_rest.split_whitespace();
                let port = parts.next().unwrap_or("0");
                let _proto = parts.next();
                if port != "0" {
                    in_video = true;
                    active_pts.extend(parts);
                }
            }
            continue;
        }
        if !in_video {
            continue;
        }
        if let Some(rtpmap) = line.strip_prefix("a=rtpmap:")
            && let Some((pt, spec)) = rtpmap.split_once(' ')
        {
            let lower = spec.trim().to_ascii_lowercase();
            if lower.starts_with("h264/90000") {
                rtpmaps.push((pt, Codec::H264));
            } else if lower.starts_with("h265/90000") {
                rtpmaps.push((pt, Codec::Hevc));
            }
        }
    }
    for pt in active_pts {
        if let Some((_, codec)) = rtpmaps.iter().find(|(p, _)| *p == pt) {
            return Some(*codec);
        }
    }
    None
}

/// Encodes a PCM audio frame for the `"remoters-audio"` DataChannel:
/// 6-byte little-endian header `[sample_rate: u32, channels: u16]` followed by
/// interleaved `i16` little-endian PCM samples.
pub(crate) fn encode_webrtc_audio(frame: &AudioFrame) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + frame.pcm.len() * 2);
    out.extend_from_slice(&frame.sample_rate.to_le_bytes());
    out.extend_from_slice(&u16::from(frame.channels).to_le_bytes());
    for &sample in &frame.pcm {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

async fn start(
    rtc: Rtc,
    socket: UdpSocket,
    candidates: Vec<Ipv4Addr>,
    allow_public_peers: bool,
    role: Role,
    audio_rx: Option<mpsc::Receiver<AudioFrame>>,
    connected_flag: Arc<AtomicBool>,
) -> Result<Connection> {
    let (control, commands) = mpsc::channel(2);
    let (connected, ready) = oneshot::channel();
    let worker = tokio::spawn(run(
        rtc,
        socket,
        candidates,
        allow_public_peers,
        role,
        commands,
        audio_rx,
        Some(connected),
        connected_flag,
        None,
    ));
    match timeout(CONNECT_TIMEOUT, ready).await {
        Ok(Ok(can_control)) => Ok(Connection {
            control,
            worker,
            can_control,
        }),
        Ok(Err(_)) => {
            worker.await??;
            bail!("WebRTC closed before connecting.");
        }
        Err(error) => {
            worker.abort();
            Err(error.into())
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    mut rtc: Rtc,
    socket: UdpSocket,
    candidates: Vec<Ipv4Addr>,
    allow_public_peers: bool,
    mut role: Role,
    mut commands: mpsc::Receiver<Command>,
    mut audio_rx: Option<mpsc::Receiver<AudioFrame>>,
    mut ready: Option<oneshot::Sender<bool>>,
    connected_flag: Arc<AtomicBool>,
    mut connect_deadline: Option<Instant>,
) -> Result<()> {
    let local = socket.local_addr()?;
    let mut cached_dest: Option<(SocketAddr, SocketAddr)> = None;
    let mut control = None;
    let mut audio = None;
    let mut closing = false;
    let mut drain = None::<Instant>;
    let mut packet = [0; 2048];
    loop {
        let mut burst_packets = 0usize;
        let deadline = loop {
            match rtc.poll_output()? {
                Output::Transmit(tx) => {
                    if allow_public_peers || is_allowed_peer(tx.destination) {
                        // UDP/ICE transmits to unreachable peer candidates are best-effort.
                        let _ = socket.send_to(tx.contents.as_ref(), tx.destination).await;
                        burst_packets += 1;
                        if burst_packets % RTP_BURST_PACING_PACKETS == 0 {
                            tokio::time::sleep(RTP_BURST_PACING_DELAY).await;
                        }
                    }
                }
                Output::Event(Event::Connected) => {
                    connected_flag.store(true, Ordering::Release);
                    connect_deadline = None;
                    if let Role::Publish { requests, .. } = &role {
                        let _ = requests.try_send(());
                    }
                }
                Output::Event(Event::IceConnectionStateChange(
                    IceConnectionState::Disconnected,
                )) => {
                    return Ok(());
                }
                Output::Event(Event::Closed) => closing = true,
                Output::Event(Event::ChannelOpen(id, label))
                    if label == CONTROL && control.is_none() =>
                {
                    control = Some(id);
                    if let Role::Publish {
                        can_control,
                        requests,
                        ..
                    } = &role
                    {
                        send_control(&mut rtc, id, &[protocol::READY, u8::from(*can_control)])?;
                        if let Some(ready) = ready.take() {
                            let _ = ready.send(*can_control);
                        }
                        let _ = requests.try_send(());
                    }
                }
                Output::Event(Event::ChannelOpen(id, label))
                    if label == AUDIO && audio.is_none() =>
                {
                    audio = Some(id);
                }
                Output::Event(Event::ChannelClose(id)) => {
                    if Some(id) == control {
                        control = None;
                        if let Role::Publish { file_receiver, .. } = &mut role {
                            file_receiver.abort_all();
                        }
                    }
                    if Some(id) == audio {
                        audio = None;
                    }
                }
                Output::Event(Event::ChannelData(message)) if Some(message.id) == control => {
                    if message.binary {
                        match (&role, message.data.as_slice()) {
                            (Role::Subscribe(_), [protocol::READY, allowed @ 0..=1]) => {
                                if let Some(ready) = ready.take() {
                                    let _ = ready.send(*allowed == 1);
                                }
                            }
                            (Role::Publish { .. }, [protocol::DISCONNECT]) => {
                                rtc.close()?;
                                closing = true;
                            }
                            (
                                Role::Publish {
                                    can_control: true,
                                    events,
                                    ..
                                },
                                bytes,
                            ) => {
                                let event = DesktopInput::parse(bytes)?;
                                if let Err(error) = events.try_send(PublishEvent::Input(event)) {
                                    ensure!(
                                        matches!(
                                            error,
                                            mpsc::error::TrySendError::Full(PublishEvent::Input(
                                                DesktopInput::Move(_)
                                            ))
                                        ),
                                        "The host input queue stopped accepting control events."
                                    );
                                }
                            }
                            _ => {}
                        }
                    } else if let Role::Publish {
                        can_control,
                        requests,
                        events,
                        file_receiver,
                        ..
                    } = &mut role
                        && let Some(ack) = handle_text_control(
                            *can_control,
                            requests,
                            events,
                            file_receiver,
                            &message.data,
                        )
                        && let Some(mut channel) = rtc.channel(message.id)
                        && let Ok(payload) = serde_json::to_vec(&ack)
                    {
                        let _ = channel.write(false, &payload);
                    }
                }
                Output::Event(event) => handle_event(&mut role, event)?,
                Output::Timeout(when) => break when,
            }
        };

        if closing {
            return Ok(());
        }
        let now = Instant::now();
        if connect_deadline.is_some_and(|end| end <= now) && !rtc.is_connected() {
            let _ = rtc.close();
            bail!("WebRTC peer did not complete ICE/DTLS before timeout.");
        }
        let deadline = match &mut role {
            Role::Subscribe(output) => output
                .flush_due(now)
                .map_or(deadline, |end| end.min(deadline)),
            Role::Publish { .. } => deadline,
        };
        if drain.is_some_and(|end| end <= now) {
            rtc.close()?;
            closing = true;
            continue;
        }
        if let Role::Subscribe(output) = &mut role
            && output.request_keyframe(&mut rtc, now)
        {
            continue;
        }
        let deadline = drain.map_or(deadline, |end| end.min(deadline));
        let deadline = connect_deadline.map_or(deadline, |end| end.min(deadline));
        tokio::select! {
            result = socket.recv_from(&mut packet) => {
                let (len, remote) = result?;
                if allow_public_peers || is_allowed_peer(remote) {
                    let destination = resolve_receive_destination(
                        local,
                        remote,
                        &candidates,
                        allow_public_peers,
                        &mut cached_dest,
                    );
                    if let Ok(receive) =
                        Receive::new(Protocol::Udp, remote, destination, &packet[..len])
                    {
                        rtc.handle_input(Input::Receive(Instant::now(), receive))?;
                    }
                }
            }
            audio_frame = recv_optional_audio(&mut audio_rx), if drain.is_none() => {
                match audio_frame {
                    Some(frame) => {
                        if rtc.is_connected()
                            && let Some(id) = audio
                            && let Some(mut channel) = rtc.channel(id)
                            && channel.buffered_amount() <= MAX_AUDIO_BUFFERED_BYTES
                        {
                            let encoded = encode_webrtc_audio(&frame);
                            let _ = channel.write(true, &encoded);
                        }
                    }
                    None => audio_rx = None,
                }
            }
            command = commands.recv(), if drain.is_none() => {
                match command {
                    Some(Command::Frame(unit)) => write_frame(&mut rtc, &mut role, unit)?,
                    Some(Command::Input(event)) => {
                        send_control(
                            &mut rtc,
                            control.context("The control channel is not open.")?,
                            &event.encode(),
                        )?;
                    }
                    Some(Command::ClipboardText(text)) => {
                        if let Some(id) = control
                            && let Some(mut channel) = rtc.channel(id)
                            && let Ok(payload) = serde_json::to_vec(&OutgoingClipboardMessage {
                                kind: "clipboard",
                                text: &text,
                            })
                        {
                            let _ = channel.write(false, &payload);
                        }
                    }
                    Some(Command::Finish) | None if matches!(role, Role::Subscribe(_)) => {
                        if let Some(id) = control {
                            send_control(&mut rtc, id, &[protocol::DISCONNECT])?;
                        }
                        drain = Some(Instant::now() + DRAIN_TIME);
                    }
                    Some(Command::Finish) => drain = Some(Instant::now() + DRAIN_TIME),
                    None => {
                        rtc.close()?;
                        closing = true;
                    }
                }
            }
            _ = sleep_until(deadline.into()) => {
                rtc.handle_input(Input::Timeout(Instant::now()))?;
            }
        }
    }
}

async fn recv_optional_audio(rx: &mut Option<mpsc::Receiver<AudioFrame>>) -> Option<AudioFrame> {
    match rx.as_mut() {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

fn resolve_receive_destination(
    local: SocketAddr,
    remote: SocketAddr,
    candidates: &[Ipv4Addr],
    allow_public_peers: bool,
    cached: &mut Option<(SocketAddr, SocketAddr)>,
) -> SocketAddr {
    if !local.ip().is_unspecified() {
        return local;
    }
    if let Some((cached_remote, cached_dest)) = *cached
        && cached_remote == remote
    {
        return cached_dest;
    }
    let dest_ip = match remote {
        SocketAddr::V4(remote_v4) => {
            let routed = if allow_public_peers {
                local_route_any(remote_v4)
            } else {
                local_route(remote_v4)
            };
            routed
                .ok()
                .filter(|ip| candidates.contains(ip))
                .or_else(|| candidates.first().copied())
                .unwrap_or(Ipv4Addr::LOCALHOST)
        }
        SocketAddr::V6(_) => candidates.first().copied().unwrap_or(Ipv4Addr::LOCALHOST),
    };
    let dest = SocketAddr::V4(SocketAddrV4::new(dest_ip, local.port()));
    *cached = Some((remote, dest));
    dest
}

fn handle_text_control(
    can_control: bool,
    requests: &mpsc::Sender<()>,
    events: &mpsc::Sender<PublishEvent>,
    file_receiver: &mut WebFileReceiver,
    data: &[u8],
) -> Option<OutgoingFileAck> {
    let Ok(text) = std::str::from_utf8(data) else {
        return None;
    };
    let Ok(message) = serde_json::from_str::<WebControlMessage>(text) else {
        return None;
    };
    match message {
        WebControlMessage::Keyframe => {
            let _ = requests.try_send(());
            None
        }
        WebControlMessage::Bitrate { mbps } => {
            let clamped = mbps.map(|m| m.clamp(MIN_BITRATE_MBPS, MAX_BITRATE_MBPS));
            let _ = events.try_send(PublishEvent::Bitrate(clamped));
            None
        }
        WebControlMessage::Clipboard { text } => {
            if can_control && text.len() <= MAX_CLIPBOARD_TEXT_BYTES {
                let _ = events.try_send(PublishEvent::Clipboard(text));
            }
            None
        }
        WebControlMessage::FileStart { id, name, size } => {
            file_receiver.handle_start(id, name, size).ack
        }
        WebControlMessage::FileChunk { id, data } => file_receiver.handle_chunk(id, data).ack,
        WebControlMessage::FileEnd { id } => {
            let outcome = file_receiver.handle_end(id);
            if let Some(file) = outcome.completed {
                let _ = events.try_send(PublishEvent::FileReceived(file));
            }
            outcome.ack
        }
        WebControlMessage::FileCancel { id } => file_receiver.handle_cancel(id).ack,
    }
}

fn send_control(rtc: &mut Rtc, id: ChannelId, bytes: &[u8]) -> Result<()> {
    let mut channel = rtc
        .channel(id)
        .context("The WebRTC control channel is unavailable.")?;
    ensure!(
        channel.write(true, bytes)?,
        "The WebRTC control channel is full."
    );
    Ok(())
}

fn handle_event(role: &mut Role, event: Event) -> Result<()> {
    match (role, event) {
        (Role::Publish { mid, .. }, Event::MediaAdded(media))
            if media.kind == MediaKind::Video && media.direction.is_sending() =>
        {
            *mid = Some(media.mid);
        }
        (Role::Publish { requests, .. }, Event::KeyframeRequest(_)) => {
            let _ = requests.try_send(());
        }
        (Role::Subscribe(output), Event::MediaData(media)) => output.media(media)?,
        _ => {}
    }
    Ok(())
}

fn write_frame(rtc: &mut Rtc, role: &mut Role, unit: AccessUnit) -> Result<()> {
    if !rtc.is_connected() {
        return Ok(());
    }
    let Role::Publish {
        format,
        mid: Some(mid),
        wall_clock_rtp,
        ..
    } = role
    else {
        bail!("No outgoing video track was negotiated.");
    };
    let Some(writer) = rtc.writer(*mid) else {
        return Ok(());
    };
    let codec = match format.codec {
        Codec::H264 => RtcCodec::H264,
        Codec::Hevc => RtcCodec::H265,
        Codec::Av1 => bail!("WebRTC transport supports H.264 and HEVC only."),
    };
    let pt = writer
        .payload_params()
        .find(|params| params.spec().codec == codec)
        .context("The peer did not negotiate the selected video codec.")?
        .pt();
    let now = Instant::now();
    let clock = if let Some(rtp_clock) = wall_clock_rtp.as_mut() {
        rtp_clock.next_90khz(now, u64::from(unit.host_latency_us()))
    } else {
        match unit.rtp_timestamp() {
            Some(clock) => clock,
            None => {
                unit.sequence
                    .checked_mul(RTP_CLOCK)
                    .context("Video timestamp overflow.")?
                    / u64::from(format.frames_per_second)
            }
        }
    };
    writer.write(pt, now, MediaTime::from_90khz(clock), unit.bytes().as_ref())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::sync::mpsc;

    use super::{
        Peer, PublishEvent, WallClockRtp, WebFileReceiver, encode_webrtc_audio,
        handle_text_control, sdp_negotiated_video_codec, sdp_supports_codec,
    };
    use crate::{session::AudioFrame, video::Codec};

    /// Realistic Safari (iOS & macOS WebKit) WebRTC SDP offer with H.264 profiles
    /// (`42e01f`, `42001f`, `640c1f`, `64001f`), H.265, mDNS candidate, and DataChannel.
    const SAFARI_SDP_OFFER_H264_AND_HEVC: &str = concat!(
        "v=0\r\n",
        "o=- 6789012345678901234 2 IN IP4 127.0.0.1\r\n",
        "s=-\r\n",
        "t=0 0\r\n",
        "a=group:BUNDLE 0 1\r\n",
        "a=extmap-allow-mixed\r\n",
        "a=msid-semantic: WMS\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 96 97 98 99 100 101 102 103 104 105\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=rtcp:9 IN IP4 0.0.0.0\r\n",
        "a=candidate:1 1 udp 2113937151 9b2f1c4d-0000-4000-8000-000000000001.local 54321 typ host generation 0\r\n",
        "a=ice-ufrag:safariufrag1\r\n",
        "a=ice-pwd:safaripassword123456789012\r\n",
        "a=ice-options:trickle\r\n",
        "a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n",
        "a=setup:actpass\r\n",
        "a=mid:0\r\n",
        "a=recvonly\r\n",
        "a=rtcp-mux\r\n",
        "a=rtcp-rsize\r\n",
        "a=rtpmap:96 H264/90000\r\n",
        "a=rtcp-fb:96 goog-remb\r\n",
        "a=rtcp-fb:96 transport-cc\r\n",
        "a=rtcp-fb:96 ccm fir\r\n",
        "a=rtcp-fb:96 nack\r\n",
        "a=rtcp-fb:96 nack pli\r\n",
        "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640c1f\r\n",
        "a=rtpmap:97 rtx/90000\r\n",
        "a=fmtp:97 apt=96\r\n",
        "a=rtpmap:98 H264/90000\r\n",
        "a=rtcp-fb:98 goog-remb\r\n",
        "a=rtcp-fb:98 transport-cc\r\n",
        "a=rtcp-fb:98 ccm fir\r\n",
        "a=rtcp-fb:98 nack\r\n",
        "a=rtcp-fb:98 nack pli\r\n",
        "a=fmtp:98 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n",
        "a=rtpmap:99 rtx/90000\r\n",
        "a=fmtp:99 apt=98\r\n",
        "a=rtpmap:100 H264/90000\r\n",
        "a=rtcp-fb:100 nack\r\n",
        "a=rtcp-fb:100 nack pli\r\n",
        "a=fmtp:100 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f\r\n",
        "a=rtpmap:101 rtx/90000\r\n",
        "a=fmtp:101 apt=100\r\n",
        "a=rtpmap:102 H264/90000\r\n",
        "a=rtcp-fb:102 nack\r\n",
        "a=rtcp-fb:102 nack pli\r\n",
        "a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=64001f\r\n",
        "a=rtpmap:103 rtx/90000\r\n",
        "a=fmtp:103 apt=102\r\n",
        "a=rtpmap:104 H265/90000\r\n",
        "a=rtcp-fb:104 nack\r\n",
        "a=rtcp-fb:104 nack pli\r\n",
        "a=fmtp:104 level-id=180;profile-id=1;tier-flag=0;tx-mode=SRST\r\n",
        "a=rtpmap:105 rtx/90000\r\n",
        "a=fmtp:105 apt=104\r\n",
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=ice-ufrag:safariufrag1\r\n",
        "a=ice-pwd:safaripassword123456789012\r\n",
        "a=ice-options:trickle\r\n",
        "a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n",
        "a=setup:actpass\r\n",
        "a=mid:1\r\n",
        "a=sctp-port:5000\r\n",
        "a=max-message-size:262144\r\n",
    );

    const SAFARI_SDP_OFFER_H264_BASELINE_ONLY: &str = concat!(
        "v=0\r\n",
        "o=- 111222333444 2 IN IP4 127.0.0.1\r\n",
        "s=-\r\n",
        "t=0 0\r\n",
        "a=group:BUNDLE 0 1\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 102 103\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=ice-ufrag:iosufrag1234\r\n",
        "a=ice-pwd:iospassword123456789012345\r\n",
        "a=fingerprint:sha-256 11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11\r\n",
        "a=setup:actpass\r\n",
        "a=mid:0\r\n",
        "a=recvonly\r\n",
        "a=rtcp-mux\r\n",
        "a=rtpmap:102 H264/90000\r\n",
        "a=rtcp-fb:102 nack\r\n",
        "a=rtcp-fb:102 nack pli\r\n",
        "a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n",
        "a=rtpmap:103 rtx/90000\r\n",
        "a=fmtp:103 apt=102\r\n",
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=ice-ufrag:iosufrag1234\r\n",
        "a=ice-pwd:iospassword123456789012345\r\n",
        "a=fingerprint:sha-256 11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11\r\n",
        "a=setup:actpass\r\n",
        "a=mid:1\r\n",
        "a=sctp-port:5000\r\n",
    );

    #[tokio::test]
    async fn safari_sdp_offer_negotiates_h264_hevc_and_datachannel() {
        assert!(sdp_supports_codec(
            SAFARI_SDP_OFFER_H264_AND_HEVC,
            Codec::H264
        ));
        assert!(sdp_supports_codec(
            SAFARI_SDP_OFFER_H264_AND_HEVC,
            Codec::Hevc
        ));
        assert!(!sdp_supports_codec(
            SAFARI_SDP_OFFER_H264_AND_HEVC,
            Codec::Av1
        ));

        // H.264 answer from Safari multi-profile offer (42e01f, 42001f, 640c1f, 64001f).
        let mut peer_h264 = Peer::bind_with_candidates(
            Ipv4Addr::LOCALHOST,
            &[Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 168, 1, 20)],
            Some(Codec::H264),
        )
        .await
        .expect("bind H264 peer");
        let answer_h264 = peer_h264
            .accept_offer(SAFARI_SDP_OFFER_H264_AND_HEVC)
            .expect("accept Safari H264 offer");
        assert_eq!(sdp_negotiated_video_codec(&answer_h264), Some(Codec::H264));
        assert!(answer_h264.contains("a=sendonly"));
        assert!(answer_h264.contains("webrtc-datachannel"));
        assert!(answer_h264.contains("127.0.0.1"));
        assert!(answer_h264.contains("192.168.1.20"));

        // Minimal Safari 42e01f-only offer negotiates H.264 + DataChannel cleanly.
        let mut peer_baseline = Peer::bind(Ipv4Addr::LOCALHOST, Some(Codec::H264))
            .await
            .expect("bind baseline peer");
        let answer_baseline = peer_baseline
            .accept_offer(SAFARI_SDP_OFFER_H264_BASELINE_ONLY)
            .expect("accept Safari 42e01f offer");
        assert_eq!(
            sdp_negotiated_video_codec(&answer_baseline),
            Some(Codec::H264)
        );
        assert!(answer_baseline.contains("H264/90000"));
        assert!(answer_baseline.contains("webrtc-datachannel"));

        // HEVC answer when explicitly requested and supported in Safari offer.
        let mut peer_hevc = Peer::bind(Ipv4Addr::LOCALHOST, Some(Codec::Hevc))
            .await
            .expect("bind HEVC peer");
        let answer_hevc = peer_hevc
            .accept_offer(SAFARI_SDP_OFFER_H264_AND_HEVC)
            .expect("accept Safari HEVC offer");
        assert_eq!(sdp_negotiated_video_codec(&answer_hevc), Some(Codec::Hevc));
        assert!(answer_hevc.contains("H265/90000"));
        assert!(answer_hevc.contains("webrtc-datachannel"));
    }

    /// Realistic Chrome / Edge WebRTC SDP offer (VP8/VP9/AV1 + H.264 42001f/42e01f/4d001f/64001f + RTX + DataChannel).
    const CHROME_EDGE_SDP_OFFER: &str = concat!(
        "v=0\r\n",
        "o=- 4455667788990011223 2 IN IP4 127.0.0.1\r\n",
        "s=-\r\n",
        "t=0 0\r\n",
        "a=group:BUNDLE 0 1\r\n",
        "a=extmap-allow-mixed\r\n",
        "a=msid-semantic: WMS\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 96 97 98 99 102 103 104 105 106 107 108 109\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=rtcp:9 IN IP4 0.0.0.0\r\n",
        "a=ice-ufrag:chromeufrag1\r\n",
        "a=ice-pwd:chromepassword123456789012\r\n",
        "a=ice-options:trickle\r\n",
        "a=fingerprint:sha-256 22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:22\r\n",
        "a=setup:actpass\r\n",
        "a=mid:0\r\n",
        "a=recvonly\r\n",
        "a=rtcp-mux\r\n",
        "a=rtcp-rsize\r\n",
        "a=rtpmap:96 VP8/90000\r\n",
        "a=rtpmap:97 rtx/90000\r\n",
        "a=fmtp:97 apt=96\r\n",
        "a=rtpmap:98 VP9/90000\r\n",
        "a=rtpmap:99 rtx/90000\r\n",
        "a=fmtp:99 apt=98\r\n",
        "a=rtpmap:102 H264/90000\r\n",
        "a=rtcp-fb:102 goog-remb\r\n",
        "a=rtcp-fb:102 transport-cc\r\n",
        "a=rtcp-fb:102 nack\r\n",
        "a=rtcp-fb:102 nack pli\r\n",
        "a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f\r\n",
        "a=rtpmap:103 rtx/90000\r\n",
        "a=fmtp:103 apt=102\r\n",
        "a=rtpmap:104 H264/90000\r\n",
        "a=rtcp-fb:104 nack\r\n",
        "a=rtcp-fb:104 nack pli\r\n",
        "a=fmtp:104 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n",
        "a=rtpmap:105 rtx/90000\r\n",
        "a=fmtp:105 apt=104\r\n",
        "a=rtpmap:106 H264/90000\r\n",
        "a=rtcp-fb:106 nack\r\n",
        "a=rtcp-fb:106 nack pli\r\n",
        "a=fmtp:106 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=4d001f\r\n",
        "a=rtpmap:107 rtx/90000\r\n",
        "a=fmtp:107 apt=106\r\n",
        "a=rtpmap:108 H264/90000\r\n",
        "a=rtcp-fb:108 nack\r\n",
        "a=rtcp-fb:108 nack pli\r\n",
        "a=fmtp:108 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=64001f\r\n",
        "a=rtpmap:109 rtx/90000\r\n",
        "a=fmtp:109 apt=108\r\n",
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=ice-ufrag:chromeufrag1\r\n",
        "a=ice-pwd:chromepassword123456789012\r\n",
        "a=ice-options:trickle\r\n",
        "a=fingerprint:sha-256 22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:22\r\n",
        "a=setup:actpass\r\n",
        "a=mid:1\r\n",
        "a=sctp-port:5000\r\n",
        "a=max-message-size:262144\r\n",
    );

    /// Realistic Firefox WebRTC SDP offer (VP8 + H.264 42e01f pm=1 & pm=0 without RTX + DataChannel).
    const FIREFOX_SDP_OFFER: &str = concat!(
        "v=0\r\n",
        "o=mozilla...THIS_IS_SDPARTA-99.0 1234567890123456 0 IN IP4 0.0.0.0\r\n",
        "s=-\r\n",
        "t=0 0\r\n",
        "a=fingerprint:sha-256 33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33\r\n",
        "a=group:BUNDLE 0 1\r\n",
        "a=ice-options:trickle\r\n",
        "a=msid-semantic:WMS *\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 120 126 97\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=recvonly\r\n",
        "a=ice-pwd:firefoxpassword12345678901\r\n",
        "a=ice-ufrag:ffufrag1\r\n",
        "a=mid:0\r\n",
        "a=rtcp-mux\r\n",
        "a=rtpmap:120 VP8/90000\r\n",
        "a=rtpmap:126 H264/90000\r\n",
        "a=fmtp:126 profile-level-id=42e01f;level-asymmetry-allowed=1;packetization-mode=1\r\n",
        "a=rtcp-fb:126 nack\r\n",
        "a=rtcp-fb:126 nack pli\r\n",
        "a=rtpmap:97 H264/90000\r\n",
        "a=fmtp:97 profile-level-id=42e01f;level-asymmetry-allowed=1\r\n",
        "a=rtcp-fb:97 nack\r\n",
        "a=rtcp-fb:97 nack pli\r\n",
        "a=setup:actpass\r\n",
        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=ice-pwd:firefoxpassword12345678901\r\n",
        "a=ice-ufrag:ffufrag1\r\n",
        "a=mid:1\r\n",
        "a=setup:actpass\r\n",
        "a=sctp-port:5000\r\n",
        "a=max-message-size:1073741823\r\n",
    );

    #[tokio::test]
    async fn chrome_edge_and_firefox_sdp_offers_negotiate_h264_and_datachannel() {
        for (name, offer) in [
            ("Chrome/Edge", CHROME_EDGE_SDP_OFFER),
            ("Firefox", FIREFOX_SDP_OFFER),
        ] {
            assert!(
                sdp_supports_codec(offer, Codec::H264),
                "{name} offer should advertise H264"
            );
            let mut peer = Peer::bind_with_candidates(
                Ipv4Addr::LOCALHOST,
                &[Ipv4Addr::LOCALHOST],
                Some(Codec::H264),
            )
            .await
            .expect("bind H264 peer");
            let answer = peer
                .accept_offer(offer)
                .unwrap_or_else(|e| panic!("accept {name} offer failed: {e:#}"));
            assert_eq!(
                sdp_negotiated_video_codec(&answer),
                Some(Codec::H264),
                "{name} answer must negotiate H.264"
            );
            assert!(
                answer.contains("a=sendonly"),
                "{name} answer must send video"
            );
            assert!(
                answer.contains("webrtc-datachannel"),
                "{name} answer must keep DataChannel"
            );
        }
    }

    #[test]
    fn json_text_control_messages_parse_and_gate_properly() {
        let (req_tx, mut req_rx) = mpsc::channel(4);
        let (ev_tx, mut ev_rx) = mpsc::channel(8);
        let mut fr_ro = WebFileReceiver::new(false, None);
        let mut fr_rw = WebFileReceiver::new(true, None);

        handle_text_control(
            false,
            &req_tx,
            &ev_tx,
            &mut fr_ro,
            br#"{"type":"keyframe"}"#,
        );
        assert!(req_rx.try_recv().is_ok());

        handle_text_control(
            true,
            &req_tx,
            &ev_tx,
            &mut fr_rw,
            br#"{"type":"bitrate","mbps":50}"#,
        );
        assert_eq!(ev_rx.try_recv().unwrap(), PublishEvent::Bitrate(Some(50)));

        handle_text_control(
            true,
            &req_tx,
            &ev_tx,
            &mut fr_rw,
            br#"{"type":"bitrate","mbps":null}"#,
        );
        assert_eq!(ev_rx.try_recv().unwrap(), PublishEvent::Bitrate(None));

        // Clamped out-of-range bitrate.
        handle_text_control(
            true,
            &req_tx,
            &ev_tx,
            &mut fr_rw,
            br#"{"type":"bitrate","mbps":999}"#,
        );
        assert_eq!(ev_rx.try_recv().unwrap(), PublishEvent::Bitrate(Some(150)));

        // Clipboard allowed when can_control=true, ignored when can_control=false.
        handle_text_control(
            false,
            &req_tx,
            &ev_tx,
            &mut fr_ro,
            br#"{"type":"clipboard","text":"blocked"}"#,
        );
        assert!(ev_rx.try_recv().is_err());

        handle_text_control(
            true,
            &req_tx,
            &ev_tx,
            &mut fr_rw,
            br#"{"type":"clipboard","text":"hello safari"}"#,
        );
        assert_eq!(
            ev_rx.try_recv().unwrap(),
            PublishEvent::Clipboard("hello safari".to_owned())
        );

        // Unknown/malformed JSON is safely ignored.
        handle_text_control(
            true,
            &req_tx,
            &ev_tx,
            &mut fr_rw,
            br#"{"type":"future_cmd"}"#,
        );
        handle_text_control(true, &req_tx, &ev_tx, &mut fr_rw, b"not json");
        assert!(ev_rx.try_recv().is_err());
    }

    #[test]
    fn json_text_control_file_transfer_emits_received_file_and_ack() {
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).expect("fill nonce");
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("remoters-webrtc-ctrl-ft-{hex}"));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let (req_tx, _req_rx) = mpsc::channel(4);
        let (ev_tx, mut ev_rx) = mpsc::channel(8);
        let mut fr = WebFileReceiver::new(true, Some(dir.clone()));

        assert!(
            handle_text_control(
                true,
                &req_tx,
                &ev_tx,
                &mut fr,
                br#"{"type":"file_start","id":"f1","name":"notes.txt","size":11}"#,
            )
            .is_none()
        );
        // "hello " -> "aGVsbG8g", "world" -> "d29ybGQ="
        assert!(
            handle_text_control(
                true,
                &req_tx,
                &ev_tx,
                &mut fr,
                br#"{"type":"file_chunk","id":"f1","data":"aGVsbG8g"}"#,
            )
            .is_none()
        );
        assert!(
            handle_text_control(
                true,
                &req_tx,
                &ev_tx,
                &mut fr,
                br#"{"type":"file_chunk","id":"f1","data":"d29ybGQ="}"#,
            )
            .is_none()
        );
        let ack = handle_text_control(
            true,
            &req_tx,
            &ev_tx,
            &mut fr,
            br#"{"type":"file_end","id":"f1"}"#,
        )
        .expect("expected file_ack");
        assert!(ack.ok);
        assert_eq!(ack.kind, "file_ack");
        assert_eq!(ack.id, "f1");
        assert!(ack.saved_path.is_some());

        match ev_rx
            .try_recv()
            .expect("expected PublishEvent::FileReceived")
        {
            PublishEvent::FileReceived(received) => {
                assert_eq!(received.relative_path, "notes.txt");
                assert_eq!(received.bytes, 11);
                assert_eq!(std::fs::read(&received.saved_path).unwrap(), b"hello world");
            }
            other => panic!("expected FileReceived, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn webrtc_audio_frame_encodes_little_endian_header_and_pcm() {
        let frame = AudioFrame::new(48_000, 2, vec![1000, -1000, i16::MAX, i16::MIN]).unwrap();
        let bytes = encode_webrtc_audio(&frame);
        assert_eq!(bytes.len(), 6 + 4 * 2);
        assert_eq!(
            u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            48_000u32
        );
        assert_eq!(u16::from_le_bytes(bytes[4..6].try_into().unwrap()), 2u16);
        assert_eq!(i16::from_le_bytes(bytes[6..8].try_into().unwrap()), 1000);
        assert_eq!(i16::from_le_bytes(bytes[8..10].try_into().unwrap()), -1000);
        assert_eq!(
            i16::from_le_bytes(bytes[10..12].try_into().unwrap()),
            i16::MAX
        );
        assert_eq!(
            i16::from_le_bytes(bytes[12..14].try_into().unwrap()),
            i16::MIN
        );
    }

    #[test]
    fn wall_clock_rtp_tracks_real_elapsed_time_across_vfr_and_keepalive_gaps() {
        use std::time::{Duration, Instant};

        let mut clock = WallClockRtp::new();
        let t0 = Instant::now();

        // First frame anchors origin and returns 0.
        let c0 = clock.next_90khz(t0, 2_000);
        assert_eq!(c0, 0);

        // 60fps cadence (~16.667ms) advances by ~1500 90kHz ticks.
        let t1 = t0 + Duration::from_micros(16_667);
        let c1 = clock.next_90khz(t1, 2_000);
        assert!((1499..=1501).contains(&c1), "expected ~1500, got {c1}");

        // 200ms static keepalive gap advances by ~18,000 90kHz ticks (matching wall clock).
        let t2 = t1 + Duration::from_millis(200);
        let c2 = clock.next_90khz(t2, 2_000);
        assert_eq!(c2 - c1, 18_000);

        // Large host_latency_us spike that pulls capture_time backwards still stays monotonic >= prev + 1.
        let t3 = t2 + Duration::from_millis(5);
        let c3 = clock.next_90khz(t3, 100_000);
        assert_eq!(c3, c2 + 1);
    }
}
