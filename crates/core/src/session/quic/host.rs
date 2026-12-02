use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant as StdInstant},
};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use quinn::crypto::rustls::QuicServerConfig;
use rustls::{
    crypto::ring::default_provider,
    pki_types::{CertificateDer, PrivateKeyDer},
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{Instant as TokioInstant, timeout},
};

use super::{
    aux_stream::{
        AuxFileConfig, AuxSender, accept_aux_loop, audio_send_loop, cursor_send_loop,
        recv_optional_aux, static_frame_send_loop,
    },
    aux_types::{
        AudioFrame, AudioSendQueue, ClipboardData, CursorUpdate, HOST_MIC_QUEUE_CAPACITY,
        MicFrameQueue, MicFrameReceiver, ReceivedFile, ReceivedFileBatch, SessionAuxiliary,
    },
    conn::{
        QuicConnection, QuicEndpoint, QuicRecvStream, QuicSendDatagramError, QuicSendStream,
        QuicWriteError,
    },
    protocol::{
        BITRATE_REQUEST, CAP_AUX_LZ4, CAP_DYNAMIC_FORMAT, DELAY_FEEDBACK, DELAY_FEEDBACK_SIZE,
        DisplayPreference, FEC_FEEDBACK, FEC_FEEDBACK_SIZE, FRAME_HEADER, HELLO_SIZE,
        INPUT_ONLY_PLACEHOLDER_FORMAT, INPUT_REQUEST, INPUT_SIZE, KEYFRAME_REQUEST,
        LOCAL_AUX_CAPABILITIES, RFI_REQUEST, RFI_REQUEST_SIZE, RFI_STREAM_LATENCY_FLAG,
        RecoveryRequest, StreamPreference, decode_bitrate_mbps, decode_delay_feedback,
        decode_fec_feedback, decode_rfi_request, encode_frame_latency_meta,
        encode_handshake_caps, format_packet_with_mode,
    },
    transport::{
        ALPN, CLOSE_NORMAL, CLOSE_REJECTED, CLOSE_RENEGOTIATE, CONNECT_TIMEOUT,
        DATAGRAM_SEND_BUFFER_SIZE, FRAME_EXPIRED, MAX_PACING_TARGET_BPS, MIN_PACING_TARGET_BPS,
        MinRttTracker, PacketPacer, TransportStats, VIDEO_WRITE_TIMEOUT,
        datagram_backlog_limit_bytes, default_target_bitrate_bps, endpoint, iroh_transport,
        normal_close, normal_read_close, transport,
    },
};
use crate::{
    Input,
    coherence::{CoherenceHostEvent, CoherenceViewerCommand},
    network::{
        self, Pairing,
        nat_relay::{IROH_ALPN, IrohHostConfig, TransportPath, build_iroh_endpoint},
    },
    session::{
        delay_cc::HostDelayState,
        fec,
        input_queue::{
            CoalescingInputReceiver, HostControlInput, HostInputSender, host_input_channel,
        },
        udp_video::{
            HostUdpVideoChannel, LanPathTracker, RAW_UDP_MAX_FEC_SHARD_SIZE, UdpVideoOffer,
        },
    },
    static_frame::StaticFrameBatch,
    ui_tree::UiTreeHandler,
    video::{AccessUnit, Format},
};

const MAX_FRAME_PACING_TIMEOUT: Duration = Duration::from_millis(500);

pub struct SessionHost {
    endpoint: QuicEndpoint,
    pairing: Pairing,
    certificate: CertificateDer<'static>,
    private_key: PrivateKeyDer<'static>,
    format: Option<Format>,
    view_only: bool,
    supports_rfi: bool,
    udp_video_enabled: bool,
    iroh_relay_url: Option<String>,
    ui_tree_handler: Option<UiTreeHandler>,
}

impl SessionHost {
    pub fn bind(address: SocketAddrV4, format: Format, view_only: bool) -> Result<Self> {
        format.validate()?;
        Self::bind_internal(address, Some(format), view_only)
    }

    pub fn bind_dynamic(address: SocketAddrV4, view_only: bool) -> Result<Self> {
        Self::bind_internal(address, None, view_only)
    }

    /// Binds an `iroh` host endpoint (MagicSock NAT traversal + UPnP + HTTPS 443 `iroh-relay`
    /// fallback + seamless mid-session direct upgrade).
    pub async fn bind_iroh(
        format: Format,
        view_only: bool,
        config: IrohHostConfig,
    ) -> Result<Self> {
        format.validate()?;
        let (pairing, certificate, private_key) = Pairing::identity()?;
        Self::bind_iroh_with_identity(
            pairing,
            certificate,
            private_key,
            Some(format),
            view_only,
            false,
            config,
        )
        .await
    }

    /// Dynamic-format variant of [`SessionHost::bind_iroh`].
    pub async fn bind_dynamic_iroh(view_only: bool, config: IrohHostConfig) -> Result<Self> {
        let (pairing, certificate, private_key) = Pairing::identity()?;
        Self::bind_iroh_with_identity(
            pairing,
            certificate,
            private_key,
            None,
            view_only,
            false,
            config,
        )
        .await
    }

    /// Spawns an `iroh` host listener that reuses this host's existing pairing code,
    /// format, and policy flags so remote NAT-traversed viewers authenticate against
    /// the same pairing code as LAN viewers.
    pub async fn bind_iroh_peer(&self, config: IrohHostConfig) -> Result<Self> {
        let mut peer = Self::bind_iroh_with_identity(
            self.pairing.clone(),
            self.certificate.clone(),
            self.private_key.clone_key(),
            self.format,
            self.view_only,
            self.supports_rfi,
            config,
        )
        .await?;
        peer.ui_tree_handler = self.ui_tree_handler.clone();
        Ok(peer)
    }

    pub fn with_ui_tree_handler(mut self, handler: Option<UiTreeHandler>) -> Self {
        self.ui_tree_handler = handler;
        self
    }

    pub fn with_rfi_support(mut self, supports_rfi: bool) -> Self {
        self.supports_rfi = supports_rfi;
        self
    }

    pub fn with_udp_video_enabled(mut self, enabled: bool) -> Self {
        self.udp_video_enabled = enabled;
        self
    }

    /// Returns this host's `iroh::EndpointId` string if bound on `iroh`.
    pub fn iroh_endpoint_id(&self) -> Option<String> {
        match &self.endpoint {
            QuicEndpoint::Iroh(ep) => Some(ep.id().to_string()),
            QuicEndpoint::Direct(_) => None,
        }
    }

    /// Returns the configured/active `iroh` relay URL if bound on `iroh`.
    pub fn iroh_relay_url(&self) -> Option<String> {
        match &self.endpoint {
            QuicEndpoint::Iroh(ep) => ep
                .addr()
                .relay_urls()
                .next()
                .map(|u| u.to_string())
                .or_else(|| self.iroh_relay_url.clone()),
            QuicEndpoint::Direct(_) => None,
        }
    }

