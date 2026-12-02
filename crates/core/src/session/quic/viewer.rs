use std::{
    collections::BTreeMap,
    net::{SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, ensure};
use quinn::crypto::rustls::QuicClientConfig;
use rustls::crypto::ring::default_provider;
use tokio::{
    sync::{Mutex, mpsc},
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep_until, timeout},
};

use super::{
    aux_stream::{
        AuxFileConfig, AuxSender, accept_aux_loop, advertise_aux_capabilities, mic_send_loop,
    },
    aux_types::{
        AudioFrame, MicFrame, MicFrameQueue, SessionAuxiliary, VIEWER_AUDIO_CHANNEL_CAPACITY,
        VIEWER_MIC_QUEUE_CAPACITY, default_file_staging_dir,
    },
    conn::{
        QuicConnection, QuicEndpoint, QuicReadExactError, QuicReadToEndError, QuicRecvStream,
        QuicSendStream,
    },
    protocol::{
        BITRATE_REQUEST, CAP_AUX_LZ4, DisplayPreference, FRAME_HEADER, FecFeedbackReport,
        HANDSHAKE_CAPS_MAGIC, HELLO_SIZE, INPUT_REQUEST, INPUT_SIZE, KEYFRAME_REQUEST,
        LOCAL_AUX_CAPABILITIES, RFI_STREAM_LATENCY_FLAG, StreamPreference,
        decode_frame_latency_meta, encode_bitrate_mbps, encode_delay_feedback, encode_fec_feedback,
        encode_rfi_request, parse_format_with_mode,
    },
    transport::{
        ALPN, CLOSE_NORMAL, CONNECT_TIMEOUT, FRAME_EXPIRED, FRAME_TIMEOUT, MAX_VIDEO_STREAMS,
        MinRttTracker, REORDER_TIMEOUT, TransportStats, endpoint, iroh_transport, normal_close,
        normal_read_close, transport, write_control,
    },
};
use crate::{
    Input,
    coherence::CoherenceViewerCommand,
    network::{
        self, Pairing,
        nat_relay::{IROH_ALPN, IrohConnectConfig, TransportPath, build_iroh_endpoint},
    },
    session::{
        delay_cc::{DelayFeedback, DelayGradientEstimator},
        fec::{FecReassembler, FecReassemblerStats, PushOutcome},
        udp_video::{
            RAW_UDP_RECV_BUFFER_CAPACITY, UDP_FLAG_RFI_RECOVERY, UDP_VIDEO_OFFER_MAGIC,
            UDP_VIDEO_OFFER_SIZE, UdpVideoOffer, ViewerUdpVideoChannel,
        },
    },
    ui_tree::{UiTreeRequest, UiTreeSnapshot},
    video::{Codec, Format, MAX_ACCESS_UNIT, ReceivedFrame, inspect},
};

const FEEDBACK_CHANNEL_CAPACITY: usize = 32;
const VIEWER_OUTPUT_CHANNEL_CAPACITY: usize = 30;
const MAX_PENDING_REORDER_FRAMES: usize = 16;
const FEC_FEEDBACK_INTERVAL: Duration = Duration::from_millis(200);
const FEC_RECOVERY_FEEDBACK_MIN_INTERVAL: Duration = Duration::from_millis(50);
const RFI_FALLBACK_TIMEOUT: Duration = Duration::from_millis(120);
const MAX_UDP_DRAIN_BATCH: usize = 32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyframeRequestBreakdown {
    pub output_full: u64,
    pub reorder_timeout: u64,
    pub fec_expired: u64,
    pub fec_evicted: u64,
    pub stream_error: u64,
}

#[derive(Default)]
struct ViewerTransportTelemetry {
    min_rtt: MinRttTracker,
    fec_recovered_frames: AtomicU64,
    fec_erased_frames: AtomicU64,
    kf_req_output_full: AtomicU64,
    kf_req_reorder_timeout: AtomicU64,
    kf_req_fec_expired: AtomicU64,
    kf_req_fec_evicted: AtomicU64,
    kf_req_stream_error: AtomicU64,
    udp_video_active: AtomicBool,
    udp_rx_bytes: AtomicU64,
    udp_rx_packets: AtomicU64,
    quic_video_datagrams_recv: AtomicU64,
}