    /// Returns local direct IP socket addresses bound by the `iroh` endpoint.
    pub fn iroh_direct_addrs(&self) -> Vec<SocketAddr> {
        match &self.endpoint {
            QuicEndpoint::Iroh(ep) => {
                let mut addrs: Vec<SocketAddr> = ep
                    .addr()
                    .ip_addrs()
                    .copied()
                    .filter(|addr| !addr.ip().is_unspecified() && addr.port() != 0)
                    .collect();
                if addrs.is_empty() {
                    for sock in ep.bound_sockets() {
                        if sock.port() == 0 {
                            continue;
                        }
                        let dialable = match sock {
                            SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
                                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, v4.port()))
                            }
                            SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
                                SocketAddr::V6(std::net::SocketAddrV6::new(
                                    std::net::Ipv6Addr::LOCALHOST,
                                    v6.port(),
                                    0,
                                    0,
                                ))
                            }
                            other => other,
                        };
                        if !addrs.contains(&dialable) {
                            addrs.push(dialable);
                        }
                    }
                }
                addrs
            }
            QuicEndpoint::Direct(_) => Vec::new(),
        }
    }

    /// Waits briefly for the `iroh` endpoint to connect to its home relay (no-op for LAN).
    pub async fn iroh_online(&self) {
        if let QuicEndpoint::Iroh(ep) = &self.endpoint {
            let _ = timeout(Duration::from_secs(3), ep.online()).await;
        }
    }

    pub fn transport_path(&self) -> TransportPath {
        match &self.endpoint {
            QuicEndpoint::Direct(ep) => TransportPath::Direct(
                ep.local_addr()
                    .unwrap_or_else(|_| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))),
            ),
            QuicEndpoint::Iroh(ep) => TransportPath::Iroh {
                endpoint_id: ep.id().to_string(),
                relay_url: self.iroh_relay_url(),
                is_direct: false,
            },
        }
    }

    fn build_server_config(
        certificate: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    ) -> Result<quinn::ServerConfig> {
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)?;
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let mut config =
            quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
        config.transport_config(transport(true));
        config.migration(false);
        Ok(config)
    }

    fn bind_internal(
        address: SocketAddrV4,
        format: Option<Format>,
        view_only: bool,
    ) -> Result<Self> {
        ensure!(
            network::is_allowed_ip(*address.ip()),
            "Use a private, shared VPN (100.64.0.0/10), link-local, or loopback IPv4 address."
        );
        let (pairing, certificate, key) = Pairing::identity()?;
        let config = Self::build_server_config(certificate.clone(), key.clone_key())?;
        let ep = endpoint(Some(config), address)?;
        Ok(Self {
            endpoint: QuicEndpoint::Direct(ep),
            pairing,
            certificate,
            private_key: key,
            format,
            view_only,
            supports_rfi: false,
            udp_video_enabled: true,
            iroh_relay_url: None,
            ui_tree_handler: None,
        })
    }

    async fn bind_iroh_with_identity(
        pairing: Pairing,
        certificate: CertificateDer<'static>,
        private_key: PrivateKeyDer<'static>,
        format: Option<Format>,
        view_only: bool,
        supports_rfi: bool,
        config: IrohHostConfig,
    ) -> Result<Self> {
        let ep = build_iroh_endpoint(
            config.relay_url.as_deref(),
            config.use_n0_defaults,
            vec![IROH_ALPN.to_vec()],
            config.secret_key_bytes,
            iroh_transport(true),
            config.force_relay_only,
        )
        .await?;
        Ok(Self {
            endpoint: QuicEndpoint::Iroh(ep),
            pairing,
            certificate,
            private_key,
            format,
            view_only,
            supports_rfi,
            udp_video_enabled: false,
            iroh_relay_url: config.relay_url,
            ui_tree_handler: None,
        })
    }

    pub fn address(&self) -> Result<SocketAddrV4> {
        match &self.endpoint {
            QuicEndpoint::Direct(ep) => match ep.local_addr()? {
                SocketAddr::V4(address) => Ok(address),
                _ => bail!("Expected an IPv4 QUIC endpoint."),
            },
            QuicEndpoint::Iroh(ep) => ep
                .bound_sockets()
                .into_iter()
                .find_map(|addr| match addr {
                    SocketAddr::V4(v4) => Some(v4),
                    SocketAddr::V6(_) => None,
                })
                .context("No IPv4 socket bound on iroh endpoint."),
        }
    }

    pub fn pairing_code(&self) -> String {
        self.pairing.code()
    }

    pub async fn accept_pending(&self) -> Result<PendingHostSession> {
        let (connection, local_ip, iroh_endpoint) = match &self.endpoint {
            QuicEndpoint::Direct(ep) => {
                let local_ip = match ep.local_addr()? {
                    SocketAddr::V4(address) => *address.ip(),
                    SocketAddr::V6(_) => Ipv4Addr::LOCALHOST,
                };
                let incoming = ep.accept().await.context("QUIC listener closed.")?;
                if !network::is_allowed_peer(incoming.remote_address()) {
                    incoming.refuse();
                    bail!(
                        "The QUIC peer must use a private, shared VPN, link-local, or loopback IPv4 address."
                    );
                }
                let raw = timeout(CONNECT_TIMEOUT, incoming).await??;
                (QuicConnection::Direct(raw), local_ip, None)
            }
            QuicEndpoint::Iroh(ep) => {
                let incoming = ep.accept().await.context("iroh listener closed.")?;
                let raw = timeout(CONNECT_TIMEOUT, incoming).await??;
                (
                    QuicConnection::Iroh(raw),
                    Ipv4Addr::LOCALHOST,
                    Some(ep.clone()),
                )
            }
        };

        let (reply, control, stream_preference) = timeout(CONNECT_TIMEOUT, async {
            let setup = async {
                let (reply, mut control) = connection.accept_bi().await?;
                let mut hello = [0; HELLO_SIZE];
                control.read_exact(&mut hello).await?;
                ensure!(
                    bool::from(hello[..24].ct_eq(self.pairing.secret())),
                    "Invalid pairing code."
                );
                let pref_bytes: [u8; 13] = hello[24..].try_into()?;
                let stream_preference = StreamPreference::decode(pref_bytes)?;
                Ok::<_, anyhow::Error>((reply, control, stream_preference))
            };
            match setup.await {
                Ok(parts) => Ok(parts),
                Err(error) => {
                    connection.close(CLOSE_REJECTED, b"pairing rejected");
                    Err(error)
                }
            }
        })
        .await??;

        Ok(PendingHostSession {
            connection,
            iroh_endpoint,
            local_ip,
            reply: Some(reply),
            control: Some(control),
            stream_preference,
            view_only: self.view_only,
            supports_rfi: self.supports_rfi,
            udp_video_enabled: self.udp_video_enabled,
            file_staging_dir: None,
            ui_tree_handler: self.ui_tree_handler.clone(),
            #[cfg(test)]
            udp_offer_port_override: None,
            #[cfg(test)]
            skip_handshake_caps_for_test: false,
            finished: false,
        })
    }

    pub async fn accept(&self) -> Result<HostSession> {
        let format = self.format.context(
            "SessionHost::accept requires a fixed format; use accept_pending with bind_dynamic.",
        )?;
        let pending = self.accept_pending().await?;
        pending.start(format).await
    }
}

pub struct PendingHostSession {
    connection: QuicConnection,
    iroh_endpoint: Option<iroh::Endpoint>,
    local_ip: Ipv4Addr,
    reply: Option<QuicSendStream>,
    control: Option<QuicRecvStream>,
    stream_preference: StreamPreference,
    view_only: bool,
    supports_rfi: bool,
    udp_video_enabled: bool,
    file_staging_dir: Option<PathBuf>,
    ui_tree_handler: Option<UiTreeHandler>,
    #[cfg(test)]
    udp_offer_port_override: Option<u16>,
    #[cfg(test)]
    skip_handshake_caps_for_test: bool,
    finished: bool,
}

impl PendingHostSession {
    pub fn peer_address(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    pub fn peer_iroh_endpoint_id(&self) -> Option<String> {
        self.connection.remote_iroh_endpoint_id()
    }

    pub fn display_preference(&self) -> Option<DisplayPreference> {
        self.stream_preference.display
    }

    pub fn stream_preference(&self) -> StreamPreference {
        self.stream_preference
    }

    /// Returns `true` when the connecting viewer requested zero-video (input + clipboard +
    /// file + KVM control only) session mode.
    pub fn is_input_only(&self) -> bool {
        self.stream_preference.input_only
    }

    pub fn with_rfi_support(mut self, supports_rfi: bool) -> Self {
        self.supports_rfi = supports_rfi;
        self
    }

    pub fn set_rfi_support(&mut self, supports_rfi: bool) {
        self.supports_rfi = supports_rfi;
    }

    pub fn with_udp_video_enabled(mut self, enabled: bool) -> Self {
        self.udp_video_enabled = enabled;
        self
    }

    pub fn with_file_staging_dir(mut self, staging_dir: Option<PathBuf>) -> Self {
        self.file_staging_dir = staging_dir;
        self
    }

    pub fn with_ui_tree_handler(mut self, handler: Option<UiTreeHandler>) -> Self {
        self.ui_tree_handler = handler;
        self
    }

    #[cfg(test)]
    pub(super) fn with_udp_offer_port_override(mut self, port: u16) -> Self {
        self.udp_offer_port_override = Some(port);
        self
    }

    #[cfg(test)]
    pub(super) fn with_skip_handshake_caps_for_test(mut self, skip: bool) -> Self {
        self.skip_handshake_caps_for_test = skip;
        self
    }

    pub async fn start(self, format: Format) -> Result<HostSession> {
        self.start_with_receive_dir(format, None).await
    }

    pub async fn start_with_receive_dir(
        self,
        format: Format,
        receive_dir: Option<PathBuf>,
    ) -> Result<HostSession> {
        self.start_with_options(format, None, receive_dir).await
    }

    pub async fn start_with_rfi_options(
        mut self,
        format: Format,
        view_only_override: Option<bool>,
        receive_dir: Option<PathBuf>,
        supports_rfi: bool,
    ) -> Result<HostSession> {
        self.supports_rfi = supports_rfi;
        self.start_with_options(format, view_only_override, receive_dir)
            .await
    }

    /// Starts a zero-video (input + clipboard + file + KVM control only) host session.
    /// Does not bind any UDP video socket or spawn video/audio/cursor transmit loops.
    pub async fn start_input_only(
        self,
        view_only_override: Option<bool>,
        receive_dir: Option<PathBuf>,
    ) -> Result<HostSession> {
        self.start_with_options_internal(
            INPUT_ONLY_PLACEHOLDER_FORMAT,
            view_only_override,
            receive_dir,
            true,
        )
        .await
    }

    pub async fn start_with_options(
        self,
        format: Format,
        view_only_override: Option<bool>,
        receive_dir: Option<PathBuf>,
    ) -> Result<HostSession> {
        let input_only = self.stream_preference.input_only;
        self.start_with_options_internal(format, view_only_override, receive_dir, input_only)
            .await
    }

    async fn start_with_options_internal(
        mut self,
        format: Format,
        view_only_override: Option<bool>,
        receive_dir: Option<PathBuf>,
        input_only: bool,
    ) -> Result<HostSession> {
        format.validate()?;
        let effective_view_only = view_only_override.unwrap_or(self.view_only);
        let mut reply = self
            .reply
            .take()
            .context("Pending session already started.")?;
        let control = self
            .control
            .take()
            .context("Pending session already started.")?;

        let (udp_video, udp_offer) = if !input_only
            && self.udp_video_enabled
            && let SocketAddr::V4(peer_v4) = self.connection.remote_address()
        {
            match HostUdpVideoChannel::bind(self.local_ip, *peer_v4.ip(), self.supports_rfi) {
                Ok((channel, offer)) => {
                    #[cfg(test)]
                    let offer = if let Some(port) = self.udp_offer_port_override {
                        UdpVideoOffer {
                            udp_port: port,
                            ..offer
                        }
                    } else {
                        offer
                    };
                    (Some(channel), offer)
                }
                Err(_) => (
                    None,
                    UdpVideoOffer {
                        udp_port: 0,
                        session_id: [0; 8],
                        key: [0; 32],
                        supports_rfi: self.supports_rfi,
                    },
                ),
            }
        } else {
            (
                None,
                UdpVideoOffer {
                    udp_port: 0,
                    session_id: [0; 8],
                    key: [0; 32],
                    supports_rfi: self.supports_rfi,
                },
            )
        };

        let udp_video_active = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::active_handle)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let udp_tx_bytes = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::tx_bytes_handle)
            .unwrap_or_else(|| Arc::new(AtomicU64::new(0)));
        let udp_tx_packets = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::tx_packets_handle)
            .unwrap_or_else(|| Arc::new(AtomicU64::new(0)));
        let gso_batches_sent = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::gso_batches_sent_handle)
            .unwrap_or_else(|| Arc::new(AtomicU64::new(0)));
        let gso_fallback_active = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::gso_fallback_active_handle)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let udp_dropped_frames = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::dropped_frames_handle)
            .unwrap_or_else(|| Arc::new(AtomicU64::new(0)));
        let udp_recovery_requested = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::recovery_requested_handle)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

        reply.set_priority(10)?;
        reply
            .write_all(&format_packet_with_mode(
                format,
                !effective_view_only,
                input_only,
            ))
            .await?;
        if !input_only {
            reply.write_all(&udp_offer.encode()).await?;
        }
        #[cfg(test)]
        let send_caps = !self.skip_handshake_caps_for_test;
        #[cfg(not(test))]
        let send_caps = true;
        if send_caps {
            reply
                .write_all(&encode_handshake_caps(LOCAL_AUX_CAPABILITIES))
                .await?;
        }
        reply.finish()?;
        self.finished = true;
        let default_bitrate_bps = default_target_bitrate_bps(format);
        let initial_bitrate_bps = self
            .stream_preference
            .target_bitrate_mbps
            .map(|mbps| u64::from(mbps).saturating_mul(1_000_000))
            .unwrap_or(default_bitrate_bps)
            .clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS);
        let target_bitrate_bps = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::target_bitrate_bps_handle)
            .unwrap_or_else(|| Arc::new(AtomicU64::new(initial_bitrate_bps)));
        let udp_lan_mode = udp_video
            .as_ref()
            .map(HostUdpVideoChannel::lan_mode_handle)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        target_bitrate_bps.store(initial_bitrate_bps, Ordering::Relaxed);
        let now = StdInstant::now();
        let telemetry = Arc::new(HostTransportTelemetry {
            min_rtt: MinRttTracker::default(),
            dropped_frames: AtomicU64::new(0),
            udp_dropped_frames,
            udp_recovery_requested,
            fec_recovered_frames: AtomicU64::new(0),
            fec_erased_frames: AtomicU64::new(0),
            default_bitrate_bps,
            target_bitrate_bps,
            udp_lan_mode,
            lan_tracker: StdMutex::new(LanPathTracker::default()),
            adaptive_fec: StdMutex::new(fec::AdaptiveFecController::new(now)),
            udp_video_active,
            udp_tx_bytes,
            udp_tx_packets,
            gso_batches_sent,
            gso_fallback_active,
            quic_video_datagrams_sent: AtomicU64::new(0),
            delay_state: StdMutex::new(HostDelayState::default()),
            pending_recovery: StdMutex::new(None),
            supports_rfi: self.supports_rfi && !input_only,
        });
        let (incoming, input) = host_input_channel();
        let (requests, feedback) = mpsc::channel(1);
        let (aux_tx, aux_rx) = mpsc::channel(64);
        let (cursor_tx, cursor_rx) = watch::channel(None);
        let (static_frame_tx, static_frame_rx) = watch::channel(None);
        let audio_queue = AudioSendQueue::new();
        let mic_queue = (!effective_view_only && !input_only)
            .then(|| MicFrameQueue::new(HOST_MIC_QUEUE_CAPACITY));
        let worker = tokio::spawn(read_input(
            self.connection.clone(),
            control,
            effective_view_only,
            incoming,
            requests.clone(),
            telemetry.clone(),
        ));
        let staging_dir = self
            .file_staging_dir
            .take()
            .or_else(|| receive_dir.clone())
            .map(|dir| Arc::new(StdMutex::new(dir)));
        let file_config = AuxFileConfig {
            receive_dir,
            staging_dir,
            allow_drop_batch: !effective_view_only,
            allow_clipboard_batch: !effective_view_only,
        };
        let peer_aux_caps = Arc::new(AtomicU64::new(0));
        let ui_tree_handler = self.ui_tree_handler.take();
        let aux_worker = tokio::spawn(accept_aux_loop(
            self.connection.clone(),
            !effective_view_only,
            false,
            file_config,
            aux_tx,
            None,
            mic_queue.clone(),
            ui_tree_handler,
            peer_aux_caps.clone(),
        ));
        let (cursor_worker, static_frame_worker, audio_worker) = if input_only {
            drop(cursor_rx);
            drop(static_frame_rx);
            (None, None, None)
        } else {
            (
                Some(tokio::spawn(cursor_send_loop(
                    self.connection.clone(),
                    cursor_rx,
                ))),
                Some(tokio::spawn(static_frame_send_loop(
                    self.connection.clone(),
                    static_frame_rx,
                ))),
                Some(tokio::spawn(audio_send_loop(
                    self.connection.clone(),
                    audio_queue.clone(),
                ))),
            )
        };
        let guard = Arc::new(HostConnectionGuard {
            connection: self.connection.clone(),
            _iroh_endpoint: self.iroh_endpoint.take(),
        });
        Ok(HostSession {
            video: HostVideoSender {
                _guard: guard.clone(),
                connection: self.connection.clone(),
                udp_video,
                requests,
                cursor: cursor_tx,
                static_frame: static_frame_tx,
                audio: audio_queue,
                peer_aux_caps,
                telemetry,
                pacer: PacketPacer::new(initial_bitrate_bps, now),
                #[cfg(windows)]
                pacing_timer: super::windows_runtime::PacingTimer::new(now),
                previous: None,
                format,
                input_only,
            },
            inputs: HostInputReceiver {
                _guard: guard,
                worker,
                aux_worker,
                cursor_worker,
                static_frame_worker,
                audio_worker,
                input,
                feedback,
                aux: Some(aux_rx),
                mic: mic_queue.map(MicFrameReceiver::new),
            },
        })
    }

    pub fn reject(mut self, reason: &[u8]) {
        self.finished = true;
        self.connection.close(CLOSE_REJECTED, reason);
    }
}