#[derive(Clone, Copy, Debug)]
enum ViewerFeedback {
    Keyframe,
    FecReport(FecFeedbackReport),
    DelayReport(DelayFeedback),
    Rfi {
        last_good_seq: u64,
        first_lost_seq: u64,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ViewerConnectOptions {
    /// When `true`, negotiates a zero-video (input + clipboard + file + KVM control only)
    /// session so neither host nor viewer spins up video capture/encode/decode pipelines.
    pub input_only: bool,
}

pub struct ViewerSession {
    _endpoint: QuicEndpoint,
    pub(super) connection: QuicConnection,
    pub(super) control: Arc<Mutex<QuicSendStream>>,
    telemetry: Arc<ViewerTransportTelemetry>,
    frames: mpsc::Receiver<ReceivedFrame>,
    aux: Option<mpsc::Receiver<SessionAuxiliary>>,
    audio: Option<mpsc::Receiver<AudioFrame>>,
    mic: Option<Arc<MicFrameQueue>>,
    peer_aux_caps: Arc<AtomicU64>,
    file_staging_dir: Arc<StdMutex<PathBuf>>,
    worker: Option<JoinHandle<Result<()>>>,
    feedback_worker: Option<JoinHandle<()>>,
    aux_worker: Option<JoinHandle<Result<()>>>,
    mic_worker: Option<JoinHandle<Result<()>>>,
    format: Format,
    can_control: bool,
    input_only: bool,
    supports_rfi: bool,
    input_epoch: u64,
    movement: u64,
}

const DIRECT_FALLBACK_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

impl ViewerSession {
    pub async fn connect(address: SocketAddrV4, pairing: Pairing) -> Result<Self> {
        Self::connect_with_stream_preference(address, pairing, StreamPreference::default()).await
    }

    pub async fn connect_with_preference(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: Option<DisplayPreference>,
    ) -> Result<Self> {
        Self::connect_with_stream_preference(
            address,
            pairing,
            StreamPreference {
                display: preference,
                ..StreamPreference::default()
            },
        )
        .await
    }

    pub async fn connect_with_stream_preference(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: StreamPreference,
    ) -> Result<Self> {
        Self::connect_direct_with_timeouts(
            address,
            pairing,
            preference,
            CONNECT_TIMEOUT,
            CONNECT_TIMEOUT,
        )
        .await
    }

    /// Connects directly using explicit [`ViewerConnectOptions`] (e.g. `input_only: true`
    /// for zero-video Soft KVM sessions).
    pub async fn connect_with_options(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: StreamPreference,
        options: ViewerConnectOptions,
    ) -> Result<Self> {
        let preference = preference.with_input_only(preference.input_only || options.input_only);
        Self::connect_with_stream_preference(address, pairing, preference).await
    }

    /// Connects with direct-first + `iroh` relay fallback using explicit [`ViewerConnectOptions`].
    pub async fn connect_with_iroh_fallback_options(
        direct_candidates: &[SocketAddrV4],
        pairing: Pairing,
        preference: StreamPreference,
        iroh_config: Option<IrohConnectConfig>,
        options: ViewerConnectOptions,
    ) -> Result<Self> {
        let preference = preference.with_input_only(preference.input_only || options.input_only);
        Self::connect_with_iroh_fallback(direct_candidates, pairing, preference, iroh_config).await
    }

    /// Connects directly to `address` using `dial_timeout` for the QUIC transport dial and the
    /// full [`CONNECT_TIMEOUT`] for the application handshake once the peer is reachable.
    pub async fn connect_with_stream_preference_and_dial_timeout(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: StreamPreference,
        dial_timeout: Duration,
    ) -> Result<Self> {
        Self::connect_direct_with_timeouts(
            address,
            pairing,
            preference,
            dial_timeout,
            CONNECT_TIMEOUT,
        )
        .await
    }

    /// Attempts direct LAN/VPN QUIC connections first; if all direct candidates fail (or none
    /// are provided) and `iroh_config` is supplied, connects via `iroh` (MagicSock NAT
    /// traversal + UPnP + HTTPS 443 `iroh-relay` fallback + seamless mid-session direct upgrade).
    pub async fn connect_with_iroh_fallback(
        direct_candidates: &[SocketAddrV4],
        pairing: Pairing,
        preference: StreamPreference,
        iroh_config: Option<IrohConnectConfig>,
    ) -> Result<Self> {
        let mut last_error = None;
        let direct_timeout = if iroh_config.is_some() {
            DIRECT_FALLBACK_PROBE_TIMEOUT
        } else {
            CONNECT_TIMEOUT
        };
        for &candidate in direct_candidates {
            match Self::connect_direct_with_timeouts(
                candidate,
                pairing.clone(),
                preference,
                direct_timeout,
                CONNECT_TIMEOUT,
            )
            .await
            {
                Ok(session) => return Ok(session),
                Err(error) => last_error = Some(error),
            }
        }

        let Some(iroh_config) = iroh_config else {
            return Err(last_error.unwrap_or_else(|| {
                anyhow::anyhow!("No direct address or iroh relay configuration provided.")
            }));
        };
        Self::connect_iroh(iroh_config, pairing, preference).await
    }

    /// Alias for [`ViewerSession::connect_with_iroh_fallback`].
    pub async fn connect_with_relay_fallback(
        direct_candidates: &[SocketAddrV4],
        pairing: Pairing,
        preference: StreamPreference,
        iroh_config: Option<IrohConnectConfig>,
    ) -> Result<Self> {
        Self::connect_with_iroh_fallback(direct_candidates, pairing, preference, iroh_config).await
    }

    /// Returns the live transport path (direct LAN/VPN `quinn`, or `iroh` direct P2P vs relayed).
    pub fn transport_path(&self) -> TransportPath {
        self.connection.transport_path()
    }

    async fn connect_direct_with_timeouts(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: StreamPreference,
        dial_timeout: Duration,
        handshake_timeout: Duration,
    ) -> Result<Self> {
        let encoded_preference = preference.encode()?;
        let local = network::local_route(address)?;
        let mut ep = endpoint(None, SocketAddrV4::new(local, 0))?;
        let provider = Arc::new(default_provider());
        let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(pairing.verifier(provider))
            .with_no_client_auth();
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
        config.transport_config(transport(false));
        ep.set_default_client_config(config);
        let connecting = ep.connect(address.into(), "lan-remote.local")?;
        let raw_conn = timeout(dial_timeout, connecting)
            .await
            .map_err(|_| anyhow::anyhow!("Direct connection to {address} timed out."))??;
        let connection = QuicConnection::Direct(raw_conn);
        let (control, format, can_control, input_only, udp_offer, peer_caps) = timeout(
            handshake_timeout,
            complete_viewer_handshake(&connection, &pairing, encoded_preference),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Host handshake on {address} timed out."))??;
        let effective_input_only = input_only || preference.input_only;
        Self::spawn_session(
            QuicEndpoint::Direct(ep),
            connection,
            control,
            format,
            can_control,
            effective_input_only,
            udp_offer,
            peer_caps,
            (!effective_input_only).then_some((local, *address.ip())),
        )
    }

    async fn connect_iroh(
        iroh_config: IrohConnectConfig,
        pairing: Pairing,
        preference: StreamPreference,
    ) -> Result<Self> {
        let encoded_preference = preference.encode()?;
        let target_addr = iroh_config.to_endpoint_addr()?;
        let connect_timeout = iroh_config.connect_timeout;
        let ep = build_iroh_endpoint(
            iroh_config.relay_url.as_deref(),
            iroh_config.use_n0_defaults,
            Vec::new(),
            None,
            iroh_transport(false),
            iroh_config.force_relay_only,
        )
        .await?;
        if iroh_config.relay_url.is_some() || iroh_config.use_n0_defaults {
            let _ = timeout(Duration::from_secs(3), ep.online()).await;
        }
        let outcome = timeout(connect_timeout, async {
            let raw_conn = ep.connect(target_addr, IROH_ALPN).await?;
            let connection = QuicConnection::Iroh(raw_conn);
            let (control, format, can_control, input_only, udp_offer, peer_caps) =
                complete_viewer_handshake(&connection, &pairing, encoded_preference).await?;
            Ok::<_, anyhow::Error>((
                connection,
                control,
                format,
                can_control,
                input_only,
                udp_offer,
                peer_caps,
            ))
        })
        .await;
        let (connection, control, format, can_control, input_only, udp_offer, peer_caps) =
            match outcome {
                Ok(Ok(parts)) => parts,
                Ok(Err(error)) => {
                    ep.close().await;
                    return Err(error);
                }
                Err(elapsed) => {
                    ep.close().await;
                    return Err(elapsed.into());
                }
            };
        Self::spawn_session(
            QuicEndpoint::Iroh(ep),
            connection,
            control,
            format,
            can_control,
            input_only || preference.input_only,
            udp_offer,
            peer_caps,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_session(
        endpoint: QuicEndpoint,
        connection: QuicConnection,
        control: QuicSendStream,
        format: Format,
        can_control: bool,
        input_only: bool,
        udp_offer: Option<UdpVideoOffer>,
        peer_caps: u64,
        direct_udp_route: Option<(std::net::Ipv4Addr, std::net::Ipv4Addr)>,
    ) -> Result<Self> {
        let supports_rfi = !input_only && udp_offer.is_some_and(|offer| offer.supports_rfi);
        let udp_video = (!input_only)
            .then_some(direct_udp_route)
            .flatten()
            .and_then(|(local, remote)| {
                udp_offer
                    .filter(|offer| offer.udp_port != 0)
                    .and_then(|offer| ViewerUdpVideoChannel::connect(local, remote, offer).ok())
            });
        let (output, frames) = mpsc::channel(if input_only {
            1
        } else {
            VIEWER_OUTPUT_CHANNEL_CAPACITY
        });
        let (aux_tx, aux_rx) = mpsc::channel(64);
        let control = Arc::new(Mutex::new(control));
        let telemetry = Arc::new(ViewerTransportTelemetry::default());
        let (feedback_worker, worker, audio_tx, audio) = if input_only {
            drop(output);
            (None, None, None, None)
        } else {
            let (audio_tx, audio_rx) = mpsc::channel(VIEWER_AUDIO_CHANNEL_CAPACITY);
            let (feedback_tx, feedback_rx) = mpsc::channel(FEEDBACK_CHANNEL_CAPACITY);
            let feedback_worker = tokio::spawn(send_feedback_loop(control.clone(), feedback_rx));
            let worker = tokio::spawn(read_video(
                connection.clone(),
                format.codec,
                format.hdr,
                udp_video,
                supports_rfi,
                output,
                feedback_tx,
                telemetry.clone(),
            ));
            (
                Some(feedback_worker),
                Some(worker),
                Some(audio_tx),
                Some(audio_rx),
            )
        };
        let file_staging_dir = Arc::new(StdMutex::new(default_file_staging_dir()));
        let file_config = AuxFileConfig {
            receive_dir: None,
            staging_dir: Some(file_staging_dir.clone()),
            allow_drop_batch: input_only,
            allow_clipboard_batch: true,
        };
        let peer_aux_caps = Arc::new(AtomicU64::new(peer_caps));
        let aux_worker = tokio::spawn(accept_aux_loop(
            connection.clone(),
            true,
            !input_only,
            file_config,
            aux_tx,
            audio_tx,
            None,
            None,
            peer_aux_caps.clone(),
        ));
        let mic =
            (can_control && !input_only).then(|| MicFrameQueue::new(VIEWER_MIC_QUEUE_CAPACITY));
        let mic_worker = mic
            .as_ref()
            .map(|queue| tokio::spawn(mic_send_loop(connection.clone(), queue.clone())));
        Ok(Self {
            _endpoint: endpoint,
            connection,
            control,
            telemetry,
            frames,
            aux: Some(aux_rx),
            audio,
            mic,
            peer_aux_caps,
            file_staging_dir,
            worker,
            feedback_worker,
            aux_worker: Some(aux_worker),
            mic_worker,
            format,
            can_control,
            input_only,
            supports_rfi,
            input_epoch: 0,
            movement: 0,
        })
    }

    pub fn peer_supports_aux_lz4(&self) -> bool {
        (self.peer_aux_caps.load(Ordering::Acquire) & CAP_AUX_LZ4) != 0
    }

    pub fn set_file_staging_dir(&self, dir: PathBuf) {
        *self
            .file_staging_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = dir;
    }

    pub fn file_staging_dir(&self) -> PathBuf {
        self.file_staging_dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn aux_sender(&self) -> AuxSender {
        AuxSender {
            connection: self.connection.clone(),
            cursor: None,
            audio: None,
            mic: self.mic.clone(),
            static_frame: None,
            peer_aux_caps: self.peer_aux_caps.clone(),
        }
    }

    pub fn send_mic_audio(&self, frame: MicFrame) -> Result<()> {
        self.aux_sender().send_mic_audio(frame)
    }

    pub async fn send_mic_state(&self, enabled: bool) -> Result<()> {
        self.aux_sender().send_mic_state(enabled).await
    }

    pub async fn request_ui_tree(&self, req: UiTreeRequest) -> Result<UiTreeSnapshot> {
        self.aux_sender().request_ui_tree(&req).await
    }

    pub async fn send_coherence_command(&self, cmd: &CoherenceViewerCommand) -> Result<()> {
        self.aux_sender().send_coherence_command(cmd).await
    }

    pub async fn send_kvm(&self, message: &crate::kvm::KvmControlMessage) -> Result<()> {
        self.aux_sender().send_kvm(message).await
    }

    pub fn take_aux_receiver(&mut self) -> Option<mpsc::Receiver<SessionAuxiliary>> {
        self.aux.take()
    }

    pub fn take_audio_receiver(&mut self) -> Option<mpsc::Receiver<AudioFrame>> {
        self.audio.take()
    }

    pub async fn recv_aux(&mut self) -> Option<SessionAuxiliary> {
        let rx = self.aux.as_mut()?;
        rx.recv().await
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn can_control(&self) -> bool {
        self.can_control
    }

    pub fn is_input_only(&self) -> bool {
        self.input_only
    }

    pub fn rtt(&self) -> Duration {
        let rtt = self.connection.rtt();
        self.telemetry.min_rtt.observe(rtt);
        rtt
    }

    pub fn transport_stats(&self) -> TransportStats {
        let stats = self.connection.stats();
        self.telemetry.min_rtt.observe(stats.path.rtt);
        let udp_rx_bytes = self.telemetry.udp_rx_bytes.load(Ordering::Relaxed);
        TransportStats {
            rx_bytes: stats.udp_rx.bytes.saturating_add(udp_rx_bytes),
            tx_bytes: stats.udp_tx.bytes,
            rtt: stats.path.rtt,
            lost_packets: stats.path.lost_packets,
        }
    }

    pub fn udp_video_active(&self) -> bool {
        self.telemetry.udp_video_active.load(Ordering::Relaxed)
    }

    pub fn udp_video_packets_received(&self) -> u64 {
        self.telemetry.udp_rx_packets.load(Ordering::Relaxed)
    }

    pub fn quic_video_datagrams_received(&self) -> u64 {
        self.telemetry
            .quic_video_datagrams_recv
            .load(Ordering::Relaxed)
    }

    pub fn supports_rfi(&self) -> bool {
        self.supports_rfi
    }

    pub fn min_rtt(&self) -> Option<Duration> {
        self.telemetry.min_rtt.observe(self.connection.rtt());
        self.telemetry.min_rtt.get()
    }

    pub fn congestion_events(&self) -> u64 {
        self.connection.stats().path.congestion_events
    }

    pub fn fec_recovered_frames(&self) -> u64 {
        self.telemetry.fec_recovered_frames.load(Ordering::Relaxed)
    }

    pub fn fec_erased_frames(&self) -> u64 {
        self.telemetry.fec_erased_frames.load(Ordering::Relaxed)
    }

    pub fn keyframe_request_breakdown(&self) -> KeyframeRequestBreakdown {
        KeyframeRequestBreakdown {
            output_full: self.telemetry.kf_req_output_full.load(Ordering::Relaxed),
            reorder_timeout: self
                .telemetry
                .kf_req_reorder_timeout
                .load(Ordering::Relaxed),
            fec_expired: self.telemetry.kf_req_fec_expired.load(Ordering::Relaxed),
            fec_evicted: self.telemetry.kf_req_fec_evicted.load(Ordering::Relaxed),
            stream_error: self.telemetry.kf_req_stream_error.load(Ordering::Relaxed),
        }
    }

    pub async fn input(&mut self, input: Input) -> Result<()> {
        if !self.can_control {
            return Ok(());
        }
        let input_body = input.encode();
        if matches!(input, Input::Move(_)) {
            self.movement += 1;
            let mut packet = Vec::with_capacity(16 + input_body.len());
            packet.extend_from_slice(&self.input_epoch.to_be_bytes());
            packet.extend_from_slice(&self.movement.to_be_bytes());
            packet.extend_from_slice(&input_body);
            self.connection.send_datagram(packet.into())?;
        } else {
            self.input_epoch += 1;
            let mut packet = [0; 1 + INPUT_SIZE];
            packet[0] = INPUT_REQUEST;
            packet[1] = input_body.len() as u8;
            packet[2..10].copy_from_slice(&self.input_epoch.to_be_bytes());
            packet[10..10 + input_body.len()].copy_from_slice(&input_body);
            write_control(&self.control, &packet).await?;
        }
        Ok(())
    }

    pub async fn set_bitrate_mbps(&self, mbps: Option<u16>) -> Result<()> {
        let [hi, lo] = encode_bitrate_mbps(mbps)?.to_be_bytes();
        write_control(&self.control, &[BITRATE_REQUEST, hi, lo]).await
    }

    pub async fn request_keyframe(&self) -> Result<()> {
        write_control(&self.control, &[KEYFRAME_REQUEST]).await
    }

    pub async fn disconnect(self) {
        self.connection.close(CLOSE_NORMAL, b"viewer disconnected");
        let _ = timeout(
            Duration::from_millis(250),
            self._endpoint.wait_idle_or_close(),
        )
        .await;
    }

    pub async fn recv(&mut self) -> Result<Option<ReceivedFrame>> {
        let frame = self.frames.recv().await;
        if frame.is_none()
            && let Some(worker) = self.worker.take()
        {
            worker.await??;
        }
        Ok(frame)
    }
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        if let Some(mic) = &self.mic {
            mic.close();
        }
        self.connection.close(CLOSE_NORMAL, b"viewer disconnected");
        if let Some(worker) = &self.worker {
            worker.abort();
        }
        if let Some(feedback_worker) = &self.feedback_worker {
            feedback_worker.abort();
        }
        if let Some(aux_worker) = &self.aux_worker {
            aux_worker.abort();
        }
        if let Some(mic_worker) = &self.mic_worker {
            mic_worker.abort();
        }
    }
}

struct Picture {
    codec: Codec,
    hdr: bool,
    sequence: u64,
    timestamp: u64,
    host_latency_us: u32,
    rfi_recovery: bool,
    bytes: Vec<u8>,
}

async fn complete_viewer_handshake(
    connection: &QuicConnection,
    pairing: &Pairing,
    encoded_preference: [u8; 13],
) -> Result<(
    QuicSendStream,
    Format,
    bool,
    bool,
    Option<UdpVideoOffer>,
    u64,
)> {
    let (mut control, mut reply) = connection.open_bi().await?;
    control.set_priority(10)?;
    let mut hello = [0; HELLO_SIZE];
    hello[..24].copy_from_slice(pairing.secret());
    hello[24..].copy_from_slice(&encoded_preference);
    control.write_all(&hello).await?;
    let mut metadata = [0; 9];
    reply
        .read_exact(&mut metadata)
        .await
        .map_err(|error| match error {
            QuicReadExactError::ReadError(ref read_err) => {
                if let Some(reason) = read_err.application_close_reason() {
                    anyhow::anyhow!(
                        "QUIC pairing was not accepted: {}",
                        String::from_utf8_lossy(reason)
                    )
                } else {
                    anyhow::Error::new(error).context("QUIC pairing was not accepted.")
                }
            }
            other => anyhow::Error::new(other).context("QUIC pairing was not accepted."),
        })?;
    let (format, can_control, input_only) = parse_format_with_mode(metadata)?;
    let (raw_udp_offer, mut peer_caps) = read_handshake_extensions(&mut reply).await?;
    let udp_offer = if input_only { None } else { raw_udp_offer };
    if (peer_caps & LOCAL_AUX_CAPABILITIES) != 0
        && !advertise_aux_capabilities(connection, LOCAL_AUX_CAPABILITIES).await
    {
        peer_caps = 0;
    }
    Ok((
        control,
        format,
        can_control,
        input_only,
        udp_offer,
        peer_caps,
    ))
}

async fn read_handshake_extensions(
    reply: &mut QuicRecvStream,
) -> Result<(Option<UdpVideoOffer>, u64)> {
    let mut udp_offer = None;
    let mut peer_caps = 0u64;
    for _ in 0..4 {
        let mut tag = [0u8; 1];
        match reply.read_exact(&mut tag).await {
            Ok(()) => {}
            Err(QuicReadExactError::FinishedEarly(0)) => break,
            Err(error) => return Err(error.into()),
        }
        match tag[0] {
            UDP_VIDEO_OFFER_MAGIC if udp_offer.is_none() => {
                let mut raw = [0u8; UDP_VIDEO_OFFER_SIZE];
                raw[0] = tag[0];
                reply.read_exact(&mut raw[1..]).await?;
                udp_offer = Some(UdpVideoOffer::decode(&raw)?);
            }
            HANDSHAKE_CAPS_MAGIC => {
                let mut raw_caps = [0u8; 8];
                reply.read_exact(&mut raw_caps).await?;
                peer_caps = u64::from_be_bytes(raw_caps) & LOCAL_AUX_CAPABILITIES;
            }
            _ => break,
        }
    }
    Ok((udp_offer, peer_caps))
}

async fn recv_optional_udp(
    udp: Option<&ViewerUdpVideoChannel>,
    buf: &mut [u8],
) -> Option<std::io::Result<(usize, SocketAddr)>> {
    match udp {
        Some(channel) => Some(channel.recv_raw(buf).await),
        None => std::future::pending().await,
    }
}

async fn picture(
    mut stream: QuicRecvStream,
    default_codec: Codec,
    default_hdr: bool,
) -> Result<Option<Picture>> {
    let bytes = match timeout(
        FRAME_TIMEOUT,
        stream.read_to_end(MAX_ACCESS_UNIT + FRAME_HEADER),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(QuicReadToEndError::Read(ref error))) if error.is_reset() => return Ok(None),
        Ok(Err(QuicReadToEndError::Read(error))) if normal_read_close(&error) => {
            return Ok(None);
        }
        Ok(Err(error)) => return Err(error.into()),
        Err(_) => {
            stream.stop(FRAME_EXPIRED);
            return Ok(None);
        }
    };
    ensure!(bytes.len() > FRAME_HEADER, "Truncated QUIC video frame.");
    let sequence = u64::from_be_bytes(bytes[..8].try_into()?);
    let timestamp = u64::from_be_bytes(bytes[8..16].try_into()?);
    let raw_latency = u32::from_be_bytes(bytes[16..20].try_into()?);
    let rfi_recovery = (raw_latency & RFI_STREAM_LATENCY_FLAG) != 0;
    let (host_latency_us, codec, hdr) =
        decode_frame_latency_meta(raw_latency & !RFI_STREAM_LATENCY_FLAG, default_codec, default_hdr);
    let bytes = bytes[FRAME_HEADER..].to_vec();
    Ok(Some(Picture {
        codec,
        hdr,
        sequence,
        timestamp,
        host_latency_us,
        rfi_recovery,
        bytes,
    }))
}

async fn send_feedback_loop(
    control: Arc<Mutex<QuicSendStream>>,
    mut rx: mpsc::Receiver<ViewerFeedback>,
) {
    while let Some(item) = rx.recv().await {
        let res = match item {
            ViewerFeedback::Keyframe => write_control(&control, &[KEYFRAME_REQUEST]).await,
            ViewerFeedback::FecReport(report) => {
                let packet = encode_fec_feedback(report);
                write_control(&control, &packet).await
            }
            ViewerFeedback::DelayReport(report) => {
                let packet = encode_delay_feedback(report);
                write_control(&control, &packet).await
            }
            ViewerFeedback::Rfi {
                last_good_seq,
                first_lost_seq,
            } => {
                let packet = encode_rfi_request(last_good_seq, first_lost_seq);
                write_control(&control, &packet).await
            }
        };
        if res.is_err() {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_udp_packet(
    udp: &mut ViewerUdpVideoChannel,
    src: SocketAddr,
    raw: &mut [u8],
    fec: &mut FecReassembler,
    pending: &mut BTreeMap<u64, Picture>,
    previous: Option<u64>,
    synchronized: &mut bool,
    last_delivered_seq: Option<u64>,
    supports_rfi: bool,
    default_codec: Codec,
    default_hdr: bool,
    delay_cc: &mut DelayGradientEstimator,
    feedback: &mpsc::Sender<ViewerFeedback>,
    last_request: &mut Option<Instant>,
    rfi_pending_since: &mut Option<Instant>,
    telemetry: &ViewerTransportTelemetry,
) -> Result<()> {
    let wire_len = raw.len();
    let Some(opened) = udp.open_from(src, raw) else {
        return Ok(());
    };
    telemetry.udp_video_active.store(true, Ordering::Relaxed);
    telemetry
        .udp_rx_bytes
        .fetch_add(wire_len as u64, Ordering::Relaxed);
    telemetry.udp_rx_packets.fetch_add(1, Ordering::Relaxed);

    let now = std::time::Instant::now();
    delay_cc.observe_packet(opened.packet_seq, opened.send_time_us, now, wire_len);
    let rfi_flag = (opened.flags & UDP_FLAG_RFI_RECOVERY) != 0;
    let (outcome, evicted) = fec.push_datagram(opened.payload, now, previous)?;
    if let PushOutcome::Completed(frame) = outcome
        && previous.is_none_or(|last| frame.sequence > last)
    {
        let (host_latency_us, codec, hdr) =
            decode_frame_latency_meta(frame.host_latency_us, default_codec, default_hdr);
        pending.entry(frame.sequence).or_insert(Picture {
            codec,
            hdr,
            sequence: frame.sequence,
            timestamp: frame.timestamp,
            host_latency_us,
            rfi_recovery: frame.rfi_recovery || rfi_flag,
            bytes: frame.bytes,
        });
    }
    if evicted {
        *synchronized = false;
        telemetry.kf_req_fec_evicted.fetch_add(1, Ordering::Relaxed);
        let missing_seq = last_delivered_seq.map_or(0, |s| s.saturating_add(1));
        request_recovery(
            supports_rfi,
            last_delivered_seq,
            missing_seq,
            feedback,
            last_request,
            rfi_pending_since,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn read_video(
    connection: QuicConnection,
    default_codec: Codec,
    default_hdr: bool,
    mut udp_video: Option<ViewerUdpVideoChannel>,
    supports_rfi: bool,
    output: mpsc::Sender<ReceivedFrame>,
    feedback: mpsc::Sender<ViewerFeedback>,
    telemetry: Arc<ViewerTransportTelemetry>,
) -> Result<()> {
    let mut active_codec = default_codec;
    let mut active_hdr = default_hdr;
    let mut readers = JoinSet::new();
    let mut fec = FecReassembler::default();
    let mut delay_cc = DelayGradientEstimator::new();
    let mut udp_buf = vec![0u8; RAW_UDP_RECV_BUFFER_CAPACITY];
    let mut pending = BTreeMap::<u64, Picture>::new();
    let mut previous = None::<u64>;
    let mut last_delivered_seq = None::<u64>;
    let mut synchronized = false;
    let mut missing_since = None::<Instant>;
    let mut last_request = None::<Instant>;
    let mut rfi_pending_since = None::<Instant>;
    let mut last_reported_fec = FecReassemblerStats::default();
    let mut last_fec_feedback = None::<Instant>;
    loop {
        let mut next_deadline = match (
            missing_since.map(|since| since + REORDER_TIMEOUT),
            fec.next_expiry().map(Instant::from_std),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        if let Some(rfi_deadline) = rfi_pending_since.map(|since| since + RFI_FALLBACK_TIMEOUT) {
            next_deadline = Some(next_deadline.map_or(rfi_deadline, |d| d.min(rfi_deadline)));
        }
        let wait = async {
            if let Some(deadline) = next_deadline {
                sleep_until(deadline).await;
            } else {
                std::future::pending().await
            }
        };
        tokio::select! {
            biased;
            Some(udp_res) = recv_optional_udp(udp_video.as_ref(), &mut udp_buf) => {
                if let Ok((len, src)) = udp_res
                    && let Some(udp) = udp_video.as_mut()
                {
                    handle_udp_packet(
                        udp,
                        src,
                        &mut udp_buf[..len],
                        &mut fec,
                        &mut pending,
                        previous,
                        &mut synchronized,
                        last_delivered_seq,
                        supports_rfi,
                        default_codec,
                        default_hdr,
                        &mut delay_cc,
                        &feedback,
                        &mut last_request,
                        &mut rfi_pending_since,
                        &telemetry,
                    )?;
                    for _ in 1..MAX_UDP_DRAIN_BATCH {
                        match udp.try_recv_raw(&mut udp_buf) {
                            Ok((more_len, more_src)) => {
                                handle_udp_packet(
                                    udp,
                                    more_src,
                                    &mut udp_buf[..more_len],
                                    &mut fec,
                                    &mut pending,
                                    previous,
                                    &mut synchronized,
                                    last_delivered_seq,
                                    supports_rfi,
                                    default_codec,
                                    default_hdr,
                                    &mut delay_cc,
                                    &feedback,
                                    &mut last_request,
                                    &mut rfi_pending_since,
                                    &telemetry,
                                )?;
                            }
                            Err(_) => break,
                        }
                    }
                    if let Some(report) = delay_cc.poll_feedback(
                        std::time::Instant::now(),
                        telemetry.udp_video_active.load(Ordering::Relaxed),
                    ) {
                        let _ = feedback.try_send(ViewerFeedback::DelayReport(report));
                    }
                }
            }
            datagram = connection.read_datagram() => match datagram {
                Ok(bytes) => {
                    let (outcome, evicted) =
                        fec.push_datagram(&bytes, std::time::Instant::now(), previous)?;
                    if !matches!(outcome, PushOutcome::Ignored) {
                        telemetry
                            .quic_video_datagrams_recv
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    if let PushOutcome::Completed(frame) = outcome
                        && previous.is_none_or(|last| frame.sequence > last)
                    {
                        let (host_latency_us, codec, hdr) = decode_frame_latency_meta(
                            frame.host_latency_us,
                            default_codec,
                            default_hdr,
                        );
                        pending.entry(frame.sequence).or_insert(Picture {
                            codec,
                            hdr,
                            sequence: frame.sequence,
                            timestamp: frame.timestamp,
                            host_latency_us,
                            rfi_recovery: frame.rfi_recovery,
                            bytes: frame.bytes,
                        });
                    }
                    if evicted {
                        synchronized = false;
                        telemetry
                            .kf_req_fec_evicted
                            .fetch_add(1, Ordering::Relaxed);
                        let missing_seq = last_delivered_seq.map_or(0, |s| s.saturating_add(1));
                        request_recovery(
                            supports_rfi,
                            last_delivered_seq,
                            missing_seq,
                            &feedback,
                            &mut last_request,
                            &mut rfi_pending_since,
                        );
                    }
                }
                Err(error) if normal_close(&error) => return Ok(()),
                Err(error) => return Err(error.into()),
            },
            stream = connection.accept_uni(), if readers.len() < MAX_VIDEO_STREAMS as usize => match stream {
                Ok(stream) => { readers.spawn(picture(stream, default_codec, default_hdr)); }
                Err(error) if normal_close(&error) => return Ok(()),
                Err(error) => return Err(error.into()),
            },
            Some(result) = readers.join_next() => {
                match result?? {
                    Some(picture) if previous.is_none_or(|last| picture.sequence > last) => {
                        fec.mark_completed(picture.sequence);
                        pending.entry(picture.sequence).or_insert(picture);
                    }
                    Some(picture) => {
                        fec.mark_completed(picture.sequence);
                    }
                    None if connection.close_reason().is_some_and(|error| normal_close(&error)) => {
                        return Ok(());
                    }
                    None => {
                        telemetry
                            .kf_req_stream_error
                            .fetch_add(1, Ordering::Relaxed);
                        rfi_pending_since = None;
                        request_keyframe(&feedback, &mut last_request);
                    }
                }
            }
            _ = wait => {},
        }
        while let Some((&sequence, first)) = pending.first_key_value() {
            let starts_chain = inspect(first.codec, &first.bytes)?;
            let format_changed = first.codec != active_codec || first.hdr != active_hdr;
            let rfi_resync = !format_changed && first.rfi_recovery && last_delivered_seq.is_some();
            let contiguous =
                !format_changed && previous.and_then(|last| last.checked_add(1)) == Some(sequence);
            if !contiguous
                && !starts_chain
                && !rfi_resync
                && pending.len() < MAX_PENDING_REORDER_FRAMES
            {
                let since = missing_since.get_or_insert_with(Instant::now);
                if since.elapsed() < REORDER_TIMEOUT {
                    break;
                }
            }
            let picture = pending.pop_first().unwrap().1;
            missing_since = None;
            previous = Some(sequence);
            fec.advance_delivered(sequence);
            if if format_changed {
                starts_chain
            } else {
                (synchronized && contiguous) || starts_chain || rfi_resync
            } {
                if output
                    .try_send(ReceivedFrame {
                        codec: picture.codec,
                        hdr: picture.hdr,
                        rtp_timestamp: picture.timestamp,
                        host_latency_us: picture.host_latency_us,
                        rfi_recovery: picture.rfi_recovery,
                        bytes: picture.bytes.into(),
                    })
                    .is_ok()
                {
                    active_codec = picture.codec;
                    active_hdr = picture.hdr;
                    synchronized = true;
                    last_delivered_seq = Some(sequence);
                    rfi_pending_since = None;
                    continue;
                }
                telemetry.kf_req_output_full.fetch_add(1, Ordering::Relaxed);
                synchronized = false;
                rfi_pending_since = None;
                request_keyframe(&feedback, &mut last_request);
                continue;
            } else if synchronized {
                telemetry
                    .kf_req_reorder_timeout
                    .fetch_add(1, Ordering::Relaxed);
            }
            // Do not decode any inter-frame reference until an RFI recovery frame or keyframe arrives.
            synchronized = false;
            let missing_seq = last_delivered_seq.map_or(0, |s| s.saturating_add(1));
            request_recovery(
                supports_rfi,
                last_delivered_seq,
                missing_seq,
                &feedback,
                &mut last_request,
                &mut rfi_pending_since,
            );
        }
        let (expired, first_expired_seq) = fec.expire_with_first_seq(std::time::Instant::now());
        if expired > 0 {
            synchronized = false;
            telemetry.kf_req_fec_expired.fetch_add(1, Ordering::Relaxed);
            let missing_seq = first_expired_seq
                .unwrap_or_else(|| last_delivered_seq.map_or(0, |s| s.saturating_add(1)));
            request_recovery(
                supports_rfi,
                last_delivered_seq,
                missing_seq,
                &feedback,
                &mut last_request,
                &mut rfi_pending_since,
            );
        }
        if rfi_pending_since.is_some_and(|since| since.elapsed() >= RFI_FALLBACK_TIMEOUT) {
            rfi_pending_since = None;
            let _ = feedback.try_send(ViewerFeedback::Keyframe);
            last_request = Some(Instant::now());
        }
        publish_fec_telemetry(
            &fec,
            &telemetry,
            &feedback,
            &mut last_reported_fec,
            &mut last_fec_feedback,
        );
    }
}

fn request_recovery(
    supports_rfi: bool,
    last_delivered_seq: Option<u64>,
    first_lost_seq: u64,
    feedback: &mpsc::Sender<ViewerFeedback>,
    last_request: &mut Option<Instant>,
    rfi_pending_since: &mut Option<Instant>,
) {
    if supports_rfi && let Some(last_good_seq) = last_delivered_seq {
        if rfi_pending_since.is_none()
            && last_request.is_none_or(|sent| sent.elapsed() >= RFI_FALLBACK_TIMEOUT)
        {
            let _ = feedback.try_send(ViewerFeedback::Rfi {
                last_good_seq,
                first_lost_seq: first_lost_seq.max(last_good_seq.saturating_add(1)),
            });
            let now = Instant::now();
            *last_request = Some(now);
            *rfi_pending_since = Some(now);
        }
        return;
    }
    request_keyframe(feedback, last_request);
}

fn request_keyframe(feedback: &mpsc::Sender<ViewerFeedback>, last_request: &mut Option<Instant>) {
    if last_request.is_none_or(|sent| sent.elapsed() >= Duration::from_millis(120)) {
        let _ = feedback.try_send(ViewerFeedback::Keyframe);
        *last_request = Some(Instant::now());
    }
}

fn publish_fec_telemetry(
    fec: &FecReassembler,
    telemetry: &ViewerTransportTelemetry,
    feedback: &mpsc::Sender<ViewerFeedback>,
    last_reported: &mut FecReassemblerStats,
    last_sent: &mut Option<Instant>,
) {
    let stats = fec.stats();
    telemetry
        .fec_recovered_frames
        .store(stats.recovered_frames, Ordering::Relaxed);
    telemetry
        .fec_erased_frames
        .store(stats.erased_frames, Ordering::Relaxed);

    let delta_recovered_frames = stats
        .recovered_frames
        .saturating_sub(last_reported.recovered_frames);
    let delta_erased_frames = stats
        .erased_frames
        .saturating_sub(last_reported.erased_frames);
    let delta_recovered_shards = stats
        .recovered_shards
        .saturating_sub(last_reported.recovered_shards);
    let delta_data_shards = stats
        .completed_data_shards
        .saturating_sub(last_reported.completed_data_shards);

    let has_loss_event = delta_erased_frames > 0 || delta_recovered_frames > 0;
    let has_activity = has_loss_event || delta_data_shards > 0;
    if !has_activity {
        return;
    }

    let should_send = delta_erased_frames > 0
        || (delta_recovered_frames > 0
            && last_sent.is_none_or(|t| t.elapsed() >= FEC_RECOVERY_FEEDBACK_MIN_INTERVAL))
        || last_sent.is_none_or(|t| t.elapsed() >= FEC_FEEDBACK_INTERVAL);
    if !should_send {
        return;
    }

    let report = FecFeedbackReport {
        recovered_frames: delta_recovered_frames.min(u64::from(u16::MAX)) as u16,
        erased_frames: delta_erased_frames.min(u64::from(u16::MAX)) as u16,
        recovered_shards: delta_recovered_shards.min(u64::from(u16::MAX)) as u16,
        total_data_shards: delta_data_shards.min(u64::from(u16::MAX)) as u16,
    };
    if feedback.try_send(ViewerFeedback::FecReport(report)).is_ok() {
        *last_reported = stats;
        *last_sent = Some(Instant::now());
    }
}