impl Drop for PendingHostSession {
    fn drop(&mut self) {
        if !self.finished {
            self.connection.close(CLOSE_REJECTED, b"session rejected");
        }
    }
}

#[derive(Debug)]
pub enum HostInput {
    Remote(Input),
    Keyframe,
    Bitrate(Option<u16>),
    Clipboard(ClipboardData),
    FileReceived(ReceivedFile),
    FileBatchReceived(ReceivedFileBatch),
    HostCursorEmbedded(bool),
    Control(crate::Control),
    MicState(bool),
    Coherence(CoherenceViewerCommand),
    Kvm(crate::kvm::KvmControlMessage),
}

struct HostConnectionGuard {
    connection: QuicConnection,
    _iroh_endpoint: Option<iroh::Endpoint>,
}

impl Drop for HostConnectionGuard {
    fn drop(&mut self) {
        self.connection.close(CLOSE_NORMAL, b"session ended");
    }
}

struct HostTransportTelemetry {
    min_rtt: MinRttTracker,
    dropped_frames: AtomicU64,
    udp_dropped_frames: Arc<AtomicU64>,
    udp_recovery_requested: Arc<AtomicBool>,
    fec_recovered_frames: AtomicU64,
    fec_erased_frames: AtomicU64,
    default_bitrate_bps: u64,
    target_bitrate_bps: Arc<AtomicU64>,
    udp_lan_mode: Arc<AtomicBool>,
    lan_tracker: StdMutex<LanPathTracker>,
    adaptive_fec: StdMutex<fec::AdaptiveFecController>,
    udp_video_active: Arc<AtomicBool>,
    udp_tx_bytes: Arc<AtomicU64>,
    udp_tx_packets: Arc<AtomicU64>,
    gso_batches_sent: Arc<AtomicU64>,
    gso_fallback_active: Arc<AtomicBool>,
    quic_video_datagrams_sent: AtomicU64,
    delay_state: StdMutex<HostDelayState>,
    pending_recovery: StdMutex<Option<RecoveryRequest>>,
    supports_rfi: bool,
}

impl HostTransportTelemetry {
    fn update_lan_mode(&self, lost_packets: Option<u64>, now: StdInstant) -> bool {
        let min_rtt = self.min_rtt.get();
        let erased_frames = self.fec_erased_frames.load(Ordering::Relaxed);
        let recovered_frames = self.fec_recovered_frames.load(Ordering::Relaxed);
        let delay_congested = self
            .delay_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delay_congested(now);
        let lan_mode = self
            .lan_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe(
                min_rtt,
                lost_packets,
                erased_frames,
                recovered_frames,
                delay_congested,
                now,
            );
        self.udp_lan_mode.store(lan_mode, Ordering::Release);
        lan_mode
    }

    fn sync_udp_recovery(&self, requests: &mpsc::Sender<()>) {
        if self.udp_recovery_requested.swap(false, Ordering::AcqRel) {
            self.record_keyframe_recovery();
            let _ = requests.try_send(());
        }
    }

    fn record_keyframe_recovery(&self) {
        let mut slot = self
            .pending_recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(RecoveryRequest::Keyframe);
    }

    fn record_rfi_recovery(&self, last_good_seq: u64, first_lost_seq: u64) {
        let mut slot = self
            .pending_recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match *slot {
            Some(RecoveryRequest::Keyframe) => {}
            Some(RecoveryRequest::InvalidateRefFrames {
                last_good_seq: prev_good,
                first_lost_seq: prev_lost,
            }) => {
                *slot = Some(RecoveryRequest::InvalidateRefFrames {
                    last_good_seq: prev_good.min(last_good_seq),
                    first_lost_seq: prev_lost.min(first_lost_seq),
                });
            }
            None => {
                *slot = Some(RecoveryRequest::InvalidateRefFrames {
                    last_good_seq,
                    first_lost_seq,
                });
            }
        }
    }

    fn take_recovery_request(&self) -> Option<RecoveryRequest> {
        if self.udp_recovery_requested.swap(false, Ordering::AcqRel) {
            self.record_keyframe_recovery();
        }
        self.pending_recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    fn keyframe_requested(&self) -> bool {
        if self.udp_recovery_requested.swap(false, Ordering::AcqRel) {
            self.record_keyframe_recovery();
        }
        matches!(
            *self
                .pending_recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            Some(RecoveryRequest::Keyframe)
        )
    }
}

enum DatagramSendOutcome {
    Sent,
    TimedOut,
    FallbackToStream,
}

pub struct HostVideoSender {
    _guard: Arc<HostConnectionGuard>,
    pub(super) connection: QuicConnection,
    pub(super) udp_video: Option<HostUdpVideoChannel>,
    requests: mpsc::Sender<()>,
    cursor: watch::Sender<Option<CursorUpdate>>,
    static_frame: watch::Sender<Option<StaticFrameBatch>>,
    audio: Arc<AudioSendQueue>,
    peer_aux_caps: Arc<AtomicU64>,
    telemetry: Arc<HostTransportTelemetry>,
    pacer: PacketPacer,
    #[cfg(windows)]
    pacing_timer: super::windows_runtime::PacingTimer,
    previous: Option<u64>,
    format: Format,
    input_only: bool,
}

impl HostVideoSender {
    pub fn peer_supports_aux_lz4(&self) -> bool {
        (self.peer_aux_caps.load(Ordering::Acquire) & CAP_AUX_LZ4) != 0
    }

    pub fn is_input_only(&self) -> bool {
        self.input_only
    }

    pub fn aux_sender(&self) -> AuxSender {
        AuxSender {
            connection: self.connection.clone(),
            cursor: (!self.input_only).then(|| self.cursor.clone()),
            audio: (!self.input_only).then(|| self.audio.clone()),
            mic: None,
            static_frame: (!self.input_only).then(|| self.static_frame.clone()),
            peer_aux_caps: self.peer_aux_caps.clone(),
        }
    }

    pub async fn send_kvm(&self, message: &crate::kvm::KvmControlMessage) -> Result<()> {
        self.aux_sender().send_kvm(message).await
    }

    pub fn send_cursor(&self, update: CursorUpdate) -> Result<()> {
        update.validate()?;
        self.cursor
            .send(Some(update))
            .map_err(|_| anyhow::anyhow!("Host cursor channel closed."))
    }

    pub fn send_static_frame(&self, batch: StaticFrameBatch) -> Result<()> {
        batch.validate()?;
        self.static_frame
            .send(Some(batch))
            .map_err(|_| anyhow::anyhow!("Host static frame channel closed."))
    }

    pub fn send_audio(&self, frame: AudioFrame) -> Result<()> {
        self.audio.push(frame)
    }

    pub fn peer_address(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    pub fn rtt(&self) -> Duration {
        let rtt = self.connection.rtt();
        self.telemetry.min_rtt.observe(rtt);
        rtt
    }

    pub fn transport_stats(&self) -> TransportStats {
        let stats = self.connection.stats();
        self.telemetry.min_rtt.observe(stats.path.rtt);
        let udp_tx_bytes = self.telemetry.udp_tx_bytes.load(Ordering::Relaxed);
        TransportStats {
            rx_bytes: stats.udp_rx.bytes,
            tx_bytes: stats.udp_tx.bytes.saturating_add(udp_tx_bytes),
            rtt: stats.path.rtt,
            lost_packets: stats.path.lost_packets,
        }
    }

    /// Returns whether the raw UDP video data plane has completed `UDP_HELLO` discovery
    /// and is actively carrying FEC video shards.
    pub fn udp_video_active(&self) -> bool {
        self.telemetry.udp_video_active.load(Ordering::Acquire)
    }

    /// Returns the viewer-reported one-way queuing delay in milliseconds on the raw UDP
    /// video channel (`0.0` if inactive or stale).
    pub fn queuing_delay_ms(&self) -> f32 {
        self.telemetry
            .delay_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queuing_delay_ms(StdInstant::now())
    }

    /// Returns the viewer-estimated receive bandwidth (bits/sec) on the raw UDP video
    /// channel (`0` if inactive or stale).
    pub fn estimated_bandwidth_bps(&self) -> u64 {
        self.telemetry
            .delay_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .estimated_bandwidth_bps(StdInstant::now())
    }

    /// Returns whether the delay-gradient controller currently detects sustained queuing
    /// congestion on the raw UDP video path.
    pub fn delay_congested(&self) -> bool {
        self.telemetry
            .delay_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delay_congested(StdInstant::now())
    }

    /// Returns whether this host session advertised RFI (Reference Frame Invalidation).
    pub fn supports_rfi(&self) -> bool {
        self.telemetry.supports_rfi
    }

    /// Consumes the latest pending recovery request (`Keyframe` or `InvalidateRefFrames`).
    pub fn take_recovery_request(&self) -> Option<RecoveryRequest> {
        self.telemetry.take_recovery_request()
    }

    /// Returns whether a full keyframe recovery request is currently pending.
    pub fn keyframe_requested(&self) -> bool {
        self.telemetry.keyframe_requested()
    }

    /// Returns total encrypted FEC shard packets sent over the raw UDP video socket.
    pub fn udp_video_packets_sent(&self) -> u64 {
        self.telemetry.udp_tx_packets.load(Ordering::Relaxed)
    }

    /// Returns total UDP GSO super-datagram batches sent on the raw UDP video socket.
    pub fn gso_batches_sent(&self) -> u64 {
        self.telemetry.gso_batches_sent.load(Ordering::Relaxed)
    }

    /// Returns whether UDP GSO was disabled at runtime in favor of per-packet fallback.
    pub fn gso_fallback_active(&self) -> bool {
        self.telemetry.gso_fallback_active.load(Ordering::Relaxed)
    }

    /// Returns total FEC shard datagrams sent over QUIC `send_datagram`.
    pub fn quic_video_datagrams_sent(&self) -> u64 {
        self.telemetry
            .quic_video_datagrams_sent
            .load(Ordering::Relaxed)
    }

    /// Returns the lowest non-zero RTT observed on this connection.
    pub fn min_rtt(&self) -> Option<Duration> {
        self.telemetry.min_rtt.observe(self.connection.rtt());
        self.telemetry.min_rtt.get()
    }

    /// Returns the number of bytes currently queued in QUIC's datagram send buffer.
    pub fn datagram_backlog_bytes(&self) -> usize {
        DATAGRAM_SEND_BUFFER_SIZE.saturating_sub(self.connection.datagram_send_buffer_space())
    }

    /// Returns cumulative QUIC congestion events recorded on this path.
    pub fn congestion_events(&self) -> u64 {
        self.connection.stats().path.congestion_events
    }

    /// Returns the current QUIC congestion window in bytes.
    pub fn congestion_window_bytes(&self) -> u64 {
        self.connection.stats().path.cwnd
    }

    /// Returns cumulative frames skipped on the host due to datagram backlog or timeout.
    pub fn dropped_frames(&self) -> u64 {
        self.telemetry.dropped_frames.load(Ordering::Relaxed)
            + self.telemetry.udp_dropped_frames.load(Ordering::Relaxed)
    }

    /// Returns cumulative frames recovered via 0-RTT RS FEC reported by the viewer.
    pub fn fec_recovered_frames(&self) -> u64 {
        self.telemetry.fec_recovered_frames.load(Ordering::Relaxed)
    }

    /// Returns cumulative unrecoverable FEC frames reported by the viewer.
    pub fn fec_erased_frames(&self) -> u64 {
        self.telemetry.fec_erased_frames.load(Ordering::Relaxed)
    }

    /// Returns the active adaptive FEC parity ratio (0.05..=0.50).
    pub fn fec_parity_ratio(&self) -> f32 {
        self.telemetry
            .adaptive_fec
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .parity_ratio()
    }

    /// Updates the target video bitrate (bits/sec) used by the application-layer packet
    /// pacer (2.5x target in ~8 ms, 160–256 KiB bursts for multi-block keyframes) and
    /// datagram backlog threshold.
    pub fn set_target_bitrate_bps(&self, bits_per_second: u64) {
        let clamped = bits_per_second.clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS);
        self.telemetry
            .target_bitrate_bps
            .store(clamped, Ordering::Relaxed);
    }

    pub fn supports_dynamic_format(&self) -> bool {
        (self.peer_aux_caps.load(Ordering::Acquire) & CAP_DYNAMIC_FORMAT) != 0
    }

    /// Updates the active stream format. Returns `true` if streaming can continue in-place
    /// (`false` when a codec/HDR change forced a legacy peer to close for renegotiation).
    pub fn set_format(&mut self, format: Format) -> bool {
        let format_changed = self.format.codec != format.codec || self.format.hdr != format.hdr;
        self.format = format;
        if format_changed && !self.supports_dynamic_format() {
            self.connection
                .close(CLOSE_RENEGOTIATE, b"stream format renegotiation");
            return false;
        }
        true
    }

    #[cfg(windows)]
    async fn sleep_pacing_until(&mut self, deadline: StdInstant, tokio_deadline: TokioInstant) {
        self.pacing_timer
            .sleep_until(deadline, tokio_deadline)
            .await;
    }

    #[cfg(not(windows))]
    async fn sleep_pacing_until(&mut self, _deadline: StdInstant, tokio_deadline: TokioInstant) {
        tokio::time::sleep_until(tokio_deadline).await;
    }

    async fn send_paced_datagram(
        &mut self,
        pkt: Bytes,
        frame_deadline: TokioInstant,
        pace: bool,
    ) -> Result<DatagramSendOutcome> {
        if pace {
            let now = StdInstant::now();
            let delay = self.pacer.take_or_delay(pkt.len(), now);
            if !delay.is_zero() {
                let wake_at = TokioInstant::now() + delay;
                if wake_at >= frame_deadline {
                    return Ok(DatagramSendOutcome::TimedOut);
                }
                self.sleep_pacing_until(now + delay, wake_at).await;
                self.pacer.consume_after_sleep(pkt.len(), StdInstant::now());
            }
        }

        let send_res = if self.connection.datagram_send_buffer_space() < pkt.len() {
            let remaining = frame_deadline.saturating_duration_since(TokioInstant::now());
            if remaining.is_zero() {
                return Ok(DatagramSendOutcome::TimedOut);
            }
            match timeout(remaining, self.connection.send_datagram_wait(pkt)).await {
                Ok(res) => res,
                Err(_) => return Ok(DatagramSendOutcome::TimedOut),
            }
        } else {
            self.connection.send_datagram(pkt)
        };

        match send_res {
            Ok(()) => Ok(DatagramSendOutcome::Sent),
            Err(
                QuicSendDatagramError::TooLarge
                | QuicSendDatagramError::Disabled
                | QuicSendDatagramError::UnsupportedByPeer,
            ) => Ok(DatagramSendOutcome::FallbackToStream),
            Err(QuicSendDatagramError::ConnectionLost(error)) => Err(error.into()),
        }
    }

    pub async fn send(&mut self, unit: &AccessUnit) -> Result<bool> {
        if self.input_only {
            return Ok(false);
        }
        self.telemetry.sync_udp_recovery(&self.requests);
        ensure!(
            self.previous.is_none_or(|last| unit.sequence > last),
            "Video sequence must increase."
        );
        if self.previous.and_then(|last| last.checked_add(1)) != Some(unit.sequence)
            && !unit.is_random_access()
            && !unit.is_rfi_recovery()
        {
            self.telemetry.record_keyframe_recovery();
            let _ = self.requests.try_send(());
            return Ok(false);
        }

        let now = StdInstant::now();
        let conn_stats = self.connection.stats();
        self.telemetry.min_rtt.observe(conn_stats.path.rtt);
        let parity_ratio = {
            let mut fec_ctrl = self
                .telemetry
                .adaptive_fec
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            fec_ctrl.observe_transport_sample(
                conn_stats.frame_tx.datagram,
                conn_stats.path.lost_packets,
                now,
            );
            fec_ctrl.parity_ratio()
        };

        let target_bps = self.telemetry.target_bitrate_bps.load(Ordering::Relaxed);
        let lan_mode = self
            .telemetry
            .update_lan_mode(Some(conn_stats.path.lost_packets), now);
        self.pacer.set_lan_mode(lan_mode, now);
        self.pacer.set_target_bitrate_bps(target_bps, now);

        let timestamp = unit.rtp_timestamp().unwrap_or_else(|| {
            unit.sequence.saturating_mul(90_000) / u64::from(self.format.frames_per_second)
        });
        let host_latency_us = encode_frame_latency_meta(
            unit.host_latency_us(),
            self.format.codec,
            self.format.hdr,
            self.supports_dynamic_format(),
        );
        let rfi_recovery = unit.is_rfi_recovery();

        // Primary independent data plane: encrypted raw UDP video channel (bypasses QUIC's
        // single-flow cwnd and ACK loop once authenticated UDP_HELLO has been received)
        // paced on the dedicated high-priority OS thread with UDP GSO batching.
        if let Some(udp) = self.udp_video.as_ref()
            && let Some(udp_peer) = udp.active_peer()
            && let Some(encoder) = fec::FecFrameEncoder::new(
                unit.sequence,
                timestamp,
                host_latency_us,
                unit.bytes(),
                RAW_UDP_MAX_FEC_SHARD_SIZE,
                parity_ratio,
            )?
            .map(|e| e.with_rfi_recovery(rfi_recovery))
        {
            let est_wire_bytes = (unit.bytes().len() as f64) * (1.0 + f64::from(parity_ratio));
            let paced_bytes_per_sec = self.pacer.rate_bytes_per_sec().max(1.0);
            let expected_pacing = Duration::from_secs_f64(est_wire_bytes / paced_bytes_per_sec);
            let frame_budget = VIDEO_WRITE_TIMEOUT
                .max(expected_pacing.saturating_add(Duration::from_millis(80)))
                .min(MAX_FRAME_PACING_TIMEOUT);
            let frame_deadline = now + frame_budget;
            let shards: Vec<Bytes> = encoder
                .data_shards()
                .chain(encoder.parity_shards())
                .collect();
            let evicted = udp.enqueue_frame(
                unit.sequence,
                udp_peer,
                shards,
                rfi_recovery,
                frame_deadline,
            );
            if evicted > 0 {
                self.telemetry
                    .dropped_frames
                    .fetch_add(evicted as u64, Ordering::Relaxed);
                self.telemetry.record_keyframe_recovery();
                let _ = self.requests.try_send(());
            }
            self.previous = Some(unit.sequence);
            return Ok(true);
        } else {
            // Transparent QUIC datagram fallback when raw UDP is unavailable or blocked.
            // Skip stale delta frames immediately when QUIC's datagram send queue already holds
            // more than ~2 frames of backlog, and request a fresh recovery keyframe instead of
            // building multi-hundred-ms queues.
            let backlog = self.datagram_backlog_bytes();
            let backlog_limit =
                datagram_backlog_limit_bytes(target_bps, self.format.frames_per_second);
            if !unit.is_random_access() && !rfi_recovery && backlog > backlog_limit {
                self.telemetry
                    .dropped_frames
                    .fetch_add(1, Ordering::Relaxed);
                self.telemetry.record_keyframe_recovery();
                let _ = self.requests.try_send(());
                return Ok(false);
            }

            // Fast 0-RTT path: stream systematic data shards immediately before computing
            // adaptive GF(2^8) Reed-Solomon parity shards (including multi-block keyframes).
            // Oversized frames or unsupported peers fall through seamlessly to uni streams.
            if let Some(max_dgram) = self.connection.max_datagram_size()
                && let Some(encoder) = fec::FecFrameEncoder::new(
                    unit.sequence,
                    timestamp,
                    host_latency_us,
                    unit.bytes(),
                    max_dgram,
                    parity_ratio,
                )?
                .map(|e| e.with_rfi_recovery(rfi_recovery))
            {
                let est_wire_bytes = (unit.bytes().len() as f64) * (1.0 + f64::from(parity_ratio));
                let paced_bytes_per_sec = self.pacer.rate_bytes_per_sec().max(1.0);
                let expected_pacing = Duration::from_secs_f64(est_wire_bytes / paced_bytes_per_sec);
                let frame_budget = VIDEO_WRITE_TIMEOUT
                    .max(expected_pacing.saturating_add(Duration::from_millis(80)))
                    .min(MAX_FRAME_PACING_TIMEOUT);
                let frame_deadline = TokioInstant::now() + frame_budget;
                let pace_frame = true;
                let mut fallback_to_stream = false;
                for pkt in encoder.data_shards().chain(encoder.parity_shards()) {
                    match self
                        .send_paced_datagram(pkt, frame_deadline, pace_frame)
                        .await?
                    {
                        DatagramSendOutcome::Sent => {
                            self.telemetry
                                .quic_video_datagrams_sent
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        DatagramSendOutcome::TimedOut => {
                            self.telemetry
                                .dropped_frames
                                .fetch_add(1, Ordering::Relaxed);
                            self.telemetry.record_keyframe_recovery();
                            let _ = self.requests.try_send(());
                            return Ok(false);
                        }
                        DatagramSendOutcome::FallbackToStream => {
                            fallback_to_stream = true;
                            break;
                        }
                    }
                }
                if !fallback_to_stream {
                    self.previous = Some(unit.sequence);
                    return Ok(true);
                }
            }
        }

        let Ok(opened) = timeout(VIDEO_WRITE_TIMEOUT, self.connection.open_uni()).await else {
            self.telemetry
                .dropped_frames
                .fetch_add(1, Ordering::Relaxed);
            self.telemetry.record_keyframe_recovery();
            let _ = self.requests.try_send(());
            return Ok(false);
        };
        let mut stream = opened?;
        let wire_latency_word = (host_latency_us & !RFI_STREAM_LATENCY_FLAG)
            | if rfi_recovery {
                RFI_STREAM_LATENCY_FLAG
            } else {
                0
            };
        let mut header = [0; FRAME_HEADER];
        header[..8].copy_from_slice(&unit.sequence.to_be_bytes());
        header[8..16].copy_from_slice(&timestamp.to_be_bytes());
        header[16..20].copy_from_slice(&wire_latency_word.to_be_bytes());
        let result = timeout(VIDEO_WRITE_TIMEOUT, async {
            stream.write_all(&header).await?;
            stream.write_chunk(unit.bytes().clone()).await?;
            stream.finish()?;
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if result.is_err() {
            stream.reset(FRAME_EXPIRED);
        }
        match result {
            Ok(Ok(())) => {
                self.previous = Some(unit.sequence);
                Ok(true)
            }
            Ok(Err(error))
                if error
                    .downcast_ref::<QuicWriteError>()
                    .is_some_and(QuicWriteError::is_frame_expired) =>
            {
                self.telemetry
                    .dropped_frames
                    .fetch_add(1, Ordering::Relaxed);
                self.telemetry.record_keyframe_recovery();
                let _ = self.requests.try_send(());
                Ok(false)
            }
            Ok(Err(error)) => Err(error),
            Err(_) => {
                self.telemetry
                    .dropped_frames
                    .fetch_add(1, Ordering::Relaxed);
                self.telemetry.record_keyframe_recovery();
                let _ = self.requests.try_send(());
                Ok(false)
            }
        }
    }
}

pub struct HostInputReceiver {
    _guard: Arc<HostConnectionGuard>,
    worker: JoinHandle<Result<()>>,
    aux_worker: JoinHandle<Result<()>>,
    cursor_worker: Option<JoinHandle<Result<()>>>,
    static_frame_worker: Option<JoinHandle<Result<()>>>,
    audio_worker: Option<JoinHandle<Result<()>>>,
    input: CoalescingInputReceiver<HostControlInput>,
    feedback: mpsc::Receiver<()>,
    aux: Option<mpsc::Receiver<SessionAuxiliary>>,
    mic: Option<MicFrameReceiver>,
}

impl HostInputReceiver {
    pub fn take_mic_receiver(&mut self) -> Option<MicFrameReceiver> {
        self.mic.take()
    }

    pub async fn next_input(&mut self) -> Result<Option<HostInput>> {
        loop {
            tokio::select! {
                biased;
                Some(()) = self.feedback.recv() => return Ok(Some(HostInput::Keyframe)),
                aux = recv_optional_aux(&mut self.aux), if self.aux.is_some() => {
                    if let Some(item) = aux {
                        match item {
                            SessionAuxiliary::Clipboard(data) => {
                                return Ok(Some(HostInput::Clipboard(data)));
                            }
                            SessionAuxiliary::FileReceived(file) => {
                                return Ok(Some(HostInput::FileReceived(file)));
                            }
                            SessionAuxiliary::FileBatchReceived(batch) => {
                                return Ok(Some(HostInput::FileBatchReceived(batch)));
                            }
                            SessionAuxiliary::HostCursorEmbedded(embedded) => {
                                return Ok(Some(HostInput::HostCursorEmbedded(embedded)));
                            }
                            SessionAuxiliary::Control(control) => {
                                return Ok(Some(HostInput::Control(control)));
                            }
                            SessionAuxiliary::MicState(enabled) => {
                                return Ok(Some(HostInput::MicState(enabled)));
                            }
                            SessionAuxiliary::CoherenceCommand(cmd) => {
                                return Ok(Some(HostInput::Coherence(cmd)));
                            }
                            SessionAuxiliary::Kvm(message) => {
                                return Ok(Some(HostInput::Kvm(message)));
                            }
                            SessionAuxiliary::Cursor(_)
                            | SessionAuxiliary::StaticFrame(_)
                            | SessionAuxiliary::CoherenceEvent(_) => {
                                continue;
                            }
                        }
                    }
                    self.aux = None;
                }
                event = self.input.recv() => return Ok(match event {
                    Some(HostControlInput::Remote(event)) => Some(HostInput::Remote(event)),
                    Some(HostControlInput::Bitrate(mbps)) => Some(HostInput::Bitrate(mbps)),
                    None => {
                        (&mut self.worker).await??;
                        None
                    }
                }),
            }
        }
    }
}

impl Drop for HostInputReceiver {
    fn drop(&mut self) {
        self.worker.abort();
        self.aux_worker.abort();
        if let Some(worker) = &self.cursor_worker {
            worker.abort();
        }
        if let Some(worker) = &self.static_frame_worker {
            worker.abort();
        }
        if let Some(worker) = &self.audio_worker {
            worker.abort();
        }
    }
}

pub struct HostSession {
    pub(super) video: HostVideoSender,
    inputs: HostInputReceiver,
}

impl HostSession {
    pub fn split(self) -> (HostVideoSender, HostInputReceiver) {
        (self.video, self.inputs)
    }

    pub fn is_input_only(&self) -> bool {
        self.video.is_input_only()
    }

    pub fn aux_sender(&self) -> AuxSender {
        self.video.aux_sender()
    }

    pub fn peer_supports_aux_lz4(&self) -> bool {
        self.video.peer_supports_aux_lz4()
    }

    pub async fn send_kvm(&self, message: &crate::kvm::KvmControlMessage) -> Result<()> {
        self.video.send_kvm(message).await
    }

    pub fn send_cursor(&self, update: CursorUpdate) -> Result<()> {
        self.video.send_cursor(update)
    }

    pub fn send_static_frame(&self, batch: StaticFrameBatch) -> Result<()> {
        self.video.send_static_frame(batch)
    }

    pub fn send_audio(&self, frame: AudioFrame) -> Result<()> {
        self.video.send_audio(frame)
    }

    pub async fn send_coherence_event(&self, event: &CoherenceHostEvent) -> Result<()> {
        self.aux_sender().send_coherence_event(event).await
    }

    pub fn take_mic_receiver(&mut self) -> Option<MicFrameReceiver> {
        self.inputs.take_mic_receiver()
    }

    pub fn peer_address(&self) -> SocketAddr {
        self.video.peer_address()
    }

    pub fn rtt(&self) -> Duration {
        self.video.rtt()
    }

    pub fn transport_stats(&self) -> TransportStats {
        self.video.transport_stats()
    }

    pub fn min_rtt(&self) -> Option<Duration> {
        self.video.min_rtt()
    }

    pub fn datagram_backlog_bytes(&self) -> usize {
        self.video.datagram_backlog_bytes()
    }

    pub fn congestion_events(&self) -> u64 {
        self.video.congestion_events()
    }

    pub fn congestion_window_bytes(&self) -> u64 {
        self.video.congestion_window_bytes()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.video.dropped_frames()
    }

    pub fn fec_recovered_frames(&self) -> u64 {
        self.video.fec_recovered_frames()
    }

    pub fn fec_erased_frames(&self) -> u64 {
        self.video.fec_erased_frames()
    }

    pub fn fec_parity_ratio(&self) -> f32 {
        self.video.fec_parity_ratio()
    }

    pub fn set_target_bitrate_bps(&self, bits_per_second: u64) {
        self.video.set_target_bitrate_bps(bits_per_second);
    }

    pub fn udp_video_active(&self) -> bool {
        self.video.udp_video_active()
    }

    pub fn queuing_delay_ms(&self) -> f32 {
        self.video.queuing_delay_ms()
    }

    pub fn estimated_bandwidth_bps(&self) -> u64 {
        self.video.estimated_bandwidth_bps()
    }

    pub fn delay_congested(&self) -> bool {
        self.video.delay_congested()
    }

    pub fn supports_rfi(&self) -> bool {
        self.video.supports_rfi()
    }

    pub fn take_recovery_request(&self) -> Option<RecoveryRequest> {
        self.video.take_recovery_request()
    }

    pub fn keyframe_requested(&self) -> bool {
        self.video.keyframe_requested()
    }

    pub fn udp_video_packets_sent(&self) -> u64 {
        self.video.udp_video_packets_sent()
    }

    pub fn gso_batches_sent(&self) -> u64 {
        self.video.gso_batches_sent()
    }

    pub fn gso_fallback_active(&self) -> bool {
        self.video.gso_fallback_active()
    }

    pub fn quic_video_datagrams_sent(&self) -> u64 {
        self.video.quic_video_datagrams_sent()
    }

    #[cfg(test)]
    pub fn set_format(&mut self, format: Format) -> bool {
        self.video.set_format(format)
    }

    pub async fn next_input(&mut self) -> Result<Option<HostInput>> {
        self.inputs.next_input().await
    }

    pub async fn send(&mut self, unit: &AccessUnit) -> Result<bool> {
        self.video.send(unit).await
    }
}

fn try_send_input(input: &HostInputSender<HostControlInput>, event: HostControlInput) -> bool {
    input.send(event)
}

fn try_send_move(input: &HostInputSender<HostControlInput>, event: Input) -> bool {
    input.send(HostControlInput::Remote(event))
}

async fn read_input(
    connection: QuicConnection,
    mut control: QuicRecvStream,
    view_only: bool,
    input: HostInputSender<HostControlInput>,
    feedback: mpsc::Sender<()>,
    telemetry: Arc<HostTransportTelemetry>,
) -> Result<()> {
    let mut buf = [0; 64];
    let mut filled = 0;
    let mut epoch = 0u64;
    let mut latest_movement = 0;
    let mut early = None;
    loop {
        tokio::select! {
            biased;
            read = control.read(&mut buf[filled..]) => {
                let count = match read {
                    Ok(Some(count)) => count,
                    Ok(None) => {
                        ensure!(filled == 0, "Truncated QUIC control message.");
                        return Ok(());
                    }
                    Err(error) if normal_read_close(&error) => return Ok(()),
                    Err(error) => return Err(error.into()),
                };
                filled += count;
                let mut offset = 0usize;
                while offset < filled {
                    let kind = buf[offset];
                    let msg_len = match kind {
                        KEYFRAME_REQUEST => 1,
                        BITRATE_REQUEST => 3,
                        INPUT_REQUEST => 1 + INPUT_SIZE,
                        FEC_FEEDBACK => 1 + FEC_FEEDBACK_SIZE,
                        DELAY_FEEDBACK => 1 + DELAY_FEEDBACK_SIZE,
                        RFI_REQUEST => 1 + RFI_REQUEST_SIZE,
                        _ => bail!("Unknown QUIC control message: {kind}."),
                    };
                    if filled - offset < msg_len {
                        break;
                    }
                    let msg = &buf[offset..offset + msg_len];
                    offset += msg_len;
                    match kind {
                        KEYFRAME_REQUEST => {
                            telemetry.record_keyframe_recovery();
                            let _ = feedback.try_send(());
                            telemetry
                                .adaptive_fec
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .record_keyframe_request(StdInstant::now());
                        }
                        DELAY_FEEDBACK => {
                            let report = decode_delay_feedback(&msg[1..])?;
                            let now = StdInstant::now();
                            telemetry
                                .delay_state
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .record_feedback(report, now);
                            let _ = telemetry.update_lan_mode(None, now);
                        }
                        RFI_REQUEST => {
                            let (last_good_seq, first_lost_seq) = decode_rfi_request(&msg[1..])?;
                            telemetry.record_rfi_recovery(last_good_seq, first_lost_seq);
                            telemetry
                                .adaptive_fec
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .record_keyframe_request(StdInstant::now());
                        }
                        BITRATE_REQUEST => {
                            let mbps = decode_bitrate_mbps(u16::from_be_bytes([msg[1], msg[2]]))?;
                            let bps = mbps
                                .map(|m| u64::from(m).saturating_mul(1_000_000))
                                .unwrap_or(telemetry.default_bitrate_bps)
                                .clamp(MIN_PACING_TARGET_BPS, MAX_PACING_TARGET_BPS);
                            telemetry.target_bitrate_bps.store(bps, Ordering::Relaxed);
                            if !try_send_input(&input, HostControlInput::Bitrate(mbps)) {
                                return Ok(());
                            }
                        }
                        FEC_FEEDBACK => {
                            let report = decode_fec_feedback(&msg[1..])?;
                            let now = StdInstant::now();
                            telemetry.min_rtt.observe(connection.rtt());
                            if report.recovered_frames > 0 {
                                telemetry.fec_recovered_frames.fetch_add(
                                    u64::from(report.recovered_frames),
                                    Ordering::Relaxed,
                                );
                            }
                            if report.erased_frames > 0 {
                                telemetry.fec_erased_frames.fetch_add(
                                    u64::from(report.erased_frames),
                                    Ordering::Relaxed,
                                );
                            }
                            telemetry
                                .adaptive_fec
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .record_viewer_feedback(
                                    report.recovered_frames,
                                    report.erased_frames,
                                    report.recovered_shards,
                                    report.total_data_shards,
                                    now,
                                );
                            let _ = telemetry.update_lan_mode(None, now);
                        }
                        INPUT_REQUEST => {
                            let packet = &msg[1..];
                            let length = usize::from(packet[0]);
                            ensure!(
                                (1..=INPUT_SIZE - 9).contains(&length),
                                "Invalid QUIC input length."
                            );
                            let parsed = Input::parse(&packet[9..9 + length])?;
                            let next = u64::from_be_bytes(packet[1..9].try_into()?);
                            ensure!(
                                !matches!(parsed, Input::Move(_)) && epoch.checked_add(1) == Some(next),
                                "Invalid ordered input."
                            );
                            epoch = next;
                            if !view_only && !try_send_input(&input, HostControlInput::Remote(parsed)) {
                                return Ok(());
                            }
                            if let Some((event_epoch, index, event)) = early {
                                if event_epoch <= epoch { early = None; }
                                if event_epoch == epoch && index > latest_movement && !view_only {
                                    if !try_send_move(&input, event) {
                                        return Ok(());
                                    }
                                    latest_movement = index;
                                }
                            }
                        }
                        _ => unreachable!(),
                    }
                }
                if offset > 0 {
                    buf.copy_within(offset..filled, 0);
                    filled -= offset;
                }
            }
            datagram = connection.read_datagram() => {
                let bytes = match datagram {
                    Ok(bytes) => bytes,
                    Err(error) if normal_close(&error) => return Ok(()),
                    Err(error) => return Err(error.into()),
                };
                if view_only || bytes.len() < 16 { continue; }
                let event_epoch = u64::from_be_bytes(bytes[..8].try_into()?);
                let index = u64::from_be_bytes(bytes[8..16].try_into()?);
                let Ok(event @ Input::Move(_)) = Input::parse(&bytes[16..]) else { continue };
                if event_epoch < epoch || index <= latest_movement { continue; }
                if event_epoch == epoch {
                    if !try_send_move(&input, event) {
                        return Ok(());
                    }
                    latest_movement = index;
                } else if early.is_none_or(|(_, previous, _)| previous < index) {
                    // A datagram can overtake its button press or release.
                    early = Some((event_epoch, index, event));
                }
            }
        }
    }
}
