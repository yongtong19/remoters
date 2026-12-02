use std::{
    collections::{HashMap, HashSet},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use remoters_core::{
    Control, HostDisplayDescriptor, Input,
    network::nat_relay::IrohHostConfig,
    session::{
        AudioFrame, AuxSender, CODEC_BIT_AV1, CODEC_BIT_H264, CODEC_BIT_HEVC, ClipboardData,
        CursorUpdate, FileTransferPurpose, HostInput, HostSession, HostVideoSender,
        PendingHostSession, ReceivedFile, RecoveryRequest, SessionHost, StaticFrameBatch,
        StreamPreference, TransportStats, default_file_staging_dir,
        webrtc::{
            IncomingWebRtcOffer, PendingWebRtcPeer, WebRtcAuxSender, WebRtcHostSession,
            WebRtcOfferError, WebRtcOfferFormat, WebRtcOfferRequest, WebRtcOfferResponse,
            verify_pairing_code,
        },
    },
    video::{AccessUnit, Codec, Format},
};
use tokio::{
    runtime::Builder,
    sync::{Notify, mpsc, oneshot, watch},
    task::JoinHandle as TokioJoinHandle,
    time::{self, Interval, MissedTickBehavior},
};
use xcap::Monitor;

use crate::{
    audio::{AudioSink, HostAudioCapture, MicSink},
    codec::{self, ABR_POLL_INTERVAL, AbrController, AbrSignal, Encoder, PeerRttBaseline},
    metrics::HostStats,
    platform::{
        NativeDesktop,
        display::{self, VirtualResolution, VirtualSpec},
    },
    privacy::{PrivacyScreenGuard, PrivacyTarget},
};

const PEER_VIDEO_QUEUE_CAPACITY: usize = 4;
/// Coalescing window for `HostInput::Keyframe` bursts across peers.
const KEYFRAME_COALESCE_WINDOW: Duration = Duration::from_millis(100);
/// Minimum interval between global recovery keyframes triggered on behalf of a
/// single congested/slow peer when healthy viewers are active.
const SLOW_PEER_RECOVERY_INTERVAL: Duration = Duration::from_secs(2);
/// Window during which a peer with recent queue drops is treated as congested.
const SLOW_PEER_CONGESTION_WINDOW: Duration = Duration::from_secs(2);
/// Clamped ~2-frame QUIC datagram backlog threshold (256–384 KiB) for ABR congestion
/// detection, keeping normal 4K 120 Hz keyframe bursts below threshold while staying
/// within 75% of the 512 KiB QUIC datagram send buffer.
const ABR_MIN_BACKLOG_THRESHOLD_BYTES: usize = 256 * 1024;
const ABR_MAX_BACKLOG_THRESHOLD_BYTES: usize = 384 * 1024;
/// Fast polling cadence for pending RFI recovery requests when the encoder
/// supports NVENC RFI, ensuring recovery triggers within <= 1 frame even on
/// static screens where keepalives only fire every 200 ms.
const RFI_POLL_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum HostControlMode {
    #[default]
    Collaborative = 0,
    SingleController = 1,
}

impl HostControlMode {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::SingleController,
            _ => Self::Collaborative,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum HostDisplayTarget {
    Fixed { display_id: u32, format: Format },
    Virtual(VirtualResolution),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostIrohInfo {
    pub endpoint_id: String,
    pub relay_url: Option<String>,
    pub direct_addrs: Vec<String>,
}

#[derive(Debug)]
pub enum HostEvent {
    PeersChanged {
        peers: Vec<SocketAddr>,
        controller: Option<SocketAddr>,
        active_format: Option<(u16, u16, u16)>,
    },
    IrohReady(HostIrohInfo),
    Clipboard(ClipboardData),
    ClipboardFiles(Vec<PathBuf>),
    FileReceived(ReceivedFile),
    FileDropDelivered(crate::platform::file_drop::DropDeliveryOutcome),
    Finished(Result<()>),
    Stopped,
}

/// Cloneable handle for feeding WebRTC offers (e.g. from the Server ControlHub WebSocket)
/// directly into a running [`Host`] without holding any outer controller mutex.
#[derive(Clone)]
pub struct WebRtcOfferSubmitter {
    code: String,
    tx: mpsc::Sender<IncomingWebRtcOffer>,
}

impl WebRtcOfferSubmitter {
    pub fn submit_offer(
        &self,
        request: WebRtcOfferRequest,
        peer_address: SocketAddr,
    ) -> std::result::Result<WebRtcOfferResponse, WebRtcOfferError> {
        if !verify_pairing_code(&self.code, &request.code) {
            return Err(WebRtcOfferError::forbidden("Invalid pairing code."));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let incoming = IncomingWebRtcOffer {
            peer_address,
            request,
            reply: reply_tx,
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let tx = self.tx.clone();
            handle.block_on(async move {
                match tokio::time::timeout(Duration::from_secs(15), async move {
                    tx.send(incoming)
                        .await
                        .map_err(|_| WebRtcOfferError::unavailable("Host is no longer sharing."))?;
                    reply_rx.await.map_err(|_| {
                        WebRtcOfferError::unavailable("Host closed before replying.")
                    })?
                })
                .await
                {
                    Ok(res) => res,
                    Err(_) => Err(WebRtcOfferError::unavailable(
                        "Timed out waiting for host WebRTC answer.",
                    )),
                }
            })
        } else {
            self.tx
                .blocking_send(incoming)
                .map_err(|_| WebRtcOfferError::unavailable("Host is no longer sharing."))?;
            reply_rx
                .blocking_recv()
                .map_err(|_| WebRtcOfferError::unavailable("Host closed before replying."))?
        }
    }
}

/// Thread-safe slot holding the active [`Host`]'s [`WebRtcOfferSubmitter`],
/// allowing [`crate::account_runtime::HostControlHandler`] implementations (such as the GUI
/// ControlHub WebSocket worker) to submit WS-relayed WebRTC offers without touching
/// UI state or holding any outer mutex while awaiting the host answer.
#[derive(Clone, Default)]
pub struct SharedWebRtcOfferSlot(Arc<StdMutex<Option<WebRtcOfferSubmitter>>>);

#[cfg_attr(not(test), allow(dead_code))]
impl SharedWebRtcOfferSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, submitter: Option<WebRtcOfferSubmitter>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = submitter;
    }

    pub fn get(&self) -> Option<WebRtcOfferSubmitter> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn submit_offer(
        &self,
        request: WebRtcOfferRequest,
        peer_address: SocketAddr,
    ) -> std::result::Result<WebRtcOfferResponse, WebRtcOfferError> {
        let Some(submitter) = self.get() else {
            return Err(WebRtcOfferError::unavailable(
                "Host is not currently sharing.",
            ));
        };
        submitter.submit_offer(request, peer_address)
    }
}

pub struct Host {
    pub address: SocketAddrV4,
    pub code: String,
    clipboard: mpsc::Sender<ClipboardData>,
    clipboard_files: mpsc::Sender<Vec<(String, PathBuf)>>,
    view_only: Arc<AtomicBool>,
    control_mode: Arc<AtomicU8>,
    privacy_screen: Arc<AtomicBool>,
    privacy_notify: Arc<Notify>,
    iroh_info: Arc<StdMutex<Option<HostIrohInfo>>>,
    iroh_config_tx: mpsc::Sender<IrohHostConfig>,
    webrtc_offer_tx: mpsc::Sender<IncomingWebRtcOffer>,
    _stop: oneshot::Sender<()>,
}

struct AbortTaskOnDrop(Option<TokioJoinHandle<()>>);

impl AbortTaskOnDrop {
    fn replace(&mut self, next: TokioJoinHandle<()>) {
        if let Some(prev) = self.0.replace(next) {
            prev.abort();
        }
    }
}

impl Drop for AbortTaskOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

fn iroh_host_config_matches(a: &IrohHostConfig, b: &IrohHostConfig) -> bool {
    a.relay_url == b.relay_url
        && a.use_n0_defaults == b.use_n0_defaults
        && a.secret_key_bytes == b.secret_key_bytes
        && a.force_relay_only == b.force_relay_only
}

fn extract_host_iroh_info(host: &SessionHost) -> Option<HostIrohInfo> {
    let endpoint_id = host.iroh_endpoint_id()?;
    let relay_url = host.iroh_relay_url();
    let direct_addrs = host
        .iroh_direct_addrs()
        .into_iter()
        .map(|addr| addr.to_string())
        .collect();
    Some(HostIrohInfo {
        endpoint_id,
        relay_url,
        direct_addrs,
    })
}

impl Host {
    pub fn send_clipboard(&self, data: ClipboardData) {
        let _ = self.clipboard.try_send(data);
    }

    pub fn send_clipboard_files(&self, files: Vec<(String, PathBuf)>) {
        let _ = self.clipboard_files.try_send(files);
    }

    #[allow(dead_code)]
    pub fn set_control_mode(&self, mode: HostControlMode) {
        self.control_mode.store(mode.as_u8(), Ordering::Release);
    }

    pub fn set_view_only(&self, enabled: bool) {
        self.view_only.store(enabled, Ordering::Release);
    }

    pub fn set_privacy_screen(&self, enabled: bool) {
        self.privacy_screen.store(enabled, Ordering::Release);
        self.privacy_notify.notify_one();
    }

    #[allow(dead_code)]
    pub fn privacy_screen_enabled(&self) -> bool {
        self.privacy_screen.load(Ordering::Acquire)
    }

    pub fn iroh_info(&self) -> Option<HostIrohInfo> {
        self.iroh_info
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn configure_iroh(&self, config: IrohHostConfig) {
        let _ = self.iroh_config_tx.try_send(config);
    }

    pub fn webrtc_offer_submitter(&self) -> WebRtcOfferSubmitter {
        WebRtcOfferSubmitter {
            code: self.code.clone(),
            tx: self.webrtc_offer_tx.clone(),
        }
    }

    #[allow(dead_code)]
    pub fn start(
        address: SocketAddrV4,
        view_only: bool,
        control_mode: HostControlMode,
        privacy_screen: bool,
        target: HostDisplayTarget,
        event: impl Fn(HostEvent) + Send + 'static,
    ) -> Result<Self> {
        Self::start_with_iroh(
            address,
            view_only,
            control_mode,
            privacy_screen,
            target,
            None,
            event,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_iroh(
        address: SocketAddrV4,
        view_only: bool,
        control_mode: HostControlMode,
        privacy_screen: bool,
        target: HostDisplayTarget,
        initial_iroh: Option<IrohHostConfig>,
        event: impl Fn(HostEvent) + Send + 'static,
    ) -> Result<Self> {
        match target {
            HostDisplayTarget::Fixed { format, .. } => format.validate()?,
            HostDisplayTarget::Virtual(VirtualResolution::Fixed(spec)) => {
                codec::virtual_format(spec.width, spec.height, spec.fps as u16)?;
            }
            HostDisplayTarget::Virtual(VirtualResolution::Adaptive) => {}
        }
        let runtime = Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .build()?;
        let active_monitor_bounds: Arc<StdMutex<Option<(i32, i32, u32, u32)>>> =
            Arc::new(StdMutex::new(None));
        let ui_tree_bounds = Arc::clone(&active_monitor_bounds);
        let ui_tree_handler = crate::platform::ui_tree::host_ui_tree_handler(Arc::new(move || {
            *ui_tree_bounds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }));
        let host = {
            let _entered = runtime.enter();
            SessionHost::bind_dynamic(address, view_only)
                .with_context(|| format!("Could not listen on {address}."))?
                .with_ui_tree_handler(Some(ui_tree_handler))
        };
        let address = host.address()?;
        let code = host.pairing_code();
        let preview_display_id = match target {
            HostDisplayTarget::Fixed { display_id, .. } => Some(display_id),
            HostDisplayTarget::Virtual(_) => None,
        };
        let webrtc_signaling = {
            let _entered = runtime.enter();
            crate::webrtc_http::start_signaling_server(address, code.clone(), preview_display_id)
        };
        crate::clipboard::cleanup_stale_staging();
        let (clipboard, mut outgoing_clipboard) = mpsc::channel::<ClipboardData>(16);
        let (clipboard_files, mut outgoing_clipboard_files) =
            mpsc::channel::<Vec<(String, PathBuf)>>(8);
        let (drop_outcome_tx, mut drop_outcome_rx) =
            mpsc::channel::<crate::platform::file_drop::DropDeliveryOutcome>(16);
        let view_only_state = Arc::new(AtomicBool::new(view_only));
        let worker_view_only = view_only_state.clone();
        let control_mode_state = Arc::new(AtomicU8::new(control_mode.as_u8()));
        let worker_control_mode = control_mode_state.clone();
        let privacy_screen_state = Arc::new(AtomicBool::new(privacy_screen));
        let worker_privacy_screen = privacy_screen_state.clone();
        let privacy_notify = Arc::new(Notify::new());
        let worker_privacy_notify = privacy_notify.clone();
        let iroh_info_state: Arc<StdMutex<Option<HostIrohInfo>>> = Arc::new(StdMutex::new(None));
        let worker_iroh_info = iroh_info_state.clone();
        let (iroh_config_tx, mut iroh_config_rx) = mpsc::channel::<IrohHostConfig>(8);
        if let Some(cfg) = initial_iroh {
            let _ = iroh_config_tx.try_send(cfg);
        }
        let (webrtc_offer_tx, unified_webrtc_rx) = mpsc::channel::<IncomingWebRtcOffer>(16);
        let http_forward_tx = webrtc_offer_tx.clone();
        let event_arc: Arc<StdMutex<Box<dyn Fn(HostEvent) + Send>>> =
            Arc::new(StdMutex::new(Box::new(event)));
        let event = {
            let e = Arc::clone(&event_arc);
            move |ev: HostEvent| {
                let guard = e.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                guard(ev);
            }
        };
        let (stop, mut stopped) = oneshot::channel();
        thread::Builder::new()
            .name("lan-host".into())
            .spawn(move || {
                runtime.block_on(async {
                    let (_webrtc_http_server, _http_forward_guard) = match webrtc_signaling {
                        Some((server, mut http_rx)) => {
                            let fwd = tokio::spawn(async move {
                                while let Some(offer) = http_rx.recv().await {
                                    if http_forward_tx.send(offer).await.is_err() {
                                        break;
                                    }
                                }
                            });
                            (Some(server), AbortTaskOnDrop(Some(fwd)))
                        }
                        None => (None, AbortTaskOnDrop(None)),
                    };
                    let mut webrtc_rx = Some(unified_webrtc_rx);
                    let webrtc_candidates =
                        crate::webrtc_http::collect_candidate_ipv4s(*address.ip());
                    #[cfg(target_os = "linux")]
                    let mut wayland_portal =
                        if crate::platform::wayland_portal::is_wayland_session()
                            && !matches!(target, HostDisplayTarget::Virtual(_))
                        {
                            match crate::platform::wayland_portal::WaylandPortalSession::open(
                                !view_only,
                            )
                            .await
                            {
                                Ok(portal) => Some(Arc::new(portal)),
                                Err(error) => {
                                    eprintln!("Wayland portal unavailable at startup: {error:#}");
                                    None
                                }
                            }
                        } else {
                            None
                        };

                    let mut active: Option<ActiveBroadcast> = None;
                    let mut next_peer_id: u64 = 1;
                    let (attached_tx, mut attached_rx) =
                        mpsc::channel::<ConcurrentAttachOutcome>(16);
                    // Run `host.accept_pending()` on its own task so 60fps video sends inside
                    // `tokio::select!` never cancel an in-flight QUIC/TLS handshake mid-flight.
                    let (pending_tx, mut pending_rx) =
                        mpsc::channel::<Result<PendingHostSession>>(16);
                    let lan_host = Arc::new(host);
                    let lan_accept_host = Arc::clone(&lan_host);
                    let lan_pending_tx = pending_tx.clone();
                    let accept_task = tokio::spawn(async move {
                        loop {
                            let accepted = lan_accept_host.accept_pending().await;
                            if lan_pending_tx.send(accepted).await.is_err() {
                                break;
                            }
                        }
                    });

                    // Optional `iroh` NAT-traversal & HTTPS-relay peer listener reusing the
                    // exact same pairing identity and feeding into `pending_tx`. Direct LAN
                    // QUIC connections above remain a completely untouched fast path.
                    let (iroh_ready_tx, mut iroh_ready_rx) = mpsc::channel::<HostIrohInfo>(8);
                    let iroh_manager_host = Arc::clone(&lan_host);
                    let iroh_pending_tx = pending_tx.clone();
                    let iroh_manager_task = tokio::spawn(async move {
                        let mut current_cfg: Option<IrohHostConfig> = None;
                        let mut iroh_accept_guard = AbortTaskOnDrop(None);
                        let mut iroh_online_guard = AbortTaskOnDrop(None);
                        while let Some(cfg) = iroh_config_rx.recv().await {
                            if current_cfg
                                .as_ref()
                                .is_some_and(|prev| iroh_host_config_matches(prev, &cfg))
                            {
                                continue;
                            }
                            match iroh_manager_host.bind_iroh_peer(cfg.clone()).await {
                                Ok(iroh_host) => {
                                    let iroh_host = Arc::new(iroh_host);
                                    current_cfg = Some(cfg);
                                    if let Some(info) = extract_host_iroh_info(&iroh_host) {
                                        *worker_iroh_info
                                            .lock()
                                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                            Some(info.clone());
                                        let _ = iroh_ready_tx.try_send(info);
                                    }
                                    let online_host = Arc::clone(&iroh_host);
                                    let online_info_state = Arc::clone(&worker_iroh_info);
                                    let online_ready_tx = iroh_ready_tx.clone();
                                    iroh_online_guard.replace(tokio::spawn(async move {
                                        online_host.iroh_online().await;
                                        if let Some(updated) = extract_host_iroh_info(&online_host)
                                        {
                                            let changed = {
                                                let mut guard = online_info_state
                                                    .lock()
                                                    .unwrap_or_else(|poisoned| {
                                                        poisoned.into_inner()
                                                    });
                                                if guard.as_ref() != Some(&updated) {
                                                    *guard = Some(updated.clone());
                                                    true
                                                } else {
                                                    false
                                                }
                                            };
                                            if changed {
                                                let _ = online_ready_tx.try_send(updated);
                                            }
                                        }
                                    }));
                                    let accept_host = Arc::clone(&iroh_host);
                                    let tx = iroh_pending_tx.clone();
                                    iroh_accept_guard.replace(tokio::spawn(async move {
                                        loop {
                                            let accepted = accept_host.accept_pending().await;
                                            if tx.send(accepted).await.is_err() {
                                                break;
                                            }
                                        }
                                    }));
                                }
                                Err(error) => {
                                    eprintln!("Could not bind iroh peer listener: {error:#}");
                                }
                            }
                        }
                    });

                    loop {
                        if let Some(broadcast) = active.as_mut() {
                            tokio::select! {
                                biased;
                                _ = &mut stopped => {
                                    teardown_broadcast(
                                        &mut active,
                                        #[cfg(target_os = "linux")]
                                        &mut wayland_portal,
                                    )
                                    .await;
                                    break;
                                }
                                _ = worker_privacy_notify.notified() => {
                                    let enabled = worker_privacy_screen.load(Ordering::Acquire);
                                    broadcast.sync_privacy_screen(enabled);
                                }
                                Some(info) = iroh_ready_rx.recv() => {
                                    event(HostEvent::IrohReady(info));
                                }
                                accepted = pending_rx.recv() => {
                                    let Some(accepted) = accepted else {
                                        teardown_broadcast(
                                            &mut active,
                                            #[cfg(target_os = "linux")]
                                            &mut wayland_portal,
                                        )
                                        .await;
                                        break;
                                    };
                                    match accepted {
                                        Ok(pending) => {
                                            if pending.is_input_only() {
                                                spawn_input_only_kvm_peer(
                                                    pending,
                                                    worker_view_only.clone(),
                                                    Arc::clone(&event_arc),
                                                    drop_outcome_tx.clone(),
                                                );
                                                continue;
                                            }
                                            let pref = pending.stream_preference();
                                            if !viewer_supports_active_format(broadcast.format, pref) {
                                                let existing_caps: Vec<(u8, bool, bool)> = broadcast
                                                    .peers
                                                    .values()
                                                    .map(|p| {
                                                        (
                                                            p.supported_codecs,
                                                            p.hdr_allowed,
                                                            p.is_webrtc,
                                                        )
                                                    })
                                                    .collect();
                                                let downgraded = resolve_common_downgraded_format(
                                                    broadcast.format,
                                                    &existing_caps,
                                                    pref,
                                                    codec::host_supported_codec_mask(),
                                                );
                                                let mut ok = false;
                                                if let Some((target_format, common_codecs)) =
                                                    downgraded
                                                {
                                                    match broadcast
                                                        .downgrade_format_for_peer(
                                                            target_format,
                                                            common_codecs,
                                                            #[cfg(target_os = "linux")]
                                                            wayland_portal.as_ref(),
                                                        )
                                                        .await
                                                    {
                                                        Ok(actual) => {
                                                            ok = viewer_supports_active_format(
                                                                actual, pref,
                                                            );
                                                        }
                                                        Err(err) => {
                                                            eprintln!(
                                                                "Could not auto-downgrade active stream format for incoming peer: {err:#}"
                                                            );
                                                            if broadcast.media.is_none() {
                                                                pending.reject(
                                                                    b"active stream format unsupported",
                                                                );
                                                                teardown_broadcast(
                                                                    &mut active,
                                                                    #[cfg(target_os = "linux")]
                                                                    &mut wayland_portal,
                                                                )
                                                                .await;
                                                                emit_empty_peers(&event);
                                                                event(HostEvent::Finished(Err(
                                                                    err,
                                                                )));
                                                                continue;
                                                            }
                                                        }
                                                    }
                                                }
                                                if !ok {
                                                    pending.reject(
                                                        b"active stream format unsupported",
                                                    );
                                                    continue;
                                                }
                                            }
                                            let mode = HostControlMode::from_u8(
                                                worker_control_mode.load(Ordering::Acquire),
                                            );
                                            let effective_view_only =
                                                worker_view_only.load(Ordering::Acquire);
                                            let (can_control, becomes_controller) =
                                                resolve_new_peer_access(
                                                    effective_view_only,
                                                    mode,
                                                    broadcast.controller_id.is_some(),
                                                );
                                            let peer_view_only = !can_control;
                                            let peer_id = next_peer_id;
                                            next_peer_id += 1;
                                            if becomes_controller {
                                                broadcast.set_controller_id(Some(peer_id));
                                            }
                                            broadcast.pending_attaches.insert(peer_id);
                                            let format = broadcast.format;
                                            let supports_rfi = broadcast.supports_rfi();
                                            let peer_supported_codecs = pref.supported_codecs;
                                            let peer_hdr_allowed = pref.hdr;
                                            let tx = attached_tx.clone();
                                            tokio::spawn(async move {
                                                let addr = pending.peer_address();
                                                let receive_dir = (!peer_view_only)
                                                    .then(crate::clipboard::remote_receive_dir);
                                                let staging_dir = (!peer_view_only)
                                                    .then(default_file_staging_dir);
                                                match pending
                                                    .with_file_staging_dir(staging_dir)
                                                    .start_with_rfi_options(
                                                        format,
                                                        Some(peer_view_only),
                                                        receive_dir,
                                                        supports_rfi,
                                                    )
                                                    .await
                                                {
                                                    Ok(session) => {
                                                        let _ = tx
                                                            .send(ConcurrentAttachOutcome::Attached(
                                                                PeerAttached {
                                                                    peer_id,
                                                                    addr,
                                                                    can_control,
                                                                    supported_codecs:
                                                                        peer_supported_codecs,
                                                                    hdr_allowed: peer_hdr_allowed,
                                                                    is_webrtc: false,
                                                                    session: PeerSession::Quic(
                                                                        session,
                                                                    ),
                                                                },
                                                            ))
                                                            .await;
                                                    }
                                                    Err(error) => {
                                                        eprintln!(
                                                            "Failed to start concurrent viewer {addr}: {error:#}"
                                                        );
                                                        let _ = tx
                                                            .send(ConcurrentAttachOutcome::Failed(
                                                                peer_id,
                                                            ))
                                                            .await;
                                                    }
                                                }
                                            });
                                        }
                                        Err(error) => {
                                            eprintln!("Accept failed during active broadcast: {error:#}");
                                        }
                                    }
                                }
                                webrtc_offer = recv_optional_webrtc(&mut webrtc_rx) => {
                                    match webrtc_offer {
                                        Some(incoming) => {
                                            let mode = HostControlMode::from_u8(
                                                worker_control_mode.load(Ordering::Acquire),
                                            );
                                            handle_active_webrtc_offer(
                                                incoming,
                                                broadcast,
                                                *address.ip(),
                                                &webrtc_candidates,
                                                worker_view_only.load(Ordering::Acquire),
                                                mode,
                                                &mut next_peer_id,
                                                &event,
                                            )
                                            .await;
                                        }
                                        None => {
                                            webrtc_rx = None;
                                        }
                                    }
                                }
                                Some(outcome) = attached_rx.recv() => {
                                    match outcome {
                                        ConcurrentAttachOutcome::Attached(attached) => {
                                            broadcast.pending_attaches.remove(&attached.peer_id);
                                            if broadcast.controller_id.is_none()
                                                && attached.can_control
                                            {
                                                broadcast.set_controller_id(Some(attached.peer_id));
                                            }
                                            broadcast.add_peer(attached);
                                            broadcast.emit_peers(&event);
                                        }
                                        ConcurrentAttachOutcome::Failed(failed_peer_id) => {
                                            broadcast.pending_attaches.remove(&failed_peer_id);
                                            if broadcast.controller_id == Some(failed_peer_id) {
                                                broadcast.set_controller_id(None);
                                            }
                                            if broadcast.peers.is_empty()
                                                && broadcast.pending_attaches.is_empty()
                                            {
                                                teardown_broadcast(
                                                    &mut active,
                                                    #[cfg(target_os = "linux")]
                                                    &mut wayland_portal,
                                                )
                                                .await;
                                                emit_empty_peers(&event);
                                                event(HostEvent::Finished(Ok(())));
                                                while attached_rx.try_recv().is_ok() {}
                                            }
                                        }
                                    }
                                }
                                // Prioritize encoded video fanout ahead of inbound peer input events
                                // so high-rate mouse-drag bursts never delay `encoder.units` or trigger
                                // encoder queue overflow / forced IDR keyframes.
                                encoded = broadcast
                                    .media
                                    .as_mut()
                                    .expect("broadcast media is present while active")
                                    .encoder
                                    .units
                                    .recv() => {
                                    match encoded {
                                        Some(Ok(unit)) => {
                                            broadcast.fanout_video(unit);
                                        }
                                        Some(Err(error)) => {
                                            teardown_broadcast(
                                                &mut active,
                                                #[cfg(target_os = "linux")]
                                                &mut wayland_portal,
                                            )
                                            .await;
                                            emit_empty_peers(&event);
                                            event(HostEvent::Finished(Err(error)));
                                            while attached_rx.try_recv().is_ok() {}
                                        }
                                        None => {
                                            teardown_broadcast(
                                                &mut active,
                                                #[cfg(target_os = "linux")]
                                                &mut wayland_portal,
                                            )
                                            .await;
                                            emit_empty_peers(&event);
                                            event(HostEvent::Finished(Err(anyhow::anyhow!(
                                                "The desktop encoder stopped."
                                            ))));
                                            while attached_rx.try_recv().is_ok() {}
                                        }
                                    }
                                }
                                Some(peer_event) = broadcast.peer_events_rx.recv() => {
                                    match peer_event {
                                        PeerEvent::Input(peer_id, input) => {
                                            let mode = HostControlMode::from_u8(
                                                worker_control_mode.load(Ordering::Acquire),
                                            );
                                            let peer_can_control = broadcast
                                                .peers
                                                .get(&peer_id)
                                                .is_some_and(|peer| peer.can_control);
                                            let allow_control = allows_peer_input(
                                                worker_view_only.load(Ordering::Acquire),
                                                mode,
                                                broadcast.controller_id,
                                                peer_id,
                                                peer_can_control,
                                            );
                                            match input {
                                                HostInput::Remote(remote) => {
                                                    if allow_control {
                                                        broadcast.clear_peer_control_revoked(peer_id);
                                                        if let Err(error) =
                                                            broadcast.apply_remote_input(remote)
                                                        {
                                                            eprintln!("Remote input error from peer {peer_id}: {error:#}");
                                                        }
                                                    } else if peer_can_control {
                                                        broadcast.notify_peer_control_revoked(
                                                            peer_id,
                                                            "Host switched to view-only or another controller took control.",
                                                        );
                                                    }
                                                }
                                                HostInput::Keyframe => {
                                                    broadcast.handle_peer_recovery_request(
                                                        peer_id,
                                                        RecoveryRequest::Keyframe,
                                                        Instant::now(),
                                                    );
                                                }
                                                HostInput::Bitrate(mbps) => {
                                                    if allow_control {
                                                        let next_bps = broadcast
                                                            .abr
                                                            .set_manual_override(
                                                                mbps,
                                                                Instant::now(),
                                                            );
                                                        broadcast.apply_target_bitrate(next_bps);
                                                    } else {
                                                        // Restore peer pacer bitrate if a rejected
                                                        // BITRATE_REQUEST touched its transport state.
                                                        broadcast.sync_pacer_bitrate(
                                                            broadcast.abr.applied_bps(),
                                                        );
                                                    }
                                                }
                                                HostInput::Clipboard(data) => {
                                                    if allow_control {
                                                        event(HostEvent::Clipboard(data));
                                                    }
                                                }
                                                HostInput::FileReceived(file) => {
                                                    if allow_control {
                                                        event(HostEvent::FileReceived(file));
                                                    }
                                                }
                                                HostInput::FileBatchReceived(batch) => {
                                                    if allow_control {
                                                        match batch.purpose {
                                                            FileTransferPurpose::Clipboard => {
                                                                let top_paths = batch.top_level_paths();
                                                                if !top_paths.is_empty() {
                                                                    event(HostEvent::ClipboardFiles(
                                                                        top_paths,
                                                                    ));
                                                                }
                                                            }
                                                            FileTransferPurpose::Drop { point } => {
                                                                let monitor_bounds = broadcast
                                                                    .media()
                                                                    .monitor_bounds;
                                                                let top_paths = batch.top_level_paths();
                                                                let staging_dir =
                                                                    batch.staging_dir.clone();
                                                                let tx = drop_outcome_tx.clone();
                                                                tokio::task::spawn_blocking(move || {
                                                                    crate::clipboard::cleanup_stale_staging();
                                                                    match crate::platform::file_drop::deliver_drop_batch(
                                                                        &top_paths,
                                                                        &staging_dir,
                                                                        point,
                                                                        monitor_bounds,
                                                                    ) {
                                                                        Ok(outcome) => {
                                                                            let _ = tx.blocking_send(outcome);
                                                                        }
                                                                        Err(err) => {
                                                                            eprintln!(
                                                                                "Failed to deliver dropped files: {err:#}"
                                                                            );
                                                                        }
                                                                    }
                                                                });
                                                            }
                                                        }
                                                    }
                                                }
                                                HostInput::HostCursorEmbedded(embedded) => {
                                                    if allow_control {
                                                        broadcast
                                                            .media()
                                                            .encoder
                                                            .cursor_control()
                                                            .set_embedded(embedded);
                                                        broadcast.trigger_immediate_idr(
                                                            Instant::now(),
                                                            "cursor_mode",
                                                        );
                                                    }
                                                }
                                                HostInput::Control(Control::SwitchDisplay {
                                                    display_id,
                                                }) => {
                                                    if allows_display_switch(
                                                        worker_view_only.load(Ordering::Acquire),
                                                        mode,
                                                        broadcast.controller_id,
                                                        peer_id,
                                                        peer_can_control,
                                                    ) {
                                                        let privacy_enabled = worker_privacy_screen
                                                            .load(Ordering::Acquire);
                                                        broadcast.switch_display(
                                                            &display_id,
                                                            privacy_enabled,
                                                            &event,
                                                        );
                                                        if let Some(bounds) = broadcast
                                                            .media()
                                                            .monitor_bounds
                                                        {
                                                            *active_monitor_bounds
                                                                .lock()
                                                                .unwrap_or_else(|e| e.into_inner()) =
                                                                Some(bounds);
                                                        }
                                                        if let Some(ctrl) =
                                                            broadcast.coherence.as_ref()
                                                        {
                                                            ctrl.refresh_now();
                                                        }
                                                    }
                                                }
                                                HostInput::Control(
                                                    Control::HostDisplays { .. }
                                                    | Control::ControlStatus { .. },
                                                ) => {}
                                                HostInput::MicState(enabled) => {
                                                    if allow_control {
                                                        broadcast
                                                            .set_peer_mic_enabled(peer_id, enabled);
                                                    }
                                                }
                                                HostInput::Coherence(cmd) => {
                                                    broadcast.handle_coherence_command(
                                                        peer_id,
                                                        allow_control,
                                                        cmd,
                                                        Arc::clone(&active_monitor_bounds),
                                                    );
                                                }
                                                HostInput::Kvm(message) => {
                                                    let privacy_enabled = worker_privacy_screen
                                                        .load(Ordering::Acquire);
                                                    broadcast.handle_kvm_message(
                                                        peer_id,
                                                        allow_control,
                                                        message,
                                                        privacy_enabled,
                                                        &event,
                                                    );
                                                    if let Some(media) = broadcast.media.as_ref()
                                                        && let Some(bounds) = media.monitor_bounds
                                                    {
                                                        *active_monitor_bounds
                                                            .lock()
                                                            .unwrap_or_else(|e| e.into_inner()) =
                                                            Some(bounds);
                                                    }
                                                }
                                            }
                                        }
                                        PeerEvent::Recovery(peer_id, req) => {
                                            broadcast.handle_peer_recovery_request(
                                                peer_id,
                                                req,
                                                Instant::now(),
                                            );
                                        }
                                        PeerEvent::Closed(peer_id, result) => {
                                            let sidecar_teardown =
                                                broadcast.sidecar.on_peer_disconnected(peer_id);
                                            let Some((remaining, was_controller)) =
                                                broadcast.remove_peer(peer_id)
                                            else {
                                                continue;
                                            };
                                            if was_controller {
                                                let _ = broadcast.apply_remote_input(Input::Release);
                                            }
                                            if remaining == 0
                                                && broadcast.pending_attaches.is_empty()
                                            {
                                                teardown_broadcast(
                                                    &mut active,
                                                    #[cfg(target_os = "linux")]
                                                    &mut wayland_portal,
                                                )
                                                .await;
                                                emit_empty_peers(&event);
                                                event(HostEvent::Finished(result));
                                                while attached_rx.try_recv().is_ok() {}
                                            } else if remaining == 0 {
                                                // A downgraded replacement/joining viewer is still completing its handshake.
                                                broadcast.emit_peers(&event);
                                            } else {
                                                if let Some(outcome) = sidecar_teardown {
                                                    if broadcast
                                                        .virtual_display_id
                                                        .map(display::format_display_id)
                                                        .as_deref()
                                                        == Some(outcome.removed_display_id.as_str())
                                                    {
                                                        broadcast.virtual_display_id = None;
                                                    }
                                                    let privacy_enabled = worker_privacy_screen
                                                        .load(Ordering::Acquire);
                                                    broadcast.switch_display(
                                                        &outcome.restore_display_id,
                                                        privacy_enabled,
                                                        &event,
                                                    );
                                                }
                                                broadcast.emit_peers(&event);
                                            }
                                        }
                                    }
                                }
                                Some(data) = outgoing_clipboard.recv(), if !worker_view_only.load(Ordering::Acquire) => {
                                    broadcast.send_clipboard(data);
                                }
                                Some(files) = outgoing_clipboard_files.recv(), if !worker_view_only.load(Ordering::Acquire) => {
                                    broadcast.send_clipboard_files(files);
                                }
                                Some(outcome) = drop_outcome_rx.recv() => {
                                    event(HostEvent::FileDropDelivered(outcome));
                                }
                                _ = broadcast.abr_tick.tick() => {
                                    broadcast.poll_abr_and_recovery(Instant::now());
                                }
                            }
                            continue;
                        }

                        // Idle state: no viewers connected yet. Wait for the first viewer (QUIC or WebRTC).
                        while attached_rx.try_recv().is_ok() {}
                        let first_viewer = tokio::select! {
                            _ = &mut stopped => break,
                            Some(info) = iroh_ready_rx.recv() => {
                                event(HostEvent::IrohReady(info));
                                continue;
                            }
                            accepted = pending_rx.recv() => match accepted {
                                Some(result) => FirstViewer::Quic(result),
                                None => break,
                            },
                            incoming = recv_optional_webrtc(&mut webrtc_rx) => match incoming {
                                Some(offer) => FirstViewer::WebRtc(offer),
                                None => {
                                    webrtc_rx = None;
                                    continue;
                                }
                            },
                        };
                        while outgoing_clipboard.try_recv().is_ok() {}
                        while outgoing_clipboard_files.try_recv().is_ok() {}
                        #[cfg(target_os = "linux")]
                        if crate::platform::wayland_portal::is_wayland_session()
                            && !matches!(target, HostDisplayTarget::Virtual(_))
                            && wayland_portal
                                .as_ref()
                                .is_none_or(|portal| portal.closed_reason().is_some())
                            && let Ok(portal) =
                                crate::platform::wayland_portal::WaylandPortalSession::open(
                                    !view_only,
                                )
                                .await
                        {
                            wayland_portal = Some(Arc::new(portal));
                        }
                        match first_viewer {
                            FirstViewer::Quic(Ok(pending)) => {
                                if pending.is_input_only() {
                                    spawn_input_only_kvm_peer(
                                        pending,
                                        worker_view_only.clone(),
                                        Arc::clone(&event_arc),
                                        drop_outcome_tx.clone(),
                                    );
                                    continue;
                                }
                                let mode = HostControlMode::from_u8(
                                    worker_control_mode.load(Ordering::Acquire),
                                );
                                let privacy_enabled = worker_privacy_screen.load(Ordering::Acquire);
                                let peer_id = next_peer_id;
                                next_peer_id += 1;
                                let init = tokio::select! {
                                    _ = &mut stopped => break,
                                    res = start_first_broadcast(
                                        pending,
                                        peer_id,
                                        target,
                                        worker_view_only.clone(),
                                        mode,
                                        worker_control_mode.clone(),
                                        privacy_enabled,
                                        #[cfg(target_os = "linux")]
                                        &mut wayland_portal,
                                    ) => res,
                                };
                                match init {
                                    Ok(mut broadcast) => {
                                        if let Some(bounds) = broadcast.media().monitor_bounds {
                                            *active_monitor_bounds
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner()) = Some(bounds);
                                        }
                                        // Reconcile any live toggle that raced with handshake setup.
                                        broadcast.sync_privacy_screen(
                                            worker_privacy_screen.load(Ordering::Acquire),
                                        );
                                        broadcast.emit_peers(&event);
                                        active = Some(broadcast);
                                    }
                                    Err(error) => {
                                        emit_empty_peers(&event);
                                        event(HostEvent::Finished(Err(error)));
                                    }
                                }
                            }
                            FirstViewer::Quic(Err(error)) => {
                                event(HostEvent::Finished(Err(error)));
                            }
                            FirstViewer::WebRtc(incoming) => {
                                let pending = match crate::webrtc_http::parse_webrtc_offer(
                                    incoming.peer_address,
                                    &incoming.request,
                                ) {
                                    Ok(pending) => pending,
                                    Err(err) => {
                                        let _ = incoming.reply.send(Err(err));
                                        continue;
                                    }
                                };
                                let mode = HostControlMode::from_u8(
                                    worker_control_mode.load(Ordering::Acquire),
                                );
                                let privacy_enabled = worker_privacy_screen.load(Ordering::Acquire);
                                let peer_id = next_peer_id;
                                next_peer_id += 1;
                                let init = tokio::select! {
                                    _ = &mut stopped => break,
                                    res = start_first_webrtc_broadcast(
                                        pending,
                                        *address.ip(),
                                        &webrtc_candidates,
                                        peer_id,
                                        target,
                                        worker_view_only.clone(),
                                        mode,
                                        worker_control_mode.clone(),
                                        privacy_enabled,
                                        #[cfg(target_os = "linux")]
                                        &mut wayland_portal,
                                    ) => res,
                                };
                                match init {
                                    Ok((answer_sdp, format, can_control, mut broadcast)) => {
                                        broadcast.sync_privacy_screen(
                                            worker_privacy_screen.load(Ordering::Acquire),
                                        );
                                        broadcast.emit_peers(&event);
                                        let _ = incoming.reply.send(Ok(WebRtcOfferResponse {
                                            sdp: answer_sdp,
                                            format: WebRtcOfferFormat::from_format(format),
                                            can_control,
                                        }));
                                        active = Some(broadcast);
                                    }
                                    Err(error) => {
                                        let _ = incoming.reply.send(Err(
                                            WebRtcOfferError::unavailable(format!("{error:#}")),
                                        ));
                                        emit_empty_peers(&event);
                                        event(HostEvent::Finished(Err(error)));
                                    }
                                }
                            }
                        }
                    }
                    accept_task.abort();
                    iroh_manager_task.abort();
                    event(HostEvent::Stopped);
                });
            })?;
        Ok(Self {
            address,
            code,
            clipboard,
            clipboard_files,
            view_only: view_only_state,
            control_mode: control_mode_state,
            privacy_screen: privacy_screen_state,
            privacy_notify,
            iroh_info: iroh_info_state,
            iroh_config_tx,
            webrtc_offer_tx,
            _stop: stop,
        })
    }
}

fn emit_empty_peers(event: &impl Fn(HostEvent)) {
    event(HostEvent::PeersChanged {
        peers: Vec::new(),
        controller: None,
        active_format: None,
    });
}

enum FirstViewer {
    Quic(Result<PendingHostSession>),
    WebRtc(IncomingWebRtcOffer),
}

async fn recv_optional_webrtc(
    rx: &mut Option<mpsc::Receiver<IncomingWebRtcOffer>>,
) -> Option<IncomingWebRtcOffer> {
    match rx.as_mut() {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_active_webrtc_offer(
    incoming: IncomingWebRtcOffer,
    broadcast: &mut ActiveBroadcast,
    bind_ip: Ipv4Addr,
    candidates: &[Ipv4Addr],
    host_view_only: bool,
    mode: HostControlMode,
    next_peer_id: &mut u64,
    event: &impl Fn(HostEvent),
) {
    if let Err(err) = crate::webrtc_http::check_active_broadcast_compatible(
        broadcast.format,
        &incoming.request.sdp,
    ) {
        let _ = incoming.reply.send(Err(err));
        return;
    }
    let effective_view_only = host_view_only || incoming.request.view_only;
    let (can_control, becomes_controller) =
        resolve_new_peer_access(effective_view_only, mode, broadcast.controller_id.is_some());
    let addr = incoming.peer_address;
    let pending = PendingWebRtcPeer::new(incoming.request.sdp, addr, StreamPreference::default())
        .with_view_only(incoming.request.view_only)
        .with_ice_servers(incoming.request.ice_servers)
        .with_allow_public_peers(incoming.request.allow_public_peers);
    match pending
        .start(bind_ip, candidates, broadcast.format, !can_control)
        .await
    {
        Ok((answer_sdp, session)) => {
            let peer_id = *next_peer_id;
            *next_peer_id += 1;
            if becomes_controller {
                broadcast.set_controller_id(Some(peer_id));
            }
            broadcast.add_peer(PeerAttached {
                peer_id,
                addr,
                can_control,
                supported_codecs: codec_bit(broadcast.format.codec),
                hdr_allowed: false,
                is_webrtc: true,
                session: PeerSession::WebRtc(session),
            });
            broadcast.emit_peers(event);
            let _ = incoming.reply.send(Ok(WebRtcOfferResponse {
                sdp: answer_sdp,
                format: WebRtcOfferFormat::from_format(broadcast.format),
                can_control,
            }));
        }
        Err(error) => {
            let _ = incoming
                .reply
                .send(Err(WebRtcOfferError::conflict(format!("{error:#}"))));
        }
    }
}

enum CaptureSource {
    Monitor(Monitor),
    #[cfg(target_os = "linux")]
    Wayland(Arc<crate::platform::wayland_portal::WaylandPortalSession>),
}

enum PeerEvent {
    Input(u64, HostInput),
    Recovery(u64, RecoveryRequest),
    Closed(u64, Result<()>),
}

#[derive(Clone)]
enum PeerAux {
    Quic(AuxSender),
    WebRtc(WebRtcAuxSender),
}

impl PeerAux {
    fn send_cursor(&self, update: CursorUpdate) {
        if let Self::Quic(aux) = self {
            let _ = aux.send_cursor(update);
        }
    }

    fn send_static_frame(&self, batch: StaticFrameBatch) {
        if let Self::Quic(aux) = self {
            let _ = aux.send_static_frame(batch);
        }
    }

    fn send_audio(&self, frame: AudioFrame) {
        match self {
            Self::Quic(aux) => {
                let _ = aux.send_audio(frame);
            }
            Self::WebRtc(aux) => {
                let _ = aux.send_audio(frame);
            }
        }
    }

    async fn send_clipboard(&self, data: &ClipboardData) {
        match self {
            Self::Quic(aux) => {
                let _ = aux.send_clipboard(data).await;
            }
            Self::WebRtc(aux) => {
                if let ClipboardData::Text(text) = data {
                    aux.send_clipboard_text(text.clone());
                }
            }
        }
    }

    async fn send_clipboard_files(&self, files: &[(String, PathBuf)]) {
        if let Self::Quic(aux) = self {
            let _ = aux
                .send_file_batch(FileTransferPurpose::Clipboard, files, |_, _, _, _| {})
                .await;
        }
    }

    async fn send_control(&self, control: &Control) {
        if let Self::Quic(aux) = self {
            let _ = aux.send_control(control).await;
        }
    }

    fn quic_aux(&self) -> Option<AuxSender> {
        match self {
            Self::Quic(aux) => Some(aux.clone()),
            Self::WebRtc(_) => None,
        }
    }

    async fn send_kvm(&self, message: &remoters_core::KvmControlMessage) {
        if let Self::Quic(aux) = self {
            let _ = aux.send_kvm(message).await;
        }
    }
}

enum PeerSession {
    Quic(HostSession),
    WebRtc(WebRtcHostSession),
}

enum PeerVideoMessage {
    Frame(AccessUnit),
    FormatChanged(Format),
}

enum ConcurrentAttachOutcome {
    Attached(PeerAttached),
    Failed(u64),
}

struct PeerAttached {
    peer_id: u64,
    addr: SocketAddr,
    can_control: bool,
    supported_codecs: u8,
    hdr_allowed: bool,
    is_webrtc: bool,
    session: PeerSession,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KeyframeAction {
    None,
    ForceIdr,
    LossRecovery,
}

/// Coalesces bursts of recovery/keyframe requests across peers within a
/// ~100 ms window while guaranteeing at most one deferred retry if requests
/// arrived during the cooldown.
#[derive(Clone, Debug, Default)]
struct KeyframeCoalescer {
    last_triggered: Option<Instant>,
    pending_idr: bool,
    pending_loss_recovery: bool,
}

impl KeyframeCoalescer {
    fn record_immediate_idr(&mut self, now: Instant) {
        self.last_triggered = Some(now);
        self.pending_idr = false;
        self.pending_loss_recovery = false;
    }

    fn request_loss_recovery(&mut self, now: Instant) -> KeyframeAction {
        let ready = self
            .last_triggered
            .is_none_or(|t| now.saturating_duration_since(t) >= KEYFRAME_COALESCE_WINDOW);
        if ready {
            self.last_triggered = Some(now);
            self.pending_loss_recovery = false;
            if std::mem::take(&mut self.pending_idr) {
                KeyframeAction::ForceIdr
            } else {
                KeyframeAction::LossRecovery
            }
        } else {
            self.pending_loss_recovery = true;
            KeyframeAction::None
        }
    }

    fn request_idr_coalesced(&mut self, now: Instant) -> KeyframeAction {
        let ready = self
            .last_triggered
            .is_none_or(|t| now.saturating_duration_since(t) >= KEYFRAME_COALESCE_WINDOW);
        if ready {
            self.last_triggered = Some(now);
            self.pending_idr = false;
            self.pending_loss_recovery = false;
            KeyframeAction::ForceIdr
        } else {
            self.pending_idr = true;
            KeyframeAction::None
        }
    }

    fn poll_pending(&mut self, now: Instant) -> KeyframeAction {
        if !self.pending_idr && !self.pending_loss_recovery {
            return KeyframeAction::None;
        }
        if self
            .last_triggered
            .is_some_and(|t| now.saturating_duration_since(t) < KEYFRAME_COALESCE_WINDOW)
        {
            return KeyframeAction::None;
        }
        self.last_triggered = Some(now);
        if std::mem::take(&mut self.pending_idr) {
            self.pending_loss_recovery = false;
            KeyframeAction::ForceIdr
        } else {
            self.pending_loss_recovery = false;
            KeyframeAction::LossRecovery
        }
    }
}

/// Returns `true` when `fanout_video` queue drops should request an IDR now.
///
/// When multiple peers are connected and at least one healthy viewer received
/// the frame, a single slow peer's full queue must NOT trigger global IDR
/// storms for healthy viewers.
fn should_request_fanout_idr(total_peers: usize, sent_count: usize, dropped_count: usize) -> bool {
    if dropped_count == 0 {
        return false;
    }
    !(total_peers > 1 && sent_count > 0)
}

fn abr_backlog_threshold_bytes(target_bitrate_bps: u32, fps: u16) -> usize {
    let fps = u64::from(fps.max(1));
    let two_frame_bytes = (u64::from(target_bitrate_bps) / 8 / fps).saturating_mul(2);
    (two_frame_bytes.min(usize::MAX as u64) as usize).clamp(
        ABR_MIN_BACKLOG_THRESHOLD_BYTES,
        ABR_MAX_BACKLOG_THRESHOLD_BYTES,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PeerRecoveryPlan {
    Rfi { last_good_seq: u64 },
    KeyframeFallback,
}

fn resolve_peer_recovery_plan(
    req: RecoveryRequest,
    peer_count: usize,
    peer_awaiting_keyframe: bool,
    encoder_supports_rfi: bool,
) -> PeerRecoveryPlan {
    match req {
        RecoveryRequest::Keyframe => PeerRecoveryPlan::KeyframeFallback,
        RecoveryRequest::InvalidateRefFrames { last_good_seq, .. } => {
            if peer_count == 1 && !peer_awaiting_keyframe && encoder_supports_rfi {
                PeerRecoveryPlan::Rfi { last_good_seq }
            } else {
                PeerRecoveryPlan::KeyframeFallback
            }
        }
    }
}

async fn tick_optional(interval: &mut Option<Interval>) {
    match interval.as_mut() {
        Some(tick) => {
            tick.tick().await;
        }
        None => std::future::pending::<()>().await,
    }
}

fn forward_rfi_recovery(
    video: &HostVideoSender,
    peer_id: u64,
    events_tx: &mpsc::Sender<PeerEvent>,
) {
    // Always drain `take_recovery_request()` so a previously recorded `Keyframe`
    // does not block subsequent `RFI_REQUEST`s inside `HostTransportTelemetry`.
    // `RecoveryRequest::Keyframe` is already delivered immediately via
    // `HostInput::Keyframe` on `input_task`, so only forward RFI requests here.
    if let Some(req) = video.take_recovery_request()
        && matches!(req, RecoveryRequest::InvalidateRefFrames { .. })
    {
        let _ = events_tx.try_send(PeerEvent::Recovery(peer_id, req));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PeerTransportSnapshot {
    stats: TransportStats,
    min_rtt: Option<Duration>,
    datagram_backlog_bytes: usize,
    congestion_events: u64,
    dropped_frames: u64,
    fec_parity_pct: f32,
    fec_recovered_frames: u64,
    fec_erased_frames: u64,
    cwnd_kb: u64,
    udp_video_active: bool,
    queuing_delay_ms: f32,
    delay_congested: bool,
    udp_video_packets_sent: u64,
    quic_video_datagrams_sent: u64,
}

fn sample_quic_transport(video: &HostVideoSender) -> PeerTransportSnapshot {
    PeerTransportSnapshot {
        stats: video.transport_stats(),
        min_rtt: video.min_rtt(),
        datagram_backlog_bytes: video.datagram_backlog_bytes(),
        congestion_events: video.congestion_events(),
        dropped_frames: video.dropped_frames(),
        fec_parity_pct: (video.fec_parity_ratio() * 1000.0).round() / 10.0,
        fec_recovered_frames: video.fec_recovered_frames(),
        fec_erased_frames: video.fec_erased_frames(),
        cwnd_kb: video.congestion_window_bytes() / 1024,
        udp_video_active: video.udp_video_active(),
        queuing_delay_ms: video.queuing_delay_ms(),
        delay_congested: video.delay_congested(),
        udp_video_packets_sent: video.udp_video_packets_sent(),
        quic_video_datagrams_sent: video.quic_video_datagrams_sent(),
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct PeerTransportAbrState {
    last_sampled_tx_bytes: Option<u64>,
    last_sampled_lost_packets: Option<u64>,
    last_sampled_congestion_events: Option<u64>,
    last_sampled_dropped_frames: Option<u64>,
    last_sampled_fec_erased: Option<u64>,
    last_sampled_fec_recovered: Option<u64>,
    last_transport_min_rtt: Option<Duration>,
    rtt_baseline: PeerRttBaseline,
}

impl PeerTransportAbrState {
    fn from_initial(snapshot: PeerTransportSnapshot, now: Instant) -> Self {
        let mut rtt_baseline = PeerRttBaseline::default();
        let mut last_transport_min_rtt = None;
        if let Some(min_rtt) = snapshot.min_rtt.filter(|rtt| !rtt.is_zero()) {
            rtt_baseline.observe_min(min_rtt, now);
            last_transport_min_rtt = Some(min_rtt);
        }
        Self {
            last_sampled_tx_bytes: Some(snapshot.stats.tx_bytes),
            last_sampled_lost_packets: Some(snapshot.stats.lost_packets),
            last_sampled_congestion_events: Some(snapshot.congestion_events),
            last_sampled_dropped_frames: Some(snapshot.dropped_frames),
            last_sampled_fec_erased: Some(snapshot.fec_erased_frames),
            last_sampled_fec_recovered: Some(snapshot.fec_recovered_frames),
            last_transport_min_rtt,
            rtt_baseline,
        }
    }

    fn observe(
        &mut self,
        snapshot: PeerTransportSnapshot,
        backlog_threshold_bytes: usize,
        now: Instant,
        signal: &mut AbrSignal,
    ) {
        if let Some(min_rtt) = snapshot.min_rtt.filter(|rtt| !rtt.is_zero())
            && self
                .last_transport_min_rtt
                .is_none_or(|prev| min_rtt < prev)
        {
            self.last_transport_min_rtt = Some(min_rtt);
            self.rtt_baseline.observe_min(min_rtt, now);
        }
        let rtt_inflated = self
            .rtt_baseline
            .observe_is_inflated(snapshot.stats.rtt, now);
        let tx_delta = self
            .last_sampled_tx_bytes
            .map_or(0, |prev_tx| snapshot.stats.tx_bytes.saturating_sub(prev_tx));
        self.last_sampled_tx_bytes = Some(snapshot.stats.tx_bytes);

        let lost_delta = self.last_sampled_lost_packets.map_or(0, |prev_lost| {
            snapshot.stats.lost_packets.saturating_sub(prev_lost)
        });
        self.last_sampled_lost_packets = Some(snapshot.stats.lost_packets);

        if let Some(prev_cong) = self.last_sampled_congestion_events {
            signal.congestion_events_delta = signal
                .congestion_events_delta
                .saturating_add(snapshot.congestion_events.saturating_sub(prev_cong));
        }
        self.last_sampled_congestion_events = Some(snapshot.congestion_events);

        if let Some(prev_drops) = self.last_sampled_dropped_frames {
            signal.queue_drops_delta = signal
                .queue_drops_delta
                .saturating_add(snapshot.dropped_frames.saturating_sub(prev_drops));
        }
        self.last_sampled_dropped_frames = Some(snapshot.dropped_frames);

        if let Some(prev_erased) = self.last_sampled_fec_erased {
            signal.fec_erased_delta = signal
                .fec_erased_delta
                .saturating_add(snapshot.fec_erased_frames.saturating_sub(prev_erased));
        }
        self.last_sampled_fec_erased = Some(snapshot.fec_erased_frames);

        if let Some(prev_recovered) = self.last_sampled_fec_recovered {
            signal.fec_recovered_delta = signal
                .fec_recovered_delta
                .saturating_add(snapshot.fec_recovered_frames.saturating_sub(prev_recovered));
        }
        self.last_sampled_fec_recovered = Some(snapshot.fec_recovered_frames);

        if snapshot.udp_video_active {
            // Video flows over encrypted raw UDP: drive ABR from viewer GCC
            // one-way queuing delay + FEC erasure signals + host frame drops
            // without being fooled by QUIC control-path cwnd/backlog/RTT jitter.
            signal.udp_video_active = true;
            if snapshot.delay_congested {
                signal.delay_congested = true;
            }
            if snapshot.queuing_delay_ms.is_finite() && snapshot.queuing_delay_ms > 0.0 {
                signal.queuing_delay_ms = signal.queuing_delay_ms.max(snapshot.queuing_delay_ms);
            }
            if signal.lost_packets_delta == 0 {
                signal.tx_bytes_delta = signal.tx_bytes_delta.max(tx_delta);
            }
        } else {
            if rtt_inflated {
                signal.rtt_inflated = true;
            }
            // Keep the worst-case peer's (lost, tx) pair so a healthy peer's traffic cannot
            // dilute a congested peer's loss rate in multi-viewer sessions.
            let prev_sent = (signal.tx_bytes_delta / 1200).max(1);
            let peer_sent = (tx_delta / 1200).max(1);
            let peer_rate_worse = u128::from(lost_delta) * u128::from(prev_sent)
                > u128::from(signal.lost_packets_delta) * u128::from(peer_sent);
            let peer_more_loss_at_tie = u128::from(lost_delta) * u128::from(prev_sent)
                == u128::from(signal.lost_packets_delta) * u128::from(peer_sent)
                && lost_delta > signal.lost_packets_delta;
            if peer_rate_worse || peer_more_loss_at_tie {
                signal.lost_packets_delta = lost_delta;
                signal.tx_bytes_delta = tx_delta;
            } else if signal.lost_packets_delta == 0 {
                signal.tx_bytes_delta = signal.tx_bytes_delta.max(tx_delta);
            }

            if snapshot.datagram_backlog_bytes > backlog_threshold_bytes {
                signal.datagram_backlog_congested = true;
            }
        }
    }
}

struct MicAccessState {
    host_view_only: Arc<AtomicBool>,
    control_mode: Arc<AtomicU8>,
    controller_id: AtomicU64,
}

impl MicAccessState {
    fn new(
        host_view_only: Arc<AtomicBool>,
        control_mode: Arc<AtomicU8>,
        controller_id: Option<u64>,
    ) -> Arc<Self> {
        Arc::new(Self {
            host_view_only,
            control_mode,
            controller_id: AtomicU64::new(controller_id.unwrap_or(0)),
        })
    }

    fn set_controller_id(&self, controller_id: Option<u64>) {
        self.controller_id
            .store(controller_id.unwrap_or(0), Ordering::Release);
    }

    fn allows(&self, peer_id: u64, peer_can_control: bool) -> bool {
        let mode = HostControlMode::from_u8(self.control_mode.load(Ordering::Acquire));
        let raw_ctrl = self.controller_id.load(Ordering::Acquire);
        let controller_id = (raw_ctrl != 0).then_some(raw_ctrl);
        allows_peer_input(
            self.host_view_only.load(Ordering::Acquire),
            mode,
            controller_id,
            peer_id,
            peer_can_control,
        )
    }
}

struct PeerHandle {
    addr: SocketAddr,
    can_control: bool,
    control_revoked_notified: bool,
    supported_codecs: u8,
    hdr_allowed: bool,
    is_webrtc: bool,
    aux: PeerAux,
    video_tx: mpsc::Sender<PeerVideoMessage>,
    video_task: TokioJoinHandle<()>,
    input_task: TokioJoinHandle<()>,
    mic_task: Option<TokioJoinHandle<()>>,
    transport_stats: Option<watch::Receiver<Option<PeerTransportSnapshot>>>,
    transport_abr: PeerTransportAbrState,
    transport_drops: Arc<AtomicU64>,
    queue_drops: u64,
    last_sampled_queue_drops: u64,
    last_sampled_transport_drops: u64,
    awaiting_keyframe: bool,
    last_queue_drop_at: Option<Instant>,
    last_slow_recovery_at: Option<Instant>,
}

impl Drop for PeerHandle {
    fn drop(&mut self) {
        self.video_task.abort();
        self.input_task.abort();
        if let Some(mic_task) = &self.mic_task {
            mic_task.abort();
        }
    }
}

struct BroadcastMedia {
    encoder: Encoder,
    monitor_bounds: Option<(i32, i32, u32, u32)>,
    input_worker: crate::input_worker::HostInputWorker,
    virtual_gamepads: Option<crate::gamepad::VirtualGamepadHost>,
    cursor_watcher: CursorWatcher,
    static_overlay: crate::static_overlay::HostStaticOverlayWatcher,
    _audio_capture: HostAudioCapture,
}

struct ActiveBroadcast {
    format: Format,
    view_only: bool,
    stream_pref: StreamPreference,
    active_display_id: String,
    virtual_display_id: Option<u32>,
    sequence_offset: u64,
    last_sequence: Option<u64>,
    media: Option<BroadcastMedia>,
    virtual_display: Option<display::VirtualDisplay>,
    sidecar: crate::sidecar::SidecarHostTracker<display::VirtualDisplay>,
    privacy_target: PrivacyTarget,
    privacy_screen: Option<PrivacyScreenGuard>,
    #[cfg(target_os = "macos")]
    _display_awake: Option<crate::platform::macos_power::ActiveDisplayAwakeGuard>,
    aux_peers: Arc<StdMutex<Vec<PeerAux>>>,
    mic_sink: Arc<StdMutex<Option<MicSink>>>,
    mic_peers: HashSet<u64>,
    mic_access: Arc<MicAccessState>,
    coherence_atlas: Arc<crate::coherence_atlas::CoherenceAtlasBridge>,
    coherence: Option<crate::coherence_runtime::HostCoherenceController>,
    coherence_pointer_down: bool,
    peer_events_tx: mpsc::Sender<PeerEvent>,
    peer_events_rx: mpsc::Receiver<PeerEvent>,
    peer_order: Vec<u64>,
    peers: HashMap<u64, PeerHandle>,
    pending_attaches: HashSet<u64>,
    controller_id: Option<u64>,
    abr: AbrController,
    abr_tick: Interval,
    pacer_bitrate_tx: watch::Sender<u64>,
    keyframes: KeyframeCoalescer,
    latest_max_rtt: Duration,
    stats: HostStats,
}

impl ActiveBroadcast {
    fn set_controller_id(&mut self, controller_id: Option<u64>) {
        self.controller_id = controller_id;
        self.mic_access.set_controller_id(controller_id);
    }

    fn set_peer_mic_enabled(&mut self, peer_id: u64, enabled: bool) {
        if enabled {
            self.mic_peers.insert(peer_id);
            let mut guard = self
                .mic_sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.is_none() {
                *guard = Some(MicSink::new());
            }
        } else {
            self.mic_peers.remove(&peer_id);
            if self.mic_peers.is_empty() {
                *self
                    .mic_sink
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            }
        }
    }

    fn handle_coherence_command(
        &mut self,
        peer_id: u64,
        allow_control: bool,
        cmd: remoters_core::CoherenceViewerCommand,
        monitor_bounds: Arc<StdMutex<Option<(i32, i32, u32, u32)>>>,
    ) {
        use remoters_core::CoherenceViewerCommand;

        match cmd {
            CoherenceViewerCommand::SetMode { enabled: true } => {
                let Some(aux) = self.peers.get(&peer_id).and_then(|p| p.aux.quic_aux()) else {
                    return;
                };
                let atlas = Arc::clone(&self.coherence_atlas);
                let ctrl = self.coherence.get_or_insert_with(|| {
                    crate::coherence_runtime::HostCoherenceController::new_with_atlas(
                        crate::platform::coherence::native_backend(),
                        monitor_bounds,
                        Some(atlas),
                    )
                });
                ctrl.enable_peer(peer_id, aux);
            }
            CoherenceViewerCommand::SetMode { enabled: false } => {
                let should_drop = self
                    .coherence
                    .as_mut()
                    .is_some_and(|ctrl| ctrl.disable_peer(peer_id, true));
                if should_drop {
                    self.coherence = None;
                    self.coherence_atlas.deactivate();
                    if let Some(media) = self.media.as_ref() {
                        media.static_overlay.on_peer_joined();
                    }
                }
            }
            CoherenceViewerCommand::ListApps => {
                let Some(aux) = self.peers.get(&peer_id).and_then(|p| p.aux.quic_aux()) else {
                    return;
                };
                let atlas = Arc::clone(&self.coherence_atlas);
                let ctrl = self.coherence.get_or_insert_with(|| {
                    crate::coherence_runtime::HostCoherenceController::new_with_atlas(
                        crate::platform::coherence::native_backend(),
                        monitor_bounds,
                        Some(atlas),
                    )
                });
                ctrl.list_apps_for_peer(aux);
            }
            mutating => {
                if !allow_control {
                    return;
                }
                let atlas = Arc::clone(&self.coherence_atlas);
                let ctrl = self.coherence.get_or_insert_with(|| {
                    crate::coherence_runtime::HostCoherenceController::new_with_atlas(
                        crate::platform::coherence::native_backend(),
                        monitor_bounds,
                        Some(atlas),
                    )
                });
                ctrl.execute_mutating_command(mutating);
            }
        }
    }
    fn apply_target_bitrate(&self, next_bps: u32) {
        if let Some(media) = self.media.as_ref() {
            media.encoder.bitrate_control().set_bps(Some(next_bps));
        }
        self.sync_pacer_bitrate(next_bps);
        crate::debug::set_host_abr(
            next_bps,
            self.abr.ceiling_bps(),
            self.abr.floor_bps(),
            self.abr.manual_override_mbps(),
        );
    }

    fn sync_pacer_bitrate(&self, target_bps: u32) {
        let _ = self.pacer_bitrate_tx.send(u64::from(target_bps));
    }
    fn sync_privacy_screen(&mut self, enabled: bool) {
        let changed = sync_privacy_guard(
            &mut self.privacy_screen,
            self.privacy_target,
            enabled,
            PrivacyScreenGuard::activate,
        );
        if changed && self.media.is_some() {
            self.trigger_immediate_idr(Instant::now(), "privacy_toggle");
        }
    }

    fn trigger_immediate_idr(&mut self, now: Instant, reason: &'static str) {
        self.keyframes.record_immediate_idr(now);
        if let Some(media) = self.media.as_ref() {
            media.encoder.keyframe_trigger().request();
            crate::debug::record_event("idr_trigger", format!("reason={reason} action=ForceIdr"));
        }
    }

    fn apply_keyframe_action(&self, action: KeyframeAction, reason: &'static str) {
        let Some(media) = self.media.as_ref() else {
            return;
        };
        match action {
            KeyframeAction::None => {}
            KeyframeAction::ForceIdr => {
                media.encoder.keyframe_trigger().request();
                crate::debug::record_event(
                    "idr_trigger",
                    format!("reason={reason} action=ForceIdr"),
                );
            }
            KeyframeAction::LossRecovery => {
                codec::request_loss_recovery(&media.encoder);
                crate::debug::record_event(
                    "idr_trigger",
                    format!("reason={reason} action=LossRecovery"),
                );
            }
        }
    }

    fn flush_coalesced_keyframe(&mut self, now: Instant) {
        let action = self.keyframes.poll_pending(now);
        self.apply_keyframe_action(action, "coalesced_flush");
    }

    fn is_congested_minority_peer(&self, peer_id: u64, now: Instant) -> bool {
        if self.peers.len() <= 1 {
            return false;
        }
        let Some(peer) = self.peers.get(&peer_id) else {
            return false;
        };
        let this_congested = peer.awaiting_keyframe
            || peer
                .last_queue_drop_at
                .is_some_and(|t| now.saturating_duration_since(t) < SLOW_PEER_CONGESTION_WINDOW);
        if !this_congested {
            return false;
        }
        self.peers.iter().any(|(&other_id, other)| {
            other_id != peer_id
                && !other.awaiting_keyframe
                && other
                    .last_queue_drop_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= SLOW_PEER_CONGESTION_WINDOW)
        })
    }

    fn supports_rfi(&self) -> bool {
        self.media
            .as_ref()
            .is_some_and(|media| codec::encoder_supports_rfi(&media.encoder))
    }

    fn handle_peer_recovery_request(&mut self, peer_id: u64, req: RecoveryRequest, now: Instant) {
        let peer_awaiting_keyframe = self
            .peers
            .get(&peer_id)
            .is_some_and(|peer| peer.awaiting_keyframe);
        match resolve_peer_recovery_plan(
            req,
            self.peers.len(),
            peer_awaiting_keyframe,
            self.supports_rfi(),
        ) {
            PeerRecoveryPlan::Rfi { last_good_seq } => {
                if self
                    .media
                    .as_ref()
                    .is_some_and(|media| codec::request_rfi_recovery(&media.encoder, last_good_seq))
                {
                    let first_lost_seq = match req {
                        RecoveryRequest::InvalidateRefFrames { first_lost_seq, .. } => {
                            first_lost_seq
                        }
                        RecoveryRequest::Keyframe => last_good_seq.saturating_add(1),
                    };
                    crate::debug::record_event(
                        "rfi_trigger",
                        format!(
                            "peer_id={peer_id} last_good_seq={last_good_seq} first_lost_seq={first_lost_seq}"
                        ),
                    );
                    return;
                }
                self.handle_peer_keyframe_request(peer_id, now);
            }
            PeerRecoveryPlan::KeyframeFallback => {
                self.handle_peer_keyframe_request(peer_id, now);
            }
        }
    }

    fn handle_peer_keyframe_request(&mut self, peer_id: u64, now: Instant) {
        let congested_minority = self.is_congested_minority_peer(peer_id, now);
        let needs_idr = self
            .peers
            .get(&peer_id)
            .is_some_and(|peer| peer.awaiting_keyframe);
        if congested_minority {
            let Some(peer) = self.peers.get_mut(&peer_id) else {
                return;
            };
            if peer
                .last_slow_recovery_at
                .is_some_and(|t| now.saturating_duration_since(t) < SLOW_PEER_RECOVERY_INTERVAL)
            {
                return;
            }
            peer.last_slow_recovery_at = Some(now);
        }
        let action = if needs_idr {
            self.keyframes.request_idr_coalesced(now)
        } else {
            self.keyframes.request_loss_recovery(now)
        };
        self.apply_keyframe_action(action, "peer_request");
    }

    fn poll_abr_and_recovery(&mut self, now: Instant) {
        self.flush_coalesced_keyframe(now);

        let mut signal = AbrSignal::default();
        let mut max_rtt = Duration::ZERO;
        let mut slow_peer_ready_for_idr = false;
        let multi_peer = self.peers.len() > 1;
        let backlog_threshold =
            abr_backlog_threshold_bytes(self.abr.applied_bps(), self.format.frames_per_second);
        let mut debug_peers = Vec::with_capacity(self.peer_order.len());

        for peer_id in &self.peer_order {
            let Some(peer) = self.peers.get_mut(peer_id) else {
                continue;
            };
            let transport_snap = peer.transport_stats.as_ref().and_then(|rx| *rx.borrow());
            if let Some(snapshot) = transport_snap {
                if snapshot.stats.rtt > max_rtt {
                    max_rtt = snapshot.stats.rtt;
                }
                peer.transport_abr
                    .observe(snapshot, backlog_threshold, now, &mut signal);
            }

            let queue_delta = peer
                .queue_drops
                .saturating_sub(peer.last_sampled_queue_drops);
            peer.last_sampled_queue_drops = peer.queue_drops;

            let tx_drops = peer.transport_drops.load(Ordering::Relaxed);
            let tx_delta = tx_drops.saturating_sub(peer.last_sampled_transport_drops);
            peer.last_sampled_transport_drops = tx_drops;

            signal.queue_drops_delta = signal
                .queue_drops_delta
                .saturating_add(queue_delta)
                .saturating_add(tx_delta);

            if multi_peer
                && peer.awaiting_keyframe
                && peer.video_tx.capacity() > 0
                && peer
                    .last_slow_recovery_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= SLOW_PEER_RECOVERY_INTERVAL)
            {
                peer.last_slow_recovery_at = Some(now);
                slow_peer_ready_for_idr = true;
            }

            let snap = transport_snap.unwrap_or_default();
            debug_peers.push(crate::debug::DebugPeerInfo {
                addr: peer.addr.to_string(),
                transport: if peer.transport_stats.is_some() {
                    "quic"
                } else {
                    "webrtc"
                },
                rtt_ms: snap.stats.rtt.as_secs_f64() * 1000.0,
                min_rtt_ms: snap.min_rtt.map_or(0.0, |d| d.as_secs_f64() * 1000.0),
                lost_packets: snap.stats.lost_packets,
                congestion_events: snap.congestion_events,
                datagram_backlog_bytes: snap.datagram_backlog_bytes,
                queue_drops: peer.queue_drops,
                transport_drops: tx_drops,
                awaiting_keyframe: peer.awaiting_keyframe,
                fec_parity_pct: snap.fec_parity_pct,
                fec_recovered_frames: snap.fec_recovered_frames,
                fec_erased_frames: snap.fec_erased_frames,
                cwnd_kb: snap.cwnd_kb,
                udp_video_active: snap.udp_video_active,
                queuing_delay_ms: (snap.queuing_delay_ms * 100.0).round() / 100.0,
                udp_video_packets_sent: snap.udp_video_packets_sent,
                quic_video_datagrams_sent: snap.quic_video_datagrams_sent,
            });
        }

        crate::debug::update_host_peers(debug_peers);
        self.latest_max_rtt = max_rtt;
        if let Some(next_bps) = self.abr.update(signal, now) {
            self.apply_target_bitrate(next_bps);
            if crate::metrics::enabled() {
                eprintln!(
                    "[remoters:abr] bitrate={:.2}Mbps cap={:.2}Mbps udp={} delay_cong={} q_ms={:.1} rtt_inflated={} lost_delta={} tx_bytes_delta={} cong_delta={} backlog={} drop_delta={} rtt={:.2}ms",
                    next_bps as f64 / 1_000_000.0,
                    self.abr.ceiling_bps() as f64 / 1_000_000.0,
                    signal.udp_video_active,
                    signal.delay_congested,
                    signal.queuing_delay_ms,
                    signal.rtt_inflated,
                    signal.lost_packets_delta,
                    signal.tx_bytes_delta,
                    signal.congestion_events_delta,
                    signal.datagram_backlog_congested,
                    signal.queue_drops_delta,
                    max_rtt.as_secs_f64() * 1000.0,
                );
            }
        }
        if slow_peer_ready_for_idr {
            let action = self.keyframes.request_idr_coalesced(now);
            self.apply_keyframe_action(action, "slow_peer");
        }
    }

    fn media(&self) -> &BroadcastMedia {
        self.media
            .as_ref()
            .expect("broadcast media is present while active")
    }

    fn media_mut(&mut self) -> &mut BroadcastMedia {
        self.media
            .as_mut()
            .expect("broadcast media is present while active")
    }

    fn add_peer(&mut self, attached: PeerAttached) {
        let PeerAttached {
            peer_id,
            addr,
            can_control,
            supported_codecs,
            hdr_allowed,
            is_webrtc,
            session,
        } = attached;
        let (video_tx, mut video_rx) = mpsc::channel::<PeerVideoMessage>(PEER_VIDEO_QUEUE_CAPACITY);
        let close_tx = self.peer_events_tx.clone();
        let input_tx = self.peer_events_tx.clone();
        let transport_drops = Arc::new(AtomicU64::new(0));
        let video_drops = transport_drops.clone();
        let (aux, transport_stats, transport_abr, video_task, input_task, mic_task) = match session
        {
            PeerSession::Quic(session) => {
                let aux = PeerAux::Quic(session.aux_sender());
                if let Some(update) = self.media().cursor_watcher.latest_cursor() {
                    aux.send_cursor(update);
                }
                let (mut video, mut inputs) = session.split();
                let mic_task = inputs.take_mic_receiver().map(|mut mic_rx| {
                    let mic_sink = self.mic_sink.clone();
                    let mic_access = self.mic_access.clone();
                    tokio::spawn(async move {
                        while let Some(frame) = mic_rx.recv().await {
                            if !mic_access.allows(peer_id, can_control) {
                                continue;
                            }
                            let mut guard = mic_sink
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let sink = guard.get_or_insert_with(MicSink::new);
                            sink.push_frame(&frame);
                        }
                    })
                });
                let mut bitrate_rx = self.pacer_bitrate_tx.subscribe();
                let initial_pacer_bps = *bitrate_rx.borrow_and_update();
                video.set_target_bitrate_bps(initial_pacer_bps);
                let initial_snapshot = sample_quic_transport(&video);
                let transport_abr =
                    PeerTransportAbrState::from_initial(initial_snapshot, Instant::now());
                let (stats_tx, stats_rx) = watch::channel(Some(initial_snapshot));
                let recovery_tx = self.peer_events_tx.clone();
                let rfi_poll_enabled = video.supports_rfi();
                let video_task = tokio::spawn(async move {
                    let mut outcome = Ok(());
                    let mut stats_tick = time::interval(ABR_POLL_INTERVAL);
                    stats_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    let mut rfi_tick = rfi_poll_enabled.then(|| {
                        let mut tick = time::interval(RFI_POLL_INTERVAL);
                        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                        tick
                    });
                    let mut bitrate_watch_open = true;
                    loop {
                        tokio::select! {
                            biased;
                            changed = bitrate_rx.changed(), if bitrate_watch_open => {
                                match changed {
                                    Ok(()) => {
                                        let target_bps = *bitrate_rx.borrow_and_update();
                                        video.set_target_bitrate_bps(target_bps);
                                    }
                                    Err(_) => {
                                        bitrate_watch_open = false;
                                    }
                                }
                            }
                            maybe_msg = video_rx.recv() => {
                                let Some(msg) = maybe_msg else {
                                    break;
                                };
                                match msg {
                                    PeerVideoMessage::Frame(unit) => {
                                        forward_rfi_recovery(&video, peer_id, &recovery_tx);
                                        match video.send(&unit).await {
                                            Ok(_) => {}
                                            Err(error) => {
                                                outcome = Err(error);
                                                break;
                                            }
                                        }
                                        forward_rfi_recovery(&video, peer_id, &recovery_tx);
                                        let _ = stats_tx.send(Some(sample_quic_transport(&video)));
                                    }
                                    PeerVideoMessage::FormatChanged(next_format) => {
                                        if !video.set_format(next_format) {
                                            break;
                                        }
                                    }
                                }
                            }
                            _ = tick_optional(&mut rfi_tick), if rfi_tick.is_some() => {
                                forward_rfi_recovery(&video, peer_id, &recovery_tx);
                            }
                            _ = stats_tick.tick() => {
                                forward_rfi_recovery(&video, peer_id, &recovery_tx);
                                let _ = stats_tx.send(Some(sample_quic_transport(&video)));
                            }
                        }
                    }
                    let _ = close_tx.send(PeerEvent::Closed(peer_id, outcome)).await;
                });
                let input_task = tokio::spawn(async move {
                    let outcome = loop {
                        match inputs.next_input().await {
                            Ok(Some(item)) => {
                                if input_tx
                                    .send(PeerEvent::Input(peer_id, item))
                                    .await
                                    .is_err()
                                {
                                    break Ok(());
                                }
                            }
                            Ok(None) => break Ok(()),
                            Err(error) => break Err(error),
                        }
                    };
                    let _ = input_tx.send(PeerEvent::Closed(peer_id, outcome)).await;
                });
                (
                    aux,
                    Some(stats_rx),
                    transport_abr,
                    video_task,
                    input_task,
                    mic_task,
                )
            }
            PeerSession::WebRtc(session) => {
                let aux = PeerAux::WebRtc(session.aux_sender());
                let (mut video, mut inputs) = session.split();
                let video_task = tokio::spawn(async move {
                    let mut outcome = Ok(());
                    while let Some(msg) = video_rx.recv().await {
                        match msg {
                            PeerVideoMessage::Frame(unit) => match video.send(&unit).await {
                                Ok(true) => {}
                                Ok(false) => {
                                    video_drops.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(error) => {
                                    outcome = Err(error);
                                    break;
                                }
                            },
                            PeerVideoMessage::FormatChanged(_) => {}
                        }
                    }
                    let _ = close_tx.send(PeerEvent::Closed(peer_id, outcome)).await;
                });
                let input_task = tokio::spawn(async move {
                    let outcome = loop {
                        match inputs.next_input().await {
                            Ok(Some(item)) => {
                                if input_tx
                                    .send(PeerEvent::Input(peer_id, item))
                                    .await
                                    .is_err()
                                {
                                    break Ok(());
                                }
                            }
                            Ok(None) => break Ok(()),
                            Err(error) => break Err(error),
                        }
                    };
                    let _ = input_tx.send(PeerEvent::Closed(peer_id, outcome)).await;
                });
                (
                    aux,
                    None,
                    PeerTransportAbrState::default(),
                    video_task,
                    input_task,
                    None,
                )
            }
        };

        self.peer_order.push(peer_id);
        self.peers.insert(
            peer_id,
            PeerHandle {
                addr,
                can_control,
                control_revoked_notified: false,
                supported_codecs,
                hdr_allowed,
                is_webrtc,
                aux,
                video_tx,
                video_task,
                input_task,
                mic_task,
                transport_stats,
                transport_abr,
                transport_drops,
                queue_drops: 0,
                last_sampled_queue_drops: 0,
                last_sampled_transport_drops: 0,
                awaiting_keyframe: false,
                last_queue_drop_at: None,
                last_slow_recovery_at: None,
            },
        );
        self.sync_aux_peers();
        if let Some(media) = self.media.as_ref() {
            media.static_overlay.on_peer_joined();
        }
        self.send_host_displays_to_peer(peer_id);
        crate::debug::record_event(
            "peer_join",
            format!("peer_id={peer_id} addr={addr} can_control={can_control}"),
        );
        // New viewer join always requires a full random-access IDR immediately.
        self.trigger_immediate_idr(Instant::now(), "peer_join");
    }

    fn enumerate_host_displays(&self) -> (Vec<HostDisplayDescriptor>, String) {
        let displays = display::list_displays(self.virtual_display_id);
        let active_id = resolve_active_display_id(&displays, &self.active_display_id);
        (displays, active_id)
    }

    fn clear_peer_control_revoked(&mut self, peer_id: u64) {
        if let Some(peer) = self.peers.get_mut(&peer_id) {
            peer.control_revoked_notified = false;
        }
    }

    fn notify_peer_control_revoked(&mut self, peer_id: u64, reason: &str) {
        let Some(peer) = self.peers.get_mut(&peer_id) else {
            return;
        };
        if !peer.can_control || peer.control_revoked_notified {
            return;
        }
        peer.control_revoked_notified = true;
        let aux = peer.aux.clone();
        let control = Control::ControlStatus {
            can_control: false,
            reason: Some(reason.to_owned()),
        };
        tokio::spawn(async move {
            aux.send_control(&control).await;
        });
    }

    fn send_host_displays_to_peer(&self, peer_id: u64) {
        let Some(peer) = self.peers.get(&peer_id) else {
            return;
        };
        let (displays, active_id) = self.enumerate_host_displays();
        if displays.is_empty() {
            return;
        }
        let aux = peer.aux.clone();
        let control = Control::HostDisplays {
            displays,
            active_id,
        };
        tokio::spawn(async move {
            aux.send_control(&control).await;
        });
    }

    fn broadcast_host_displays(&self) {
        let (displays, active_id) = self.enumerate_host_displays();
        if displays.is_empty() {
            return;
        }
        let control = Control::HostDisplays {
            displays,
            active_id,
        };
        for peer_id in &self.peer_order {
            if let Some(peer) = self.peers.get(peer_id) {
                let aux = peer.aux.clone();
                let payload = control.clone();
                tokio::spawn(async move {
                    aux.send_control(&payload).await;
                });
            }
        }
    }

    fn switch_display(
        &mut self,
        requested_id: &str,
        privacy_enabled: bool,
        event: &impl Fn(HostEvent),
    ) {
        let displays = display::list_displays(self.virtual_display_id);
        match plan_display_switch(&displays, &self.active_display_id, requested_id) {
            DisplaySwitchPlan::AlreadyActive => {
                self.broadcast_host_displays();
                return;
            }
            DisplaySwitchPlan::NotFound => {
                eprintln!("Ignoring display switch request to unknown display '{requested_id}'.");
                self.broadcast_host_displays();
                return;
            }
            DisplaySwitchPlan::SwitchTo {
                target_id,
                is_virtual,
            } => {
                let Some(monitor_id) = display::parse_display_id(&target_id) else {
                    eprintln!("Ignoring non-numeric display switch id '{target_id}'.");
                    self.broadcast_host_displays();
                    return;
                };
                let monitor = match display::monitor_by_id(monitor_id) {
                    Ok(monitor) => monitor,
                    Err(error) => {
                        eprintln!("Could not open target display {monitor_id}: {error:#}");
                        self.broadcast_host_displays();
                        return;
                    }
                };
                let next_format = match codec::desktop_format_with_hdr(
                    &monitor,
                    false,
                    self.format.codec,
                    self.stream_pref.max_fps,
                    self.format.hdr,
                ) {
                    Ok(fmt) => fmt,
                    Err(error) => {
                        eprintln!("Could not compute format for display {monitor_id}: {error:#}");
                        self.broadcast_host_displays();
                        return;
                    }
                };

                let embedded_cursor = self
                    .media
                    .as_ref()
                    .is_some_and(|m| m.encoder.cursor_control().is_embedded());
                let start_bitrate_mbps = self.abr.manual_override_mbps().or_else(|| {
                    let initial_bps = codec::abr_initial_bitrate(next_format, None);
                    (initial_bps < codec::target_bitrate(next_format))
                        .then(|| ((initial_bps + 500_000) / 1_000_000) as u16)
                });

                #[cfg(target_os = "macos")]
                let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(8);

                let new_encoder = {
                    #[cfg(target_os = "macos")]
                    {
                        Encoder::start_with_stream(
                            next_format,
                            &monitor,
                            Some(audio_tx),
                            start_bitrate_mbps,
                        )
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        Encoder::start_with_bitrate(next_format, &monitor, start_bitrate_mbps)
                    }
                };
                let new_encoder = match new_encoder {
                    Ok(encoder) => encoder,
                    Err(error) => {
                        eprintln!("Could not restart encoder on display {monitor_id}: {error:#}");
                        self.broadcast_host_displays();
                        return;
                    }
                };
                new_encoder.cursor_control().set_embedded(embedded_cursor);
                self.coherence_atlas.reset_published();
                codec::attach_coherence_atlas(&new_encoder, Arc::clone(&self.coherence_atlas));

                let new_desktop = match NativeDesktop::new(self.view_only, monitor) {
                    Ok(desktop) => desktop,
                    Err(error) => {
                        eprintln!(
                            "Could not switch input target to display {monitor_id}: {error:#}"
                        );
                        drop(new_encoder);
                        self.broadcast_host_displays();
                        return;
                    }
                };

                let _ = self.apply_remote_input(Input::Release);
                let old_media = self
                    .media
                    .take()
                    .expect("broadcast media is present while active");
                let BroadcastMedia {
                    encoder: old_encoder,
                    monitor_bounds: _,
                    input_worker: old_input_worker,
                    virtual_gamepads,
                    cursor_watcher,
                    static_overlay,
                    _audio_capture: old_audio_capture,
                } = old_media;
                static_overlay.update_target(Some(monitor_id), next_format);
                drop(old_encoder);
                drop(old_input_worker);

                #[cfg(target_os = "macos")]
                let audio_capture = {
                    drop(old_audio_capture);
                    let audio_peers = self.aux_peers.clone();
                    let audio_sink: AudioSink = Arc::new(move |frame| {
                        let senders = audio_peers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clone();
                        for aux in senders {
                            aux.send_audio(frame.clone());
                        }
                    });
                    HostAudioCapture::start_macos(audio_sink, audio_rx)
                };
                #[cfg(not(target_os = "macos"))]
                let audio_capture = old_audio_capture;

                let mut new_desktop = new_desktop;
                let monitor_bounds = new_desktop.active_monitor_bounds().ok();
                let input_worker = match crate::input_worker::HostInputWorker::spawn(move |input| {
                    if let Err(err) = new_desktop.input(input) {
                        eprintln!("Host input worker injection error: {err:#}");
                    }
                }) {
                    Ok(w) => w,
                    Err(err) => {
                        eprintln!(
                            "Failed to spawn host input worker after display switch: {err:#}"
                        );
                        return;
                    }
                };

                self.media = Some(BroadcastMedia {
                    encoder: new_encoder,
                    monitor_bounds,
                    input_worker,
                    virtual_gamepads,
                    cursor_watcher,
                    static_overlay,
                    _audio_capture: audio_capture,
                });

                if let Some(last) = self.last_sequence {
                    self.sequence_offset = last.saturating_add(1);
                }
                self.format = next_format;
                self.active_display_id = target_id.clone();

                let manual_mbps = self.abr.manual_override_mbps();
                self.abr = AbrController::new(next_format, manual_mbps, Instant::now());
                self.apply_target_bitrate(self.abr.applied_bps());
                crate::debug::set_host_broadcast_started(
                    next_format,
                    self.abr.applied_bps(),
                    self.abr.ceiling_bps(),
                    self.abr.floor_bps(),
                    manual_mbps,
                );

                let next_privacy_target = PrivacyTarget {
                    is_virtual_display: is_virtual,
                    captured_display_id: Some(monitor_id),
                };
                if self.privacy_target != next_privacy_target {
                    self.privacy_target = next_privacy_target;
                    if self.privacy_screen.take().is_some() && privacy_enabled {
                        self.privacy_screen =
                            Some(PrivacyScreenGuard::activate(self.privacy_target));
                    }
                }

                for peer in self.peers.values_mut() {
                    peer.awaiting_keyframe = true;
                    let _ = peer
                        .video_tx
                        .try_send(PeerVideoMessage::FormatChanged(next_format));
                }
                self.trigger_immediate_idr(Instant::now(), "display_switch");
                crate::debug::record_event(
                    "display_switch",
                    format!(
                        "display_id={target_id} width={} height={} fps={}",
                        next_format.width, next_format.height, next_format.frames_per_second
                    ),
                );
                self.broadcast_host_displays();
                self.emit_peers(event);
            }
        }
    }

    async fn downgrade_format_for_peer(
        &mut self,
        target: Format,
        common_codecs: u8,
        #[cfg(target_os = "linux")] wayland_portal: Option<
            &Arc<crate::platform::wayland_portal::WaylandPortalSession>,
        >,
    ) -> Result<Format> {
        let old_format = self.format;
        if old_format.codec == target.codec && old_format.hdr == target.hdr {
            return Ok(old_format);
        }

        #[cfg(target_os = "linux")]
        let (capture_source, captured_display_id) = if self.active_display_id == "wayland-primary" {
            let portal = wayland_portal
                .cloned()
                .context("Missing active Wayland portal session for format downgrade.")?;
            (CaptureSource::Wayland(portal), None)
        } else {
            let monitor_id = display::parse_display_id(&self.active_display_id)
                .context("Invalid active display id for format downgrade.")?;
            let monitor = display::monitor_by_id(monitor_id)?;
            (CaptureSource::Monitor(monitor), Some(monitor_id))
        };
        #[cfg(not(target_os = "linux"))]
        let (capture_source, captured_display_id) = {
            let monitor_id = display::parse_display_id(&self.active_display_id)
                .context("Invalid active display id for format downgrade.")?;
            let monitor = display::monitor_by_id(monitor_id)?;
            (CaptureSource::Monitor(monitor), Some(monitor_id))
        };

        let manual_mbps = self.abr.manual_override_mbps();
        let mut target_pref = self.stream_pref;
        target_pref.hdr = target.hdr;
        target_pref.supported_codecs = common_codecs;
        target_pref.target_bitrate_mbps = manual_mbps;

        let old_media = self
            .media
            .take()
            .context("Broadcast media is not active for format downgrade.")?;
        let embedded_cursor = old_media.encoder.cursor_control().is_embedded();
        let BroadcastMedia {
            encoder: old_encoder,
            monitor_bounds,
            input_worker,
            virtual_gamepads,
            cursor_watcher,
            static_overlay,
            _audio_capture: old_audio_capture,
        } = old_media;
        // Release existing capture/encoder resources (notably DXGI Desktop Duplication on Windows)
        // before opening a downgraded encoder for the same display.
        drop(old_encoder);

        #[cfg(target_os = "macos")]
        let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(8);

        let started = try_start_encoder(
            &capture_source,
            target,
            target_pref,
            #[cfg(target_os = "macos")]
            &audio_tx,
        );
        let (actual_format, new_encoder) = match started {
            Ok(pair) => pair,
            Err(error) => {
                // Best-effort restore of previous encoder so an error doesn't strand existing peers.
                #[cfg(target_os = "macos")]
                let (restore_audio_tx, restore_audio_rx) =
                    std::sync::mpsc::sync_channel::<Vec<i16>>(8);
                let mut restore_pref = self.stream_pref;
                restore_pref.target_bitrate_mbps = manual_mbps;
                if let Ok((_, restored_encoder)) = try_start_encoder(
                    &capture_source,
                    old_format,
                    restore_pref,
                    #[cfg(target_os = "macos")]
                    &restore_audio_tx,
                ) {
                    restored_encoder
                        .cursor_control()
                        .set_embedded(embedded_cursor);
                    codec::attach_coherence_atlas(&restored_encoder, Arc::clone(&self.coherence_atlas));
                    #[cfg(target_os = "macos")]
                    let restored_audio = {
                        drop(old_audio_capture);
                        let audio_peers = self.aux_peers.clone();
                        let audio_sink: AudioSink = Arc::new(move |frame| {
                            let senders = audio_peers
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .clone();
                            for aux in senders {
                                aux.send_audio(frame.clone());
                            }
                        });
                        HostAudioCapture::start_macos(audio_sink, restore_audio_rx)
                    };
                    #[cfg(not(target_os = "macos"))]
                    let restored_audio = old_audio_capture;
                    self.media = Some(BroadcastMedia {
                        encoder: restored_encoder,
                        monitor_bounds,
                        input_worker,
                        virtual_gamepads,
                        cursor_watcher,
                        static_overlay,
                        _audio_capture: restored_audio,
                    });
                }
                return Err(error);
            }
        };

        new_encoder.cursor_control().set_embedded(embedded_cursor);
        self.coherence_atlas.reset_published();
        codec::attach_coherence_atlas(&new_encoder, Arc::clone(&self.coherence_atlas));
        static_overlay.update_target(captured_display_id, actual_format);

        #[cfg(target_os = "macos")]
        let audio_capture = {
            drop(old_audio_capture);
            let audio_peers = self.aux_peers.clone();
            let audio_sink: AudioSink = Arc::new(move |frame| {
                let senders = audio_peers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                for aux in senders {
                    aux.send_audio(frame.clone());
                }
            });
            HostAudioCapture::start_macos(audio_sink, audio_rx)
        };
        #[cfg(not(target_os = "macos"))]
        let audio_capture = old_audio_capture;

        self.media = Some(BroadcastMedia {
            encoder: new_encoder,
            monitor_bounds,
            input_worker,
            virtual_gamepads,
            cursor_watcher,
            static_overlay,
            _audio_capture: audio_capture,
        });

        if let Some(last) = self.last_sequence {
            self.sequence_offset = last.saturating_add(1);
        }
        self.format = actual_format;
        self.abr = AbrController::new(actual_format, manual_mbps, Instant::now());
        self.apply_target_bitrate(self.abr.applied_bps());
        crate::debug::set_host_broadcast_started(
            actual_format,
            self.abr.applied_bps(),
            self.abr.ceiling_bps(),
            self.abr.floor_bps(),
            manual_mbps,
        );

        let mut peer_txs = Vec::with_capacity(self.peers.len());
        for peer in self.peers.values_mut() {
            peer.awaiting_keyframe = true;
            peer_txs.push(peer.video_tx.clone());
        }
        for tx in peer_txs {
            let msg = PeerVideoMessage::FormatChanged(actual_format);
            if let Err(mpsc::error::TrySendError::Full(msg)) = tx.try_send(msg) {
                let _ = tokio::time::timeout(Duration::from_millis(50), tx.send(msg)).await;
            }
        }
        self.trigger_immediate_idr(Instant::now(), "format_downgrade");
        crate::debug::record_event(
            "format_downgrade",
            format!(
                "from={:?}(hdr={}) to={:?}(hdr={})",
                old_format.codec, old_format.hdr, actual_format.codec, actual_format.hdr
            ),
        );
        Ok(actual_format)
    }

    fn send_peer_kvm(&self, peer_id: u64, message: remoters_core::KvmControlMessage) {
        if let Some(peer) = self.peers.get(&peer_id) {
            let aux = peer.aux.clone();
            tokio::spawn(async move {
                aux.send_kvm(&message).await;
            });
        }
    }

    fn handle_kvm_message(
        &mut self,
        peer_id: u64,
        allow_control: bool,
        message: remoters_core::KvmControlMessage,
        privacy_enabled: bool,
        event: &impl Fn(HostEvent),
    ) {
        use remoters_core::KvmControlMessage;

        match message {
            KvmControlMessage::SidecarRequest(spec) => {
                if let Err(reason) = self
                    .sidecar
                    .authorize_request(peer_id, allow_control, &spec)
                {
                    self.send_peer_kvm(
                        peer_id,
                        KvmControlMessage::SidecarAck {
                            ok: false,
                            display_id: None,
                            message: Some(reason),
                        },
                    );
                    return;
                }
                if let Err(err) = display::virtual_display_supported() {
                    self.send_peer_kvm(
                        peer_id,
                        KvmControlMessage::SidecarAck {
                            ok: false,
                            display_id: None,
                            message: Some(format!("{err:#}")),
                        },
                    );
                    return;
                }
                let virtual_spec = match crate::sidecar::virtual_spec_from_sidecar(spec) {
                    Ok(vspec) => vspec,
                    Err(err) => {
                        self.send_peer_kvm(
                            peer_id,
                            KvmControlMessage::SidecarAck {
                                ok: false,
                                display_id: None,
                                message: Some(format!("{err:#}")),
                            },
                        );
                        return;
                    }
                };
                match display::create_virtual(virtual_spec) {
                    Ok((monitor, virtual_display)) => {
                        let Ok(monitor_id) = monitor.id() else {
                            drop(virtual_display);
                            self.send_peer_kvm(
                                peer_id,
                                KvmControlMessage::SidecarAck {
                                    ok: false,
                                    display_id: None,
                                    message: Some(
                                        "Could not identify created virtual display.".to_owned(),
                                    ),
                                },
                            );
                            return;
                        };
                        let new_display_id = display::format_display_id(monitor_id);
                        let previous_display_id = self.active_display_id.clone();
                        let ack = self.sidecar.activate(
                            peer_id,
                            new_display_id.clone(),
                            previous_display_id,
                            spec,
                            virtual_display,
                        );
                        self.virtual_display_id = Some(monitor_id);
                        self.switch_display(&new_display_id, privacy_enabled, event);
                        self.send_peer_kvm(peer_id, ack);
                    }
                    Err(err) => {
                        self.send_peer_kvm(
                            peer_id,
                            KvmControlMessage::SidecarAck {
                                ok: false,
                                display_id: None,
                                message: Some(format!("{err:#}")),
                            },
                        );
                    }
                }
            }
            KvmControlMessage::EnterEdge {
                entry_edge,
                normalized_pos,
            } => {
                if allow_control {
                    let pt = crate::soft_kvm::normalized_entry_point_for_edge(
                        entry_edge,
                        normalized_pos,
                    );
                    let _ = self.apply_remote_input(Input::Move(pt));
                }
            }
            KvmControlMessage::LeaveEdge { .. } => {
                if allow_control {
                    let _ = self.apply_remote_input(Input::Release);
                }
            }
            KvmControlMessage::EdgePing => {
                self.send_peer_kvm(peer_id, KvmControlMessage::EdgePong);
            }
            KvmControlMessage::SidecarAck { .. } | KvmControlMessage::EdgePong => {}
        }
    }

    fn remove_peer(&mut self, peer_id: u64) -> Option<(usize, bool)> {
        let removed = self.peers.remove(&peer_id)?;
        self.peer_order.retain(|&id| id != peer_id);
        let was_controller = if self.controller_id == Some(peer_id) {
            self.set_controller_id(None);
            true
        } else {
            false
        };
        self.mic_peers.remove(&peer_id);
        if self.mic_peers.is_empty() {
            *self
                .mic_sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        }
        if self
            .coherence
            .as_mut()
            .is_some_and(|ctrl| ctrl.disable_peer(peer_id, false))
        {
            self.coherence = None;
            self.coherence_atlas.deactivate();
            if let Some(media) = self.media.as_ref() {
                media.static_overlay.on_peer_joined();
            }
        }
        self.sync_aux_peers();
        crate::debug::record_event(
            "peer_leave",
            format!(
                "peer_id={peer_id} addr={} remaining={}",
                removed.addr,
                self.peers.len()
            ),
        );
        Some((self.peers.len(), was_controller))
    }

    fn sync_aux_peers(&self) {
        let list: Vec<PeerAux> = self
            .peer_order
            .iter()
            .filter_map(|id| self.peers.get(id).map(|peer| peer.aux.clone()))
            .collect();
        *self
            .aux_peers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = list;
    }

    fn emit_peers(&self, event: &impl Fn(HostEvent)) {
        let peers: Vec<SocketAddr> = self
            .peer_order
            .iter()
            .filter_map(|id| self.peers.get(id).map(|peer| peer.addr))
            .collect();
        let controller = self
            .controller_id
            .and_then(|id| self.peers.get(&id).map(|peer| peer.addr));
        event(HostEvent::PeersChanged {
            peers,
            controller,
            active_format: Some((
                self.format.width,
                self.format.height,
                self.format.frames_per_second,
            )),
        });
    }

    fn fanout_video(&mut self, mut unit: AccessUnit) {
        let now = Instant::now();
        self.flush_coalesced_keyframe(now);

        if self.sequence_offset > 0 {
            unit.sequence = unit.sequence.saturating_add(self.sequence_offset);
        }
        self.last_sequence = Some(unit.sequence);

        let bytes = unit.bytes().len();
        let is_keyframe = unit.is_random_access();
        if let Some(media) = self.media.as_ref() {
            media.static_overlay.note_video_frame(bytes, is_keyframe);
        }
        let total_peers = self.peer_order.len();
        let mut sent_count = 0usize;
        let mut dropped_count = 0usize;
        for peer_id in &self.peer_order {
            let Some(peer) = self.peers.get_mut(peer_id) else {
                continue;
            };
            if peer.awaiting_keyframe && !is_keyframe {
                continue;
            }
            if peer.video_tx.try_send(PeerVideoMessage::Frame(unit.clone())).is_ok() {
                sent_count += 1;
                if is_keyframe {
                    peer.awaiting_keyframe = false;
                }
            } else {
                dropped_count += 1;
                peer.queue_drops = peer.queue_drops.saturating_add(1);
                peer.awaiting_keyframe = true;
                peer.last_queue_drop_at = Some(now);
            }
        }
        if should_request_fanout_idr(total_peers, sent_count, dropped_count) {
            let action = self.keyframes.request_idr_coalesced(now);
            self.apply_keyframe_action(action, "fanout_drop");
        }
        crate::debug::record_host_frame_fanout(bytes, is_keyframe, dropped_count);
        self.stats.record(
            bytes,
            is_keyframe,
            sent_count > 0,
            now.elapsed(),
            self.latest_max_rtt,
        );
    }

    fn send_clipboard(&self, data: ClipboardData) {
        for peer_id in &self.peer_order {
            if let Some(peer) = self.peers.get(peer_id) {
                let aux = peer.aux.clone();
                let payload = data.clone();
                tokio::spawn(async move {
                    aux.send_clipboard(&payload).await;
                });
            }
        }
    }

    fn send_clipboard_files(&self, files: Vec<(String, PathBuf)>) {
        if files.is_empty() {
            return;
        }
        let shared = Arc::new(files);
        for peer_id in &self.peer_order {
            if let Some(peer) = self.peers.get(peer_id) {
                let aux = peer.aux.clone();
                let payload = Arc::clone(&shared);
                tokio::spawn(async move {
                    aux.send_clipboard_files(&payload).await;
                });
            }
        }
    }

    fn apply_remote_input(&mut self, input: Input) -> Result<()> {
        match &input {
            Input::Button { down, .. } => {
                self.coherence_pointer_down = *down;
                if let Some(ctrl) = self.coherence.as_ref() {
                    ctrl.notify_pointer_activity();
                }
            }
            Input::Move(_) if self.coherence_pointer_down => {
                if let Some(ctrl) = self.coherence.as_ref() {
                    ctrl.notify_pointer_activity();
                }
            }
            Input::Release => {
                self.coherence_pointer_down = false;
            }
            _ => {}
        }
        let media = self.media_mut();
        match input {
            Input::Gamepad(state) => {
                if let Some(gamepads) = media.virtual_gamepads.as_mut() {
                    gamepads.apply(state);
                }
            }
            Input::Release => {
                if let Some(gamepads) = media.virtual_gamepads.as_mut() {
                    gamepads.reset();
                }
                media.input_worker.enqueue(Input::Release);
            }
            other => media.input_worker.enqueue(other),
        }
        Ok(())
    }
}

fn sync_privacy_guard(
    slot: &mut Option<PrivacyScreenGuard>,
    target: PrivacyTarget,
    enabled: bool,
    activate: impl FnOnce(PrivacyTarget) -> PrivacyScreenGuard,
) -> bool {
    if enabled {
        if slot.is_none() {
            *slot = Some(activate(target));
            return true;
        }
    } else if slot.take().is_some() {
        return true;
    }
    false
}

async fn teardown_broadcast(
    active: &mut Option<ActiveBroadcast>,
    #[cfg(target_os = "linux")] wayland_portal: &mut Option<
        Arc<crate::platform::wayland_portal::WaylandPortalSession>,
    >,
) {
    let Some(mut broadcast) = active.take() else {
        return;
    };
    crate::debug::clear_host_broadcast();
    let had_virtual_display =
        broadcast.virtual_display.is_some() || broadcast.sidecar.active_grant().is_some();
    // Restore local physical screens immediately before tearing down media and virtual display.
    drop(broadcast.privacy_screen.take());
    broadcast.peers.clear();
    broadcast.peer_order.clear();
    broadcast.mic_peers.clear();
    *broadcast
        .mic_sink
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    drop(broadcast.media.take());
    #[cfg(target_os = "linux")]
    if had_virtual_display && crate::platform::wayland_portal::is_wayland_session() {
        if let Some(portal) = wayland_portal.take() {
            portal.shutdown().await;
        }
        // Let Mutter finish closing the ScreenCast PipeWire node before gdctl restores mode.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = had_virtual_display;
    let _ = broadcast.sidecar.teardown_all();
    drop(broadcast.virtual_display.take());
}

/// Runs a zero-video Soft KVM (`input_only`) peer session without starting any video capture,
/// hardware encoder, UDP video socket, or audio capture pipeline.
fn spawn_input_only_kvm_peer(
    pending: remoters_core::session::PendingHostSession,
    worker_view_only: Arc<AtomicBool>,
    event_arc: Arc<StdMutex<Box<dyn Fn(HostEvent) + Send>>>,
    drop_outcome_tx: mpsc::Sender<crate::platform::file_drop::DropDeliveryOutcome>,
) {
    tokio::spawn(async move {
        let effective_view_only = worker_view_only.load(Ordering::Acquire);
        let receive_dir = (!effective_view_only).then(crate::clipboard::remote_receive_dir);
        let staging_dir = (!effective_view_only).then(default_file_staging_dir);
        let session = match pending
            .with_file_staging_dir(staging_dir)
            .start_input_only(Some(effective_view_only), receive_dir)
            .await
        {
            Ok(session) => session,
            Err(err) => {
                eprintln!("Failed to start zero-video Soft KVM peer: {err:#}");
                return;
            }
        };
        let (video, mut inputs) = session.split();
        let aux = video.aux_sender();
        // `NativeDesktop` is thread-affine (`!Send` on macOS/Windows), so own it on a
        // lightweight dedicated input injector thread for the duration of this Soft KVM session.
        let (input_tx, input_rx) = std::sync::mpsc::channel::<Input>();
        let monitor_bounds = Arc::new(StdMutex::new(None::<(i32, i32, u32, u32)>));
        let bounds_for_thread = Arc::clone(&monitor_bounds);
        let injector_handle = thread::Builder::new()
            .name("kvm-input".into())
            .spawn(move || {
                let mut desktop = crate::platform::primary_monitor()
                    .ok()
                    .and_then(|monitor| NativeDesktop::new(effective_view_only, monitor).ok());
                if let Some(ref mut d) = desktop
                    && let Ok(bounds) = d.active_monitor_bounds()
                {
                    *bounds_for_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(bounds);
                }
                while let Ok(ev) = input_rx.recv() {
                    if let Some(ref mut d) = desktop {
                        let _ = d.input(ev);
                    }
                }
                if let Some(ref mut d) = desktop {
                    let _ = d.input(Input::Release);
                }
            })
            .ok();

        while let Ok(Some(item)) = inputs.next_input().await {
            let allow_control = !worker_view_only.load(Ordering::Acquire);
            match item {
                HostInput::Remote(remote) => {
                    if allow_control {
                        let _ = input_tx.send(remote);
                    }
                }
                HostInput::Clipboard(data) => {
                    if allow_control {
                        let guard = event_arc.lock().unwrap_or_else(|e| e.into_inner());
                        guard(HostEvent::Clipboard(data));
                    }
                }
                HostInput::FileReceived(file) => {
                    if allow_control {
                        let guard = event_arc.lock().unwrap_or_else(|e| e.into_inner());
                        guard(HostEvent::FileReceived(file));
                    }
                }
                HostInput::FileBatchReceived(batch) => {
                    if allow_control {
                        match batch.purpose {
                            FileTransferPurpose::Clipboard => {
                                let top_paths = batch.top_level_paths();
                                if !top_paths.is_empty() {
                                    let guard = event_arc.lock().unwrap_or_else(|e| e.into_inner());
                                    guard(HostEvent::ClipboardFiles(top_paths));
                                }
                            }
                            FileTransferPurpose::Drop { point } => {
                                let bounds =
                                    *monitor_bounds.lock().unwrap_or_else(|e| e.into_inner());
                                let top_paths = batch.top_level_paths();
                                let staging = batch.staging_dir.clone();
                                let tx = drop_outcome_tx.clone();
                                tokio::task::spawn_blocking(move || {
                                    crate::clipboard::cleanup_stale_staging();
                                    if let Ok(outcome) =
                                        crate::platform::file_drop::deliver_drop_batch(
                                            &top_paths, &staging, point, bounds,
                                        )
                                    {
                                        let _ = tx.blocking_send(outcome);
                                    }
                                });
                            }
                        }
                    }
                }
                HostInput::Kvm(msg) => match msg {
                    remoters_core::KvmControlMessage::EnterEdge {
                        entry_edge,
                        normalized_pos,
                    } => {
                        if allow_control {
                            let pt = crate::soft_kvm::normalized_entry_point_for_edge(
                                entry_edge,
                                normalized_pos,
                            );
                            let _ = input_tx.send(Input::Move(pt));
                        }
                    }
                    remoters_core::KvmControlMessage::LeaveEdge { .. } => {
                        if allow_control {
                            let _ = input_tx.send(Input::Release);
                        }
                    }
                    remoters_core::KvmControlMessage::EdgePing => {
                        let aux = aux.clone();
                        tokio::spawn(async move {
                            let _ = aux
                                .send_kvm(&remoters_core::KvmControlMessage::EdgePong)
                                .await;
                        });
                    }
                    remoters_core::KvmControlMessage::SidecarRequest(_) => {
                        let aux = aux.clone();
                        tokio::spawn(async move {
                            let _ = aux
                                .send_kvm(&remoters_core::KvmControlMessage::SidecarAck {
                                    ok: false,
                                    display_id: None,
                                    message: Some(
                                        "Sidecar display requires a video-enabled session."
                                            .to_owned(),
                                    ),
                                })
                                .await;
                        });
                    }
                    remoters_core::KvmControlMessage::SidecarAck { .. }
                    | remoters_core::KvmControlMessage::EdgePong => {}
                },
                HostInput::Keyframe
                | HostInput::Bitrate(_)
                | HostInput::HostCursorEmbedded(_)
                | HostInput::Control(_)
                | HostInput::MicState(_)
                | HostInput::Coherence(_) => {}
            }
        }
        drop(input_tx);
        if let Some(handle) = injector_handle {
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    });
}

struct PreparedBroadcastMedia {
    format: Format,
    stream_pref: StreamPreference,
    initial_bitrate_mbps: Option<u16>,
    capture_source: CaptureSource,
    virtual_display: Option<display::VirtualDisplay>,
    encoder: Encoder,
    #[cfg(target_os = "macos")]
    audio_rx: std::sync::mpsc::Receiver<Vec<i16>>,
}

fn should_fallback_fixed_to_virtual(
    target: HostDisplayTarget,
    has_virtual_display: bool,
    virtual_supported: bool,
) -> bool {
    matches!(target, HostDisplayTarget::Fixed { .. })
        && !has_virtual_display
        && virtual_supported
}

fn classify_media_start_rejection(
    error: &anyhow::Error,
    virtual_fallback_tried: bool,
) -> &'static [u8] {
    let msg = format!("{error:#}").to_ascii_lowercase();
    const CAPTURE_PATTERNS: &[&str] = &[
        "graphicscaptureitem",
        "windows graphics capture",
        "wgc frame pool",
        "wgc staging texture",
        "desktop duplication",
        "dxgi output",
        "shared capture texture",
        "error_device_not_connected",
        "device_not_connected",
        "selected display is no longer connected",
        "no primary display",
        "screencapture",
        "screen recording",
        "scstream",
        "cgdisplay",
        "pipewire",
        "wayland",
    ];
    if CAPTURE_PATTERNS.iter().any(|pat| msg.contains(pat)) {
        if virtual_fallback_tried {
            b"display capture unavailable"
        } else {
            b"display capture unavailable (switch host to virtual display)"
        }
    } else {
        b"encoder unavailable"
    }
}

async fn create_virtual_capture_source(
    resolution: VirtualResolution,
    pref: StreamPreference,
    requested_codec: Codec,
    requested_hdr: bool,
) -> std::result::Result<
    (Format, CaptureSource, display::VirtualDisplay),
    (anyhow::Error, &'static [u8]),
> {
    let mut spec = match resolution {
        VirtualResolution::Adaptive => pref
            .display
            .map(VirtualSpec::from_preference)
            .unwrap_or(VirtualSpec::DEFAULT_FALLBACK),
        VirtualResolution::Fixed(spec) => {
            VirtualSpec::sanitized(spec.width, spec.height, spec.fps)
                .map_err(|err| (err, b"invalid display format".as_slice()))?
        }
    };
    if let Some(cap) = pref.max_fps {
        spec.fps = spec
            .fps
            .min(u32::from(cap.clamp(30, remoters_core::video::MAX_FPS)));
    }
    let format = codec::virtual_format_with_hdr(
        spec.width,
        spec.height,
        spec.fps as u16,
        requested_codec,
        requested_hdr,
    )
    .map_err(|err| (err, b"invalid display format".as_slice()))?;
    let created = tokio::task::spawn_blocking(move || {
        let (monitor, virtual_display) = display::create_virtual(spec)?;
        Ok::<_, anyhow::Error>((monitor.id()?, virtual_display))
    })
    .await;
    let (monitor, virtual_display) = match created {
        Ok(Ok((id, virtual_display))) => match display::monitor_by_id(id) {
            Ok(monitor) => (monitor, virtual_display),
            Err(error) => {
                return Err((error, b"virtual display unavailable"));
            }
        },
        Ok(Err(error)) => {
            return Err((error, b"virtual display unavailable"));
        }
        Err(error) => {
            return Err((error.into(), b"virtual display failed"));
        }
    };
    #[cfg(target_os = "linux")]
    let format = codec::desktop_format_with_hdr(
        &monitor,
        false,
        requested_codec,
        Some(resolve_virtual_stream_fps(
            spec.fps,
            spec.fps as u16,
            pref.max_fps,
        )),
        requested_hdr,
    )
    .unwrap_or(format);
    Ok((format, CaptureSource::Monitor(monitor), virtual_display))
}

#[cfg_attr(not(target_os = "linux"), allow(unused_mut, unused_variables))]
async fn prepare_broadcast_media(
    pref: StreamPreference,
    target: HostDisplayTarget,
    view_only: bool,
    #[cfg(target_os = "linux")] wayland_portal: &mut Option<
        Arc<crate::platform::wayland_portal::WaylandPortalSession>,
    >,
) -> std::result::Result<PreparedBroadcastMedia, (anyhow::Error, &'static [u8])> {
    let requested_codec = codec::resolve_host_codec(pref.codec, pref.supported_codecs);
    let requested_hdr = codec::resolve_hdr_enabled(requested_codec, pref.hdr);
    let (format, mut capture_source, mut virtual_display) = {
        #[cfg(target_os = "linux")]
        let wayland_mode = crate::platform::wayland_portal::is_wayland_session();
        #[cfg(not(target_os = "linux"))]
        let wayland_mode = false;

        if wayland_mode {
            #[cfg(target_os = "linux")]
            {
                match target {
                    HostDisplayTarget::Fixed {
                        format: fixed_fmt, ..
                    } => {
                        let portal = match wayland_portal
                            .as_ref()
                            .filter(|p| p.closed_reason().is_none())
                            .cloned()
                        {
                            Some(portal) => portal,
                            None => {
                                return Err((
                                    anyhow::anyhow!(
                                        "Wayland screen sharing portal is unavailable."
                                    ),
                                    b"display unavailable",
                                ));
                            }
                        };
                        let (w, h, base_fps) = crate::platform::linux::linux_primary_display_spec()
                            .map(|(_, w, h, fps)| (w, h, fps))
                            .or_else(|| {
                                portal
                                    .dimensions()
                                    .map(|(w, h)| (w, h, fixed_fmt.frames_per_second))
                            })
                            .unwrap_or((
                                u32::from(fixed_fmt.width),
                                u32::from(fixed_fmt.height),
                                fixed_fmt.frames_per_second,
                            ));
                        let fps = match pref.max_fps {
                            Some(cap) => base_fps.min(cap.clamp(30, remoters_core::video::MAX_FPS)),
                            None => base_fps,
                        };
                        let format = codec::virtual_format_with_hdr(
                            w,
                            h,
                            fps,
                            requested_codec,
                            requested_hdr,
                        )
                        .map_err(|err| (err, b"invalid display format".as_slice()))?;
                        (format, CaptureSource::Wayland(portal), None)
                    }
                    HostDisplayTarget::Virtual(resolution) => {
                        let mut spec = match resolution {
                            VirtualResolution::Adaptive => pref
                                .display
                                .map(VirtualSpec::from_preference)
                                .unwrap_or(VirtualSpec::DEFAULT_FALLBACK),
                            VirtualResolution::Fixed(spec) => {
                                VirtualSpec::sanitized(spec.width, spec.height, spec.fps)
                                    .map_err(|err| (err, b"invalid display format".as_slice()))?
                            }
                        };
                        if let Some(cap) = pref.max_fps {
                            spec.fps = spec
                                .fps
                                .min(u32::from(cap.clamp(30, remoters_core::video::MAX_FPS)));
                        }
                        // Close any active portal session before gdctl mutates monitors so Mutter
                        // does not tear down an active ScreenCast node or crash ClutterActor.
                        if let Some(old_portal) = wayland_portal.take() {
                            old_portal.shutdown().await;
                        }
                        let applied = tokio::task::spawn_blocking(move || {
                            display::apply_linux_virtual_mode(spec)
                        })
                        .await;
                        let (virtual_display, actual_w, actual_h, actual_fps) = match applied {
                            Ok(Ok(tuple)) => tuple,
                            Ok(Err(error)) => {
                                return Err((error, b"virtual display unavailable"));
                            }
                            Err(error) => {
                                return Err((error.into(), b"virtual display failed"));
                            }
                        };
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        let portal =
                            match crate::platform::wayland_portal::WaylandPortalSession::open(
                                !view_only,
                            )
                            .await
                            {
                                Ok(portal) => {
                                    let arc = Arc::new(portal);
                                    *wayland_portal = Some(arc.clone());
                                    arc
                                }
                                Err(error) => {
                                    drop(virtual_display);
                                    return Err((error, b"display unavailable"));
                                }
                            };
                        let fps = resolve_virtual_stream_fps(spec.fps, actual_fps, pref.max_fps);
                        let format = codec::virtual_format_with_hdr(
                            actual_w,
                            actual_h,
                            fps,
                            requested_codec,
                            requested_hdr,
                        )
                        .map_err(|err| (err, b"invalid display format".as_slice()))?;
                        (
                            format,
                            CaptureSource::Wayland(portal),
                            Some(virtual_display),
                        )
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            unreachable!()
        } else {
            match target {
                HostDisplayTarget::Fixed { display_id, format } => {
                    match display::monitor_by_id(display_id) {
                        Ok(monitor) => {
                            // Re-query the live monitor mode so dual-mode displays (e.g. 4K160 <-> 1080p320)
                            // switch resolution and refresh rate automatically without restarting the host.
                            let format = match codec::desktop_format_with_hdr(
                                &monitor,
                                false,
                                requested_codec,
                                pref.max_fps,
                                requested_hdr,
                            ) {
                                Ok(live_format) => live_format,
                                Err(_) => {
                                    let fps = match pref.max_fps {
                                        Some(cap) => format
                                            .frames_per_second
                                            .min(cap.clamp(30, remoters_core::video::MAX_FPS)),
                                        None => format.frames_per_second,
                                    };
                                    let fallback = Format {
                                        codec: requested_codec,
                                        width: format.width,
                                        height: format.height,
                                        frames_per_second: fps,
                                        hdr: requested_hdr,
                                    };
                                    fallback
                                        .validate()
                                        .map_err(|err| (err, b"invalid display format".as_slice()))?;
                                    fallback
                                }
                            };
                            (format, CaptureSource::Monitor(monitor), None)
                        }
                        Err(err)
                            if should_fallback_fixed_to_virtual(
                                target,
                                false,
                                display::virtual_display_supported().is_ok(),
                            ) =>
                        {
                            eprintln!(
                                "Fixed display unavailable ({err:#}); falling back to adaptive virtual display."
                            );
                            let (virt_format, virt_source, virt_display) =
                                create_virtual_capture_source(
                                    VirtualResolution::Adaptive,
                                    pref,
                                    requested_codec,
                                    requested_hdr,
                                )
                                .await?;
                            (virt_format, virt_source, Some(virt_display))
                        }
                        Err(err) => return Err((err, b"display unavailable".as_slice())),
                    }
                }
                HostDisplayTarget::Virtual(resolution) => {
                    let (virt_format, virt_source, virt_display) =
                        create_virtual_capture_source(
                            resolution,
                            pref,
                            requested_codec,
                            requested_hdr,
                        )
                        .await?;
                    (virt_format, virt_source, Some(virt_display))
                }
            }
        }
    };

    #[cfg(target_os = "macos")]
    let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(8);

    let first_attempt = try_start_encoder(
        &capture_source,
        format,
        pref,
        #[cfg(target_os = "macos")]
        &audio_tx,
    );
    let (format, encoder) = match first_attempt {
        Ok(pair) => pair,
        Err(first_error) => {
            #[cfg(target_os = "linux")]
            if matches!(capture_source, CaptureSource::Wayland(_)) {
                drop(capture_source);
                if let Some(old_portal) = wayland_portal.take() {
                    old_portal.shutdown().await;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                let fresh =
                    match crate::platform::wayland_portal::WaylandPortalSession::open(!view_only)
                        .await
                    {
                        Ok(fresh) => fresh,
                        Err(open_err) => {
                            let reason = classify_media_start_rejection(
                                &open_err,
                                virtual_display.is_some(),
                            );
                            drop(virtual_display);
                            return Err((open_err, reason));
                        }
                    };
                let arc = Arc::new(fresh);
                *wayland_portal = Some(arc.clone());
                capture_source = CaptureSource::Wayland(arc);
                return match try_start_encoder(&capture_source, format, pref) {
                    Ok((format, encoder)) => Ok(PreparedBroadcastMedia {
                        format,
                        stream_pref: pref,
                        initial_bitrate_mbps: pref.target_bitrate_mbps,
                        capture_source,
                        virtual_display,
                        encoder,
                    }),
                    Err(retry_err) => {
                        let reason = classify_media_start_rejection(
                            &retry_err,
                            virtual_display.is_some(),
                        );
                        drop(capture_source);
                        if let Some(failed_portal) = wayland_portal.take() {
                            failed_portal.shutdown().await;
                        }
                        if virtual_display.is_some() {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        drop(virtual_display);
                        Err((retry_err, reason))
                    }
                };
            }

            if should_fallback_fixed_to_virtual(
                target,
                virtual_display.is_some(),
                display::virtual_display_supported().is_ok(),
            ) {
                eprintln!(
                    "Fixed display capture/encoder unavailable ({first_error:#}); falling back to adaptive virtual display."
                );
                drop(capture_source);
                match create_virtual_capture_source(
                    VirtualResolution::Adaptive,
                    pref,
                    requested_codec,
                    requested_hdr,
                )
                .await
                {
                    Ok((virt_format, virt_source, virt_display)) => {
                        match try_start_encoder(
                            &virt_source,
                            virt_format,
                            pref,
                            #[cfg(target_os = "macos")]
                            &audio_tx,
                        ) {
                            Ok(pair) => {
                                capture_source = virt_source;
                                virtual_display = Some(virt_display);
                                pair
                            }
                            Err(retry_err) => {
                                let reason = classify_media_start_rejection(&retry_err, true);
                                drop(virt_source);
                                drop(virt_display);
                                return Err((retry_err, reason));
                            }
                        }
                    }
                    Err((virt_err, _)) => {
                        eprintln!(
                            "Virtual display fallback failed ({virt_err:#}); rejecting with original error."
                        );
                        let reason = classify_media_start_rejection(&first_error, true);
                        return Err((first_error, reason));
                    }
                }
            } else {
                let reason =
                    classify_media_start_rejection(&first_error, virtual_display.is_some());
                return Err((first_error, reason));
            }
        }
    };

    Ok(PreparedBroadcastMedia {
        format,
        stream_pref: pref,
        initial_bitrate_mbps: pref.target_bitrate_mbps,
        capture_source,
        virtual_display,
        encoder,
        #[cfg(target_os = "macos")]
        audio_rx,
    })
}

#[allow(clippy::too_many_arguments)]
fn finalize_broadcast(
    prepared: PreparedBroadcastMedia,
    peer_id: u64,
    addr: SocketAddr,
    can_control: bool,
    becomes_controller: bool,
    session: PeerSession,
    view_only_state: Arc<AtomicBool>,
    control_mode_state: Arc<AtomicU8>,
    privacy_screen: bool,
) -> Result<ActiveBroadcast> {
    let view_only = view_only_state.load(Ordering::Acquire);
    let PreparedBroadcastMedia {
        format,
        stream_pref,
        initial_bitrate_mbps,
        capture_source,
        virtual_display,
        encoder,
        #[cfg(target_os = "macos")]
        audio_rx,
    } = prepared;

    let captured_display_id = match &capture_source {
        CaptureSource::Monitor(monitor) => monitor.id().ok(),
        #[cfg(target_os = "linux")]
        CaptureSource::Wayland(_) => None,
    };
    let virtual_display_id = virtual_display.as_ref().and(captured_display_id);
    let active_display_id = captured_display_id
        .map(display::format_display_id)
        .unwrap_or_else(|| "wayland-primary".to_owned());
    let privacy_target = PrivacyTarget {
        is_virtual_display: virtual_display.is_some(),
        captured_display_id,
    };
    let privacy_guard = privacy_screen.then(|| PrivacyScreenGuard::activate(privacy_target));
    if privacy_guard.is_some() {
        encoder.keyframe_trigger().request();
    }

    let desktop = match capture_source {
        CaptureSource::Monitor(monitor) => NativeDesktop::new(view_only, monitor)?,
        #[cfg(target_os = "linux")]
        CaptureSource::Wayland(portal) => NativeDesktop::new_wayland(
            view_only,
            portal,
            u32::from(format.width),
            u32::from(format.height),
        )?,
    };
    let virtual_gamepads = (!view_only).then(crate::gamepad::VirtualGamepadHost::new);
    let coherence_atlas = Arc::new(crate::coherence_atlas::CoherenceAtlasBridge::new());
    codec::attach_coherence_atlas(&encoder, Arc::clone(&coherence_atlas));
    let aux_peers = Arc::new(StdMutex::new(Vec::new()));
    let cursor_watcher = CursorWatcher::start(aux_peers.clone())?;
    let static_has_peers_ref = aux_peers.clone();
    let static_atlas_ref = Arc::clone(&coherence_atlas);
    let static_send_peers_ref = aux_peers.clone();
    let static_overlay = crate::static_overlay::HostStaticOverlayWatcher::start(
        captured_display_id,
        format,
        Arc::new(move || {
            // Suppress full-desktop lossless RGB overlay while Coherence GPU Atlas is active
            // so static monitor screenshots never overwrite the packed per-window Atlas stream.
            if static_atlas_ref.is_desired_active() || static_atlas_ref.is_published_active() {
                return false;
            }
            static_has_peers_ref
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .any(|aux| matches!(aux, PeerAux::Quic(_)))
        }),
        Arc::new(move |batch| {
            let senders = static_send_peers_ref
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            for aux in senders {
                aux.send_static_frame(batch.clone());
            }
        }),
    );
    let audio_peers = aux_peers.clone();
    let audio_sink: AudioSink = Arc::new(move |frame| {
        let senders = audio_peers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for aux in senders {
            aux.send_audio(frame.clone());
        }
    });
    #[cfg(target_os = "macos")]
    let audio_capture = HostAudioCapture::start_macos(audio_sink, audio_rx);
    #[cfg(target_os = "windows")]
    let audio_capture = HostAudioCapture::start_windows(audio_sink);
    #[cfg(target_os = "linux")]
    let audio_capture = HostAudioCapture::start_linux(audio_sink);

    let (peer_events_tx, peer_events_rx) = mpsc::channel(256);
    let mut abr_tick = time::interval(ABR_POLL_INTERVAL);
    abr_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let abr = AbrController::new(format, initial_bitrate_mbps, Instant::now());
    encoder.bitrate_control().set_bps(Some(abr.applied_bps()));
    let (pacer_bitrate_tx, _) = watch::channel(u64::from(abr.applied_bps()));
    crate::debug::set_host_broadcast_started(
        format,
        abr.applied_bps(),
        abr.ceiling_bps(),
        abr.floor_bps(),
        initial_bitrate_mbps,
    );
    let controller_id = becomes_controller.then_some(peer_id);
    let mic_access = MicAccessState::new(view_only_state, control_mode_state, controller_id);
    let mut desktop = desktop;
    let monitor_bounds = desktop.active_monitor_bounds().ok();
    let input_worker = crate::input_worker::HostInputWorker::spawn(move |input| {
        if let Err(err) = desktop.input(input) {
            eprintln!("Host input worker injection error: {err:#}");
        }
    })
    .context("Failed to spawn dedicated host input worker thread.")?;
    let mut broadcast = ActiveBroadcast {
        format,
        view_only,
        stream_pref,
        active_display_id,
        virtual_display_id,
        sequence_offset: 0,
        last_sequence: None,
        media: Some(BroadcastMedia {
            encoder,
            monitor_bounds,
            input_worker,
            virtual_gamepads,
            cursor_watcher,
            static_overlay,
            _audio_capture: audio_capture,
        }),
        virtual_display,
        sidecar: crate::sidecar::SidecarHostTracker::new(),
        privacy_target,
        privacy_screen: privacy_guard,
        #[cfg(target_os = "macos")]
        _display_awake: crate::platform::macos_power::ActiveDisplayAwakeGuard::acquire(),
        aux_peers,
        mic_sink: Arc::new(StdMutex::new(None)),
        mic_peers: HashSet::new(),
        mic_access,
        coherence_atlas,
        coherence: None,
        coherence_pointer_down: false,
        peer_events_tx,
        peer_events_rx,
        peer_order: Vec::new(),
        peers: HashMap::new(),
        pending_attaches: HashSet::new(),
        controller_id,
        abr,
        abr_tick,
        pacer_bitrate_tx,
        keyframes: KeyframeCoalescer::default(),
        latest_max_rtt: Duration::ZERO,
        stats: HostStats::new(),
    };
    let is_webrtc = matches!(session, PeerSession::WebRtc(_));
    let (supported_codecs, hdr_allowed) = if is_webrtc {
        (codec_bit(format.codec), false)
    } else {
        (stream_pref.supported_codecs, stream_pref.hdr)
    };
    broadcast.add_peer(PeerAttached {
        peer_id,
        addr,
        can_control,
        supported_codecs,
        hdr_allowed,
        is_webrtc,
        session,
    });
    Ok(broadcast)
}

#[allow(clippy::too_many_arguments)]
async fn start_first_broadcast(
    pending: PendingHostSession,
    peer_id: u64,
    target: HostDisplayTarget,
    view_only_state: Arc<AtomicBool>,
    control_mode: HostControlMode,
    control_mode_state: Arc<AtomicU8>,
    privacy_screen: bool,
    #[cfg(target_os = "linux")] wayland_portal: &mut Option<
        Arc<crate::platform::wayland_portal::WaylandPortalSession>,
    >,
) -> Result<ActiveBroadcast> {
    let view_only = view_only_state.load(Ordering::Acquire);
    #[cfg(target_os = "macos")]
    crate::platform::macos_power::wake_display_once();
    let pref = pending.stream_preference();
    let prepared = match prepare_broadcast_media(
        pref,
        target,
        view_only,
        #[cfg(target_os = "linux")]
        wayland_portal,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err((error, reason)) => {
            pending.reject(reason);
            return Err(error);
        }
    };
    let (can_control, becomes_controller) = resolve_new_peer_access(view_only, control_mode, false);
    let peer_view_only = !can_control;
    let receive_dir = (!peer_view_only).then(crate::clipboard::remote_receive_dir);
    let staging_dir = (!peer_view_only).then(default_file_staging_dir);
    let addr = pending.peer_address();
    let supports_rfi = codec::encoder_supports_rfi(&prepared.encoder);
    let session = pending
        .with_file_staging_dir(staging_dir)
        .start_with_rfi_options(
            prepared.format,
            Some(peer_view_only),
            receive_dir,
            supports_rfi,
        )
        .await?;
    finalize_broadcast(
        prepared,
        peer_id,
        addr,
        can_control,
        becomes_controller,
        PeerSession::Quic(session),
        view_only_state,
        control_mode_state,
        privacy_screen,
    )
}

#[allow(clippy::too_many_arguments)]
async fn start_first_webrtc_broadcast(
    pending: PendingWebRtcPeer,
    bind_ip: Ipv4Addr,
    candidates: &[Ipv4Addr],
    peer_id: u64,
    target: HostDisplayTarget,
    view_only_state: Arc<AtomicBool>,
    control_mode: HostControlMode,
    control_mode_state: Arc<AtomicU8>,
    privacy_screen: bool,
    #[cfg(target_os = "linux")] wayland_portal: &mut Option<
        Arc<crate::platform::wayland_portal::WaylandPortalSession>,
    >,
) -> Result<(String, Format, bool, ActiveBroadcast)> {
    let view_only = view_only_state.load(Ordering::Acquire);
    #[cfg(target_os = "macos")]
    crate::platform::macos_power::wake_display_once();
    let pref = pending.stream_preference();
    let prepared = prepare_broadcast_media(
        pref,
        target,
        view_only,
        #[cfg(target_os = "linux")]
        wayland_portal,
    )
    .await
    .map_err(|(error, _)| error)?;
    let format = prepared.format;
    anyhow::ensure!(
        !format.hdr && pending.supports_codec(format.codec),
        "Encoder selected {:?} (hdr={}), which is unsupported by the browser WebRTC offer.",
        format.codec,
        format.hdr
    );
    let effective_view_only = view_only || pending.view_only();
    let (can_control, becomes_controller) =
        resolve_new_peer_access(effective_view_only, control_mode, false);
    let addr = pending.peer_address();
    let (answer_sdp, session) = pending
        .start(bind_ip, candidates, format, !can_control)
        .await?;
    let broadcast = finalize_broadcast(
        prepared,
        peer_id,
        addr,
        can_control,
        becomes_controller,
        PeerSession::WebRtc(session),
        view_only_state,
        control_mode_state,
        privacy_screen,
    )?;
    Ok((answer_sdp, format, can_control, broadcast))
}

fn try_start_encoder(
    capture_source: &CaptureSource,
    format: Format,
    pref: StreamPreference,
    #[cfg(target_os = "macos")] audio_tx: &std::sync::mpsc::SyncSender<Vec<i16>>,
) -> Result<(Format, Encoder)> {
    let mut last_error = None;
    for candidate in encoder_candidates(format, pref.supported_codecs, pref.hdr) {
        let start_bitrate_mbps = pref.target_bitrate_mbps.or_else(|| {
            let initial_bps = codec::abr_initial_bitrate(candidate, None);
            (initial_bps < codec::target_bitrate(candidate))
                .then(|| ((initial_bps + 500_000) / 1_000_000) as u16)
        });
        let attempt = match capture_source {
            CaptureSource::Monitor(monitor) => {
                #[cfg(target_os = "macos")]
                {
                    Encoder::start_with_stream(
                        candidate,
                        monitor,
                        Some(audio_tx.clone()),
                        start_bitrate_mbps,
                    )
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Encoder::start_with_bitrate(candidate, monitor, start_bitrate_mbps)
                }
            }
            #[cfg(target_os = "linux")]
            CaptureSource::Wayland(portal) => {
                Encoder::start_wayland(candidate, portal.clone(), start_bitrate_mbps)
            }
        };
        match attempt {
            Ok(encoder) => return Ok((candidate, encoder)),
            Err(error) => {
                eprintln!(
                    "Encoder unavailable for {:?} (hdr={}): {error:#}; trying fallback",
                    candidate.codec, candidate.hdr
                );
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("Encoder unavailable.")))
}

fn encoder_candidates(
    initial: Format,
    viewer_supported_mask: u8,
    requested_hdr: bool,
) -> Vec<Format> {
    let mut candidates = vec![initial];
    if initial.hdr {
        candidates.push(Format {
            hdr: false,
            ..initial
        });
    }
    if initial.codec == Codec::Av1 {
        let viewer_allows_hevc =
            viewer_supported_mask == 0 || (viewer_supported_mask & CODEC_BIT_HEVC) != 0;
        if viewer_allows_hevc && codec::supports_hevc_encode() {
            if codec::resolve_hdr_enabled(Codec::Hevc, requested_hdr) {
                candidates.push(Format {
                    codec: Codec::Hevc,
                    hdr: true,
                    ..initial
                });
            }
            candidates.push(Format {
                codec: Codec::Hevc,
                hdr: false,
                ..initial
            });
        }
    }
    if initial.codec != Codec::H264 {
        candidates.push(Format {
            codec: Codec::H264,
            hdr: false,
            ..initial
        });
    }
    candidates
}

const fn codec_bit(codec: Codec) -> u8 {
    match codec {
        Codec::H264 => CODEC_BIT_H264,
        Codec::Hevc => CODEC_BIT_HEVC,
        Codec::Av1 => CODEC_BIT_AV1,
    }
}

const fn effective_codec_mask(raw_mask: u8) -> u8 {
    if raw_mask == 0 {
        CODEC_BIT_H264 | CODEC_BIT_HEVC | CODEC_BIT_AV1
    } else {
        raw_mask | CODEC_BIT_H264
    }
}

pub(crate) fn viewer_supports_active_format(active: Format, pref: StreamPreference) -> bool {
    if active.hdr && !pref.hdr {
        return false;
    }
    if pref.supported_codecs == 0 {
        return true;
    }
    let effective_mask = pref.supported_codecs | CODEC_BIT_H264;
    let active_bit = codec_bit(active.codec);
    (effective_mask & active_bit) != 0
}

/// Computes the highest-quality common broadcast format compatible with all connected
/// peers plus an incoming peer. Returns `Some((target_format, common_codec_mask))`,
/// or `None` if an active WebRTC peer would require an unsupported mid-session codec change.
pub(crate) fn resolve_common_downgraded_format(
    active: Format,
    existing_peers: &[(u8, bool, bool)],
    incoming: StreamPreference,
    host_supported_mask: u8,
) -> Option<(Format, u8)> {
    let mut common_codecs =
        (host_supported_mask | CODEC_BIT_H264) & effective_codec_mask(incoming.supported_codecs);
    let mut common_hdr = active.hdr && incoming.hdr;
    for &(peer_codecs, peer_hdr, _) in existing_peers {
        common_codecs &= effective_codec_mask(peer_codecs);
        common_hdr &= peer_hdr;
    }
    let next_codec = if (common_codecs & codec_bit(active.codec)) != 0 {
        active.codec
    } else if (common_codecs & CODEC_BIT_AV1) != 0 {
        Codec::Av1
    } else if (common_codecs & CODEC_BIT_HEVC) != 0 {
        Codec::Hevc
    } else {
        Codec::H264
    };
    if next_codec != active.codec
        && existing_peers
            .iter()
            .any(|&(_, _, is_webrtc)| is_webrtc)
    {
        return None;
    }
    if next_codec == Codec::H264 {
        common_hdr = false;
    }
    Some((
        Format {
            codec: next_codec,
            hdr: common_hdr,
            ..active
        },
        common_codecs,
    ))
}

pub(crate) fn resolve_new_peer_access(
    host_view_only: bool,
    mode: HostControlMode,
    has_controller: bool,
) -> (bool, bool) {
    if host_view_only {
        return (false, false);
    }
    match mode {
        HostControlMode::Collaborative => (true, !has_controller),
        HostControlMode::SingleController => {
            let becomes_controller = !has_controller;
            (becomes_controller, becomes_controller)
        }
    }
}

pub(crate) fn allows_peer_input(
    host_view_only: bool,
    mode: HostControlMode,
    controller_id: Option<u64>,
    peer_id: u64,
    peer_can_control: bool,
) -> bool {
    if host_view_only || !peer_can_control {
        return false;
    }
    match mode {
        HostControlMode::Collaborative => true,
        HostControlMode::SingleController => controller_id == Some(peer_id),
    }
}

pub(crate) fn allows_display_switch(
    host_view_only: bool,
    mode: HostControlMode,
    controller_id: Option<u64>,
    peer_id: u64,
    peer_can_control: bool,
) -> bool {
    allows_peer_input(
        host_view_only,
        mode,
        controller_id,
        peer_id,
        peer_can_control,
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DisplaySwitchPlan {
    AlreadyActive,
    NotFound,
    SwitchTo { target_id: String, is_virtual: bool },
}

pub(crate) fn resolve_active_display_id(
    displays: &[HostDisplayDescriptor],
    current_id: &str,
) -> String {
    if displays.iter().any(|d| d.id == current_id) {
        return current_id.to_owned();
    }
    displays
        .iter()
        .find(|d| d.is_primary)
        .or_else(|| displays.first())
        .map(|d| d.id.clone())
        .unwrap_or_else(|| current_id.to_owned())
}

pub(crate) fn plan_display_switch(
    displays: &[HostDisplayDescriptor],
    current_id: &str,
    requested_id: &str,
) -> DisplaySwitchPlan {
    let requested = requested_id.trim();
    if requested.is_empty() {
        return DisplaySwitchPlan::NotFound;
    }
    let Some(target) = displays.iter().find(|d| d.id == requested) else {
        return DisplaySwitchPlan::NotFound;
    };
    if target.id == current_id {
        return DisplaySwitchPlan::AlreadyActive;
    }
    DisplaySwitchPlan::SwitchTo {
        target_id: target.id.clone(),
        is_virtual: target.is_virtual,
    }
}

struct CursorWatcher {
    stop: Arc<AtomicBool>,
    latest: Arc<StdMutex<Option<CursorUpdate>>>,
    worker: Option<JoinHandle<()>>,
}

impl CursorWatcher {
    fn start(aux_peers: Arc<StdMutex<Vec<PeerAux>>>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let latest = Arc::new(StdMutex::new(None));
        let worker_latest = latest.clone();
        let worker = thread::Builder::new()
            .name("host-cursor".into())
            .spawn(move || {
                #[allow(unused_mut)]
                let mut detector = codec::CursorDetector::new();
                let mut last: Option<CursorUpdate> = None;
                while !worker_stop.load(Ordering::Acquire) {
                    let update = detector.poll();
                    if last.as_ref() != Some(&update) {
                        last = Some(update.clone());
                        *worker_latest
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some(update.clone());
                        let senders = aux_peers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clone();
                        for aux in senders {
                            aux.send_cursor(update.clone());
                        }
                    }
                    thread::park_timeout(Duration::from_millis(20));
                }
            })?;
        Ok(Self {
            stop,
            latest,
            worker: Some(worker),
        })
    }

    fn latest_cursor(&self) -> Option<CursorUpdate> {
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for CursorWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

/// Computes the stream/encoding FPS for a virtual display session so that Apollo-style
/// 2x virtual display refresh rates (e.g. 120Hz display for a 60fps stream) do not
/// accidentally double the encoded stream framerate.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn resolve_virtual_stream_fps(
    target_spec_fps: u32,
    actual_display_fps: u16,
    max_fps: Option<u16>,
) -> u16 {
    let max_fps_limit = remoters_core::video::MAX_FPS;
    let target = target_spec_fps.clamp(30, u32::from(max_fps_limit)) as u16;
    let capped = match max_fps {
        Some(cap) => target.min(cap.clamp(30, max_fps_limit)),
        None => target,
    };
    actual_display_fps.clamp(30, max_fps_limit).min(capped)
}

#[cfg(test)]
mod tests {
    use remoters_core::{
        session::{CODEC_BIT_AV1, CODEC_BIT_H264, CODEC_BIT_HEVC, StreamPreference},
        video::{Codec, Format},
    };

    use super::{
        HostControlMode, allows_peer_input, resolve_common_downgraded_format,
        resolve_new_peer_access, resolve_virtual_stream_fps, sync_privacy_guard,
        viewer_supports_active_format,
    };
    use crate::privacy::{PrivacyScreenGuard, PrivacyTarget};

    #[test]
    fn privacy_guard_sync_activates_toggles_and_restores_cleanly() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let activations = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let target = PrivacyTarget {
            is_virtual_display: true,
            captured_display_id: Some(42),
        };
        let mut slot: Option<PrivacyScreenGuard> = None;

        let make_guard = |t: PrivacyTarget,
                          acts: &Arc<AtomicUsize>,
                          drps: &Arc<AtomicUsize>|
         -> PrivacyScreenGuard {
            acts.fetch_add(1, Ordering::SeqCst);
            let d = drps.clone();
            PrivacyScreenGuard::new_for_test(
                t,
                vec![700_001],
                Box::new(move || {
                    d.fetch_add(1, Ordering::SeqCst);
                }),
            )
        };

        // Turning off when already off is a no-op.
        assert!(!sync_privacy_guard(&mut slot, target, false, |t| {
            make_guard(t, &activations, &drops)
        }));
        assert!(slot.is_none());
        assert_eq!(activations.load(Ordering::SeqCst), 0);

        // Turning on engages the guard once.
        assert!(sync_privacy_guard(&mut slot, target, true, |t| {
            make_guard(t, &activations, &drops)
        }));
        assert!(slot.is_some());
        assert_eq!(activations.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        // Repeatedly setting enabled=true does not re-create the guard.
        assert!(!sync_privacy_guard(&mut slot, target, true, |t| {
            make_guard(t, &activations, &drops)
        }));
        assert_eq!(activations.load(Ordering::SeqCst), 1);

        // Toggling off drops the guard immediately.
        assert!(sync_privacy_guard(&mut slot, target, false, |t| {
            make_guard(t, &activations, &drops)
        }));
        assert!(slot.is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        // Re-enabling and then dropping the slot cleans up on teardown.
        assert!(sync_privacy_guard(&mut slot, target, true, |t| {
            make_guard(t, &activations, &drops)
        }));
        assert_eq!(activations.load(Ordering::SeqCst), 2);
        drop(slot);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn virtual_stream_fps_keeps_target_when_display_runs_at_double_refresh() {
        // 60fps stream on a 120Hz virtual display stays at 60fps encoding.
        assert_eq!(resolve_virtual_stream_fps(60, 120, None), 60);
        // 30fps stream on a 60Hz virtual display stays at 30fps encoding.
        assert_eq!(resolve_virtual_stream_fps(30, 60, None), 30);
        // If monitor only supports 60Hz when 120fps was requested, cap to actual 60Hz.
        assert_eq!(resolve_virtual_stream_fps(120, 60, None), 60);
        // Explicit viewer max_fps cap still applies.
        assert_eq!(resolve_virtual_stream_fps(120, 120, Some(90)), 90);
        // Dual-mode high-refresh rates above 120 Hz pass through uncapped up to 360 Hz.
        assert_eq!(resolve_virtual_stream_fps(160, 160, None), 160);
        assert_eq!(resolve_virtual_stream_fps(240, 240, None), 240);
        assert_eq!(resolve_virtual_stream_fps(320, 320, None), 320);
        assert_eq!(resolve_virtual_stream_fps(320, 320, Some(240)), 240);
        assert_eq!(resolve_virtual_stream_fps(360, 360, None), 360);
    }

    #[test]
    fn host_control_mode_and_permission_gating_work_across_modes() {
        assert_eq!(
            HostControlMode::from_u8(HostControlMode::Collaborative.as_u8()),
            HostControlMode::Collaborative
        );
        assert_eq!(
            HostControlMode::from_u8(HostControlMode::SingleController.as_u8()),
            HostControlMode::SingleController
        );

        // Collaborative (default): all peers can control simultaneously unless host is view-only.
        assert_eq!(
            resolve_new_peer_access(false, HostControlMode::Collaborative, false),
            (true, true)
        );
        assert_eq!(
            resolve_new_peer_access(false, HostControlMode::Collaborative, true),
            (true, false)
        );
        assert!(allows_peer_input(
            false,
            HostControlMode::Collaborative,
            Some(1),
            2,
            true
        ));

        // SingleController: 1st peer controls, 2nd peer is view-only; after 1st leaves, 3rd promotes.
        assert_eq!(
            resolve_new_peer_access(false, HostControlMode::SingleController, false),
            (true, true)
        );
        assert_eq!(
            resolve_new_peer_access(false, HostControlMode::SingleController, true),
            (false, false)
        );
        assert!(allows_peer_input(
            false,
            HostControlMode::SingleController,
            Some(1),
            1,
            true
        ));
        assert!(!allows_peer_input(
            false,
            HostControlMode::SingleController,
            Some(1),
            2,
            false
        ));

        // Host view-only overrides both modes.
        assert_eq!(
            resolve_new_peer_access(true, HostControlMode::Collaborative, false),
            (false, false)
        );
        assert!(!allows_peer_input(
            true,
            HostControlMode::Collaborative,
            Some(1),
            1,
            true
        ));

        // Per-offer view-only WebRTC peer cannot control or inject input even when host allows control.
        let host_view_only = false;
        let offer_view_only = true;
        let (peer_can_control, becomes_controller) = resolve_new_peer_access(
            host_view_only || offer_view_only,
            HostControlMode::Collaborative,
            false,
        );
        assert!(!peer_can_control);
        assert!(!becomes_controller);
        assert!(!allows_peer_input(
            host_view_only,
            HostControlMode::Collaborative,
            None,
            42,
            peer_can_control,
        ));
        assert!(!allows_peer_input(
            host_view_only,
            HostControlMode::SingleController,
            Some(42),
            42,
            peer_can_control,
        ));
    }

    #[test]
    fn viewer_compatibility_checks_codec_mask_and_hdr() {
        let h264_sdr = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let hevc_hdr = Format {
            codec: Codec::Hevc,
            hdr: true,
            ..h264_sdr
        };
        let av1_sdr = Format {
            codec: Codec::Av1,
            hdr: false,
            ..h264_sdr
        };

        assert!(viewer_supports_active_format(
            h264_sdr,
            StreamPreference::default()
        ));
        assert!(viewer_supports_active_format(
            av1_sdr,
            StreamPreference {
                supported_codecs: CODEC_BIT_H264 | CODEC_BIT_HEVC | CODEC_BIT_AV1,
                ..StreamPreference::default()
            }
        ));
        assert!(!viewer_supports_active_format(
            av1_sdr,
            StreamPreference {
                supported_codecs: CODEC_BIT_H264 | CODEC_BIT_HEVC,
                ..StreamPreference::default()
            }
        ));
        assert!(!viewer_supports_active_format(
            hevc_hdr,
            StreamPreference {
                supported_codecs: CODEC_BIT_H264 | CODEC_BIT_HEVC,
                hdr: false,
                ..StreamPreference::default()
            }
        ));
        assert!(viewer_supports_active_format(
            hevc_hdr,
            StreamPreference {
                supported_codecs: CODEC_BIT_H264 | CODEC_BIT_HEVC,
                hdr: true,
                ..StreamPreference::default()
            }
        ));
    }

    #[test]
    fn common_format_downgrade_handles_heterogeneous_peers_and_webrtc() {
        let hevc_sdr = Format {
            codec: Codec::Hevc,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let hevc_hdr = Format {
            hdr: true,
            ..hevc_sdr
        };
        let av1_sdr = Format {
            codec: Codec::Av1,
            ..hevc_sdr
        };
        let all_codecs = CODEC_BIT_H264 | CODEC_BIT_HEVC | CODEC_BIT_AV1;

        // Mac (HEVC SDR) + Windows peer missing HEVC (H264|AV1) -> downgrades to H264 SDR.
        let (target, mask) = resolve_common_downgraded_format(
            hevc_sdr,
            &[(CODEC_BIT_H264 | CODEC_BIT_HEVC, false, false)],
            StreamPreference {
                supported_codecs: CODEC_BIT_H264 | CODEC_BIT_AV1,
                hdr: false,
                ..StreamPreference::default()
            },
            all_codecs,
        )
        .expect("should downgrade to H264 SDR");
        assert_eq!(target.codec, Codec::H264);
        assert!(!target.hdr);
        assert_eq!(mask, CODEC_BIT_H264);

        // AV1 peer + HEVC-only peer -> downgrades to HEVC SDR.
        let (target, mask) = resolve_common_downgraded_format(
            av1_sdr,
            &[(all_codecs, false, false)],
            StreamPreference {
                supported_codecs: CODEC_BIT_H264 | CODEC_BIT_HEVC,
                hdr: false,
                ..StreamPreference::default()
            },
            all_codecs,
        )
        .expect("should downgrade AV1 to HEVC SDR");
        assert_eq!(target.codec, Codec::Hevc);
        assert!(!target.hdr);
        assert_eq!(mask, CODEC_BIT_H264 | CODEC_BIT_HEVC);

        // Mac (HEVC HDR) + Win SDR viewer (supports HEVC, hdr=false) -> keeps HEVC, drops HDR.
        let (target, _) = resolve_common_downgraded_format(
            hevc_hdr,
            &[(CODEC_BIT_H264 | CODEC_BIT_HEVC, true, false)],
            StreamPreference {
                supported_codecs: CODEC_BIT_H264 | CODEC_BIT_HEVC,
                hdr: false,
                ..StreamPreference::default()
            },
            all_codecs,
        )
        .expect("should strip HDR while keeping HEVC");
        assert_eq!(target.codec, Codec::Hevc);
        assert!(!target.hdr);

        // Active WebRTC peer cannot change codec mid-session.
        assert!(
            resolve_common_downgraded_format(
                hevc_sdr,
                &[(CODEC_BIT_H264 | CODEC_BIT_HEVC, false, true)],
                StreamPreference {
                    supported_codecs: CODEC_BIT_H264,
                    hdr: false,
                    ..StreamPreference::default()
                },
                all_codecs,
            )
            .is_none()
        );
    }

    #[test]
    fn keyframe_coalescer_collapses_bursts_and_flushes_after_100ms() {
        use std::time::{Duration, Instant};

        use super::{KEYFRAME_COALESCE_WINDOW, KeyframeAction, KeyframeCoalescer};

        let t0 = Instant::now();
        let mut coalescer = KeyframeCoalescer::default();

        // First loss-recovery request fires immediately.
        assert_eq!(
            coalescer.request_loss_recovery(t0),
            KeyframeAction::LossRecovery
        );

        // Burst of 10 peer requests inside the 100ms window coalesces into zero immediate triggers.
        for ms in [10, 20, 35, 50, 75, 95] {
            assert_eq!(
                coalescer.request_loss_recovery(t0 + Duration::from_millis(ms)),
                KeyframeAction::None
            );
        }

        // Still inside 100ms window: polling pending does not fire early.
        assert_eq!(
            coalescer.poll_pending(t0 + Duration::from_millis(99)),
            KeyframeAction::None
        );

        // Once 100ms elapses, exactly one coalesced recovery fires.
        let t1 = t0 + KEYFRAME_COALESCE_WINDOW;
        assert_eq!(coalescer.poll_pending(t1), KeyframeAction::LossRecovery);
        assert_eq!(
            coalescer.poll_pending(t1 + Duration::from_millis(10)),
            KeyframeAction::None
        );

        // An IDR request arriving inside cooldown upgrades the pending latch to ForceIdr.
        assert_eq!(
            coalescer.request_loss_recovery(t1 + Duration::from_millis(20)),
            KeyframeAction::None
        );
        assert_eq!(
            coalescer.request_idr_coalesced(t1 + Duration::from_millis(30)),
            KeyframeAction::None
        );
        assert_eq!(
            coalescer.poll_pending(t1 + KEYFRAME_COALESCE_WINDOW),
            KeyframeAction::ForceIdr
        );

        // Immediate IDR (e.g. new viewer join) clears pending latches and starts a fresh cooldown.
        let t2 = t1 + KEYFRAME_COALESCE_WINDOW + Duration::from_millis(10);
        coalescer.record_immediate_idr(t2);
        assert_eq!(
            coalescer.request_loss_recovery(t2 + Duration::from_millis(20)),
            KeyframeAction::None
        );
    }

    #[test]
    fn fanout_idr_policy_isolates_slow_peer_from_healthy_viewers() {
        use super::should_request_fanout_idr;

        // No drops -> no IDR.
        assert!(!should_request_fanout_idr(1, 1, 0));
        assert!(!should_request_fanout_idr(3, 3, 0));

        // Single peer drops -> request IDR (throttled by coalescer).
        assert!(should_request_fanout_idr(1, 0, 1));

        // Multi-peer: 1 slow peer drops while 1+ healthy peers succeed -> NO global IDR storm!
        assert!(!should_request_fanout_idr(2, 1, 1));
        assert!(!should_request_fanout_idr(4, 3, 1));
        assert!(!should_request_fanout_idr(4, 1, 3));

        // Multi-peer: ALL peers drop simultaneously -> request coalesced IDR.
        assert!(should_request_fanout_idr(2, 0, 2));
    }

    #[test]
    fn abr_backlog_threshold_matches_two_frames_and_clamps_bounds() {
        use super::{
            ABR_MAX_BACKLOG_THRESHOLD_BYTES, ABR_MIN_BACKLOG_THRESHOLD_BYTES,
            abr_backlog_threshold_bytes,
        };

        // Low bitrate clamps to 256 KiB floor.
        assert_eq!(
            abr_backlog_threshold_bytes(5_000_000, 60),
            ABR_MIN_BACKLOG_THRESHOLD_BYTES
        );
        // 4K 120 Hz at 72.5 Mbps (2 * 75.5 KiB = 151 KiB) stays at 256 KiB floor so
        // 120 KB keyframe bursts never trigger false backlog congestion.
        assert_eq!(
            abr_backlog_threshold_bytes(72_500_000, 120),
            ABR_MIN_BACKLOG_THRESHOLD_BYTES
        );
        // 80 Mbps at 60 fps -> 2 * 166,666 = 333,332 bytes (~2 frames).
        assert_eq!(abr_backlog_threshold_bytes(80_000_000, 60), 333_332);
        // Very high bitrate clamps to 384 KiB ceiling (75% of 512 KiB send buffer).
        assert_eq!(
            abr_backlog_threshold_bytes(150_000_000, 60),
            ABR_MAX_BACKLOG_THRESHOLD_BYTES
        );
        // Zero fps is safely guarded.
        assert_eq!(
            abr_backlog_threshold_bytes(50_000_000, 0),
            ABR_MAX_BACKLOG_THRESHOLD_BYTES
        );
    }

    #[test]
    fn peer_transport_abr_state_surfaces_min_rtt_backlog_loss_rate_and_drops() {
        use std::time::{Duration, Instant};

        use remoters_core::session::TransportStats;

        use super::{PeerTransportAbrState, PeerTransportSnapshot, abr_backlog_threshold_bytes};
        use crate::codec::{AbrController, AbrSignal};

        let format = Format {
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            frames_per_second: 120,
            hdr: false,
        };
        let t_start = Instant::now();
        let mut abr = AbrController::new(format, None, t_start);
        assert_eq!(abr.applied_bps(), 30_000_000);
        // Complete clean slow-start probe to reach steady-state 72.5 Mbps before testing
        // steady-state transport congestion backoff.
        let mut t0 = t_start;
        for _ in 0..15 {
            t0 += Duration::from_millis(200);
            let _ = abr.update(AbrSignal::default(), t0);
        }
        assert_eq!(abr.applied_bps(), 72_500_000);
        let threshold = abr_backlog_threshold_bytes(abr.applied_bps(), format.frames_per_second);
        assert_eq!(threshold, 256 * 1024);

        let initial = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: 10_000_000,
                rtt: Duration::from_millis(4),
                lost_packets: 10,
                ..Default::default()
            },
            min_rtt: Some(Duration::from_millis(3)),
            datagram_backlog_bytes: 0,
            congestion_events: 2,
            dropped_frames: 1,
            ..Default::default()
        };
        let mut tracker = PeerTransportAbrState::from_initial(initial, t0);

        // Clean poll with 120 KB keyframe burst, 0.3% Wi-Fi loss (5 / 1,500 pkts),
        // Quinn congestion_event, and +18 ms RTT jitter stays completely uncongested.
        let t1 = t0 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap1 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: initial.stats.tx_bytes + 1_800_000,
                rtt: Duration::from_millis(21),
                lost_packets: initial.stats.lost_packets + 5,
                ..Default::default()
            },
            min_rtt: Some(Duration::from_millis(3)),
            datagram_backlog_bytes: 120 * 1024,
            congestion_events: initial.congestion_events + 1,
            dropped_frames: initial.dropped_frames,
            ..initial
        };
        tracker.observe(snap1, threshold, t1, &mut signal);
        assert!(!signal.is_congested());
        assert_eq!(signal.tx_bytes_delta, 1_800_000);
        assert_eq!(signal.lost_packets_delta, 5);
        assert_eq!(signal.congestion_events_delta, 1);
        assert_eq!(abr.update(signal, t1), None);

        // Two consecutive ticks (400 ms) crossing the 256 KiB backlog threshold back off ABR.
        let t2 = t1 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap2 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap1.stats.tx_bytes + 1_800_000,
                rtt: Duration::from_millis(4),
                lost_packets: snap1.stats.lost_packets,
                ..Default::default()
            },
            datagram_backlog_bytes: threshold + 1,
            ..snap1
        };
        tracker.observe(snap2, threshold, t2, &mut signal);
        assert!(signal.datagram_backlog_congested);
        assert_eq!(abr.update(signal, t2), None); // 1st tick held by hysteresis

        let t3 = t2 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap3 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap2.stats.tx_bytes + 1_800_000,
                rtt: Duration::from_millis(4),
                lost_packets: snap2.stats.lost_packets,
                ..Default::default()
            },
            datagram_backlog_bytes: threshold + 1,
            ..snap2
        };
        tracker.observe(snap3, threshold, t3, &mut signal);
        assert!(signal.datagram_backlog_congested);
        assert_eq!(abr.update(signal, t3), Some(61_625_000));

        // Heavy dropped_frames burst (>= 4 in one 200 ms window) backs off immediately.
        let t4 = t3 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap4 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap3.stats.tx_bytes + 1_500_000,
                rtt: Duration::from_millis(4),
                lost_packets: snap3.stats.lost_packets,
                ..Default::default()
            },
            datagram_backlog_bytes: 0,
            dropped_frames: snap3.dropped_frames + 4,
            ..snap3
        };
        tracker.observe(snap4, threshold, t4, &mut signal);
        assert_eq!(signal.queue_drops_delta, 4);
        assert_eq!(abr.update(signal, t4), Some(52_381_250));

        // Transport min_rtt (2 ms) lowers baseline so a sustained +25 ms RTT spike (27 ms)
        // flags inflation and backs off after 2 consecutive ticks (400 ms hysteresis).
        let t5 = t4 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap5 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap4.stats.tx_bytes + 1_500_000,
                rtt: Duration::from_millis(27),
                lost_packets: snap4.stats.lost_packets,
                ..Default::default()
            },
            min_rtt: Some(Duration::from_millis(2)),
            datagram_backlog_bytes: 0,
            ..snap4
        };
        tracker.observe(snap5, threshold, t5, &mut signal);
        assert!(signal.rtt_inflated);
        assert_eq!(abr.update(signal, t5), None); // 1st RTT spike tick held by hysteresis

        let t6 = t5 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap6 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap5.stats.tx_bytes + 1_500_000,
                rtt: Duration::from_millis(27),
                lost_packets: snap5.stats.lost_packets,
                ..Default::default()
            },
            min_rtt: Some(Duration::from_millis(2)),
            datagram_backlog_bytes: 0,
            ..snap5
        };
        tracker.observe(snap6, threshold, t6, &mut signal);
        assert!(signal.rtt_inflated);
        assert_eq!(abr.update(signal, t6), Some(44_524_063));
    }

    #[test]
    fn recovery_plan_routes_single_viewer_rfi_and_falls_back_cleanly() {
        use remoters_core::session::RecoveryRequest;

        use super::{PeerRecoveryPlan, resolve_peer_recovery_plan};

        let rfi = RecoveryRequest::InvalidateRefFrames {
            last_good_seq: 42,
            first_lost_seq: 43,
        };
        assert_eq!(
            resolve_peer_recovery_plan(rfi, 1, false, true),
            PeerRecoveryPlan::Rfi { last_good_seq: 42 }
        );
        // Multi-viewer falls back to keyframe coalescer.
        assert_eq!(
            resolve_peer_recovery_plan(rfi, 2, false, true),
            PeerRecoveryPlan::KeyframeFallback
        );
        // Non-RFI encoder (macOS / Linux / MFT) falls back to keyframe coalescer.
        assert_eq!(
            resolve_peer_recovery_plan(rfi, 1, false, false),
            PeerRecoveryPlan::KeyframeFallback
        );
        // Peer awaiting IDR after fanout drop falls back to full keyframe.
        assert_eq!(
            resolve_peer_recovery_plan(rfi, 1, true, true),
            PeerRecoveryPlan::KeyframeFallback
        );
        // Explicit keyframe request always keeps the keyframe coalescer.
        assert_eq!(
            resolve_peer_recovery_plan(RecoveryRequest::Keyframe, 1, false, true),
            PeerRecoveryPlan::KeyframeFallback
        );
    }

    #[test]
    fn peer_transport_abr_raw_udp_uses_delay_gradient_and_ignores_quic_cwnd_noise() {
        use std::time::{Duration, Instant};

        use remoters_core::session::TransportStats;

        use super::{PeerTransportAbrState, PeerTransportSnapshot, abr_backlog_threshold_bytes};
        use crate::codec::{AbrController, AbrSignal};

        let format = Format {
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            frames_per_second: 120,
            hdr: false,
        };
        let t0 = Instant::now();
        let mut abr = AbrController::new(format, Some(80), t0);
        let threshold = abr_backlog_threshold_bytes(abr.applied_bps(), format.frames_per_second);

        let initial = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: 5_000_000,
                rtt: Duration::from_millis(4),
                lost_packets: 0,
                ..Default::default()
            },
            min_rtt: Some(Duration::from_millis(3)),
            udp_video_active: true,
            queuing_delay_ms: 1.0,
            delay_congested: false,
            udp_video_packets_sent: 1000,
            quic_video_datagrams_sent: 0,
            ..Default::default()
        };
        let mut tracker = PeerTransportAbrState::from_initial(initial, t0);

        // When raw UDP is active, noisy QUIC control RTT spikes, QUIC loss, and QUIC
        // datagram backlog must NOT fool ABR while GCC queuing delay is clean.
        let t1 = t0 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap1 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: initial.stats.tx_bytes + 2_000_000,
                rtt: Duration::from_millis(45), // noisy QUIC control RTT
                lost_packets: 80,               // noisy QUIC control loss
                ..Default::default()
            },
            datagram_backlog_bytes: threshold * 2,
            congestion_events: 5,
            udp_video_active: true,
            queuing_delay_ms: 2.5,
            delay_congested: false,
            udp_video_packets_sent: 2500,
            quic_video_datagrams_sent: 0,
            ..initial
        };
        tracker.observe(snap1, threshold, t1, &mut signal);
        assert!(signal.udp_video_active);
        assert!(!signal.delay_congested);
        assert!(!signal.rtt_inflated);
        assert!(!signal.datagram_backlog_congested);
        assert!(!signal.is_congested());
        assert_eq!(abr.update(signal, t1), None);
        assert_eq!(abr.applied_bps(), 80_000_000);

        // Sustained GCC delay congestion (2 ticks) backs off ABR smoothly.
        let t2 = t1 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap2 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap1.stats.tx_bytes + 2_000_000,
                rtt: Duration::from_millis(4),
                lost_packets: snap1.stats.lost_packets,
                ..Default::default()
            },
            udp_video_active: true,
            queuing_delay_ms: 22.0,
            delay_congested: true,
            ..snap1
        };
        tracker.observe(snap2, threshold, t2, &mut signal);
        assert!(signal.delay_congested);
        assert_eq!(abr.update(signal, t2), None); // 1st tick held by hysteresis

        let t3 = t2 + Duration::from_millis(200);
        let mut signal = AbrSignal::default();
        let snap3 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap2.stats.tx_bytes + 2_000_000,
                rtt: Duration::from_millis(4),
                lost_packets: snap2.stats.lost_packets,
                ..Default::default()
            },
            udp_video_active: true,
            queuing_delay_ms: 24.0,
            delay_congested: true,
            ..snap2
        };
        tracker.observe(snap3, threshold, t3, &mut signal);
        assert_eq!(abr.update(signal, t3), Some(68_000_000));

        // FEC erasure (>= 2 unrecoverable frames) on raw UDP triggers immediate backoff.
        let t4 = t3 + Duration::from_millis(250);
        let mut signal = AbrSignal::default();
        let snap4 = PeerTransportSnapshot {
            stats: TransportStats {
                tx_bytes: snap3.stats.tx_bytes + 1_500_000,
                rtt: Duration::from_millis(4),
                lost_packets: snap3.stats.lost_packets,
                ..Default::default()
            },
            fec_erased_frames: snap3.fec_erased_frames + 2,
            udp_video_active: true,
            queuing_delay_ms: 3.0,
            delay_congested: false,
            ..snap3
        };
        tracker.observe(snap4, threshold, t4, &mut signal);
        assert_eq!(signal.fec_erased_delta, 2);
        assert_eq!(abr.update(signal, t4), Some(57_800_000));
    }

    #[test]
    fn switch_display_permission_gating_and_planning_respect_modes_and_targets() {
        use remoters_core::HostDisplayDescriptor;

        use super::{
            DisplaySwitchPlan, HostControlMode, allows_display_switch, plan_display_switch,
            resolve_active_display_id,
        };

        // Host view-only blocks every peer regardless of mode.
        assert!(!allows_display_switch(
            true,
            HostControlMode::Collaborative,
            Some(1),
            1,
            true
        ));
        assert!(!allows_display_switch(
            true,
            HostControlMode::SingleController,
            Some(1),
            1,
            true
        ));

        // Collaborative mode allows any controllable peer, rejects view-only peers.
        assert!(allows_display_switch(
            false,
            HostControlMode::Collaborative,
            Some(1),
            2,
            true
        ));
        assert!(!allows_display_switch(
            false,
            HostControlMode::Collaborative,
            Some(1),
            2,
            false
        ));

        // SingleController mode allows only the active controller.
        assert!(allows_display_switch(
            false,
            HostControlMode::SingleController,
            Some(1),
            1,
            true
        ));
        assert!(!allows_display_switch(
            false,
            HostControlMode::SingleController,
            Some(1),
            2,
            true
        ));
        assert!(!allows_display_switch(
            false,
            HostControlMode::SingleController,
            Some(1),
            2,
            false
        ));

        let displays = vec![
            HostDisplayDescriptor {
                id: "1".into(),
                label: "Display 1".into(),
                width: 3840,
                height: 2160,
                is_primary: true,
                is_virtual: false,
            },
            HostDisplayDescriptor {
                id: "2".into(),
                label: "Display 2".into(),
                width: 2560,
                height: 1440,
                is_primary: false,
                is_virtual: false,
            },
            HostDisplayDescriptor {
                id: "99".into(),
                label: "Virtual display".into(),
                width: 1920,
                height: 1080,
                is_primary: false,
                is_virtual: true,
            },
        ];

        assert_eq!(resolve_active_display_id(&displays, "2"), "2");
        assert_eq!(resolve_active_display_id(&displays, "missing"), "1");

        assert_eq!(
            plan_display_switch(&displays, "1", "1"),
            DisplaySwitchPlan::AlreadyActive
        );
        assert_eq!(
            plan_display_switch(&displays, "1", "2"),
            DisplaySwitchPlan::SwitchTo {
                target_id: "2".into(),
                is_virtual: false,
            }
        );
        assert_eq!(
            plan_display_switch(&displays, "1", " 99 "),
            DisplaySwitchPlan::SwitchTo {
                target_id: "99".into(),
                is_virtual: true,
            }
        );
        assert_eq!(
            plan_display_switch(&displays, "1", "unknown"),
            DisplaySwitchPlan::NotFound
        );
        assert_eq!(
            plan_display_switch(&displays, "1", ""),
            DisplaySwitchPlan::NotFound
        );
    }

    #[test]
    fn mic_access_state_enforces_view_only_and_single_controller() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicU8, Ordering},
        };

        let host_view_only = Arc::new(AtomicBool::new(false));
        let mode = Arc::new(AtomicU8::new(HostControlMode::Collaborative as u8));
        let collab = super::MicAccessState::new(host_view_only.clone(), mode.clone(), Some(1));
        assert!(collab.allows(1, true));
        assert!(collab.allows(2, true));
        assert!(!collab.allows(2, false));

        // Switching to SingleController immediately blocks non-controller peers.
        mode.store(HostControlMode::SingleController as u8, Ordering::Release);
        assert!(collab.allows(1, true));
        assert!(!collab.allows(2, true));

        // Removing the controller blocks everyone until a new controller is assigned.
        collab.set_controller_id(None);
        assert!(!collab.allows(1, true));
        collab.set_controller_id(Some(2));
        assert!(collab.allows(2, true));
        assert!(!collab.allows(1, true));

        // Live host view_only downgrade always rejects mic regardless of peer flag or controller ID.
        host_view_only.store(true, Ordering::Release);
        assert!(!collab.allows(2, true));
    }

    #[test]
    fn shared_webrtc_offer_slot_handles_lifecycle_and_offer_submission() {
        use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

        use remoters_core::session::webrtc::{
            IncomingWebRtcOffer, WebRtcOfferFormat, WebRtcOfferRequest, WebRtcOfferResponse,
        };
        use tokio::sync::mpsc;

        use super::{SharedWebRtcOfferSlot, WebRtcOfferSubmitter};

        let slot = SharedWebRtcOfferSlot::new();
        assert!(slot.get().is_none());

        let peer_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
        let make_req = |code: &str| WebRtcOfferRequest {
            code: code.to_owned(),
            sdp: "v=0\r\n".to_owned(),
            width: None,
            height: None,
            max_fps: None,
            codec: None,
            bitrate_mbps: None,
            view_only: false,
            ice_servers: Vec::new(),
            allow_public_peers: true,
        };

        // Valid 75-char URL_SAFE_NO_PAD base64 encodings of 56-byte pairing tokens
        // (trailing 'A' has zeroed lower 2 padding bits).
        let valid_code = format!("{}A", "B".repeat(74));
        let wrong_code = format!("{}A", "C".repeat(74));

        // Empty slot returns 503 unavailable.
        let err = slot
            .submit_offer(make_req(&valid_code), peer_addr)
            .unwrap_err();
        assert_eq!(err.status, 503);

        let (tx, mut rx) = mpsc::channel::<IncomingWebRtcOffer>(4);
        slot.set(Some(WebRtcOfferSubmitter {
            code: valid_code.clone(),
            tx,
        }));
        assert!(slot.get().is_some());

        // Wrong pairing code returns 403 forbidden without blocking on receiver.
        let err = slot
            .submit_offer(make_req(&wrong_code), peer_addr)
            .unwrap_err();
        assert_eq!(err.status, 403);

        // Valid pairing code forwards offer and returns host answer.
        let responder = std::thread::spawn(move || {
            let incoming = rx.blocking_recv().expect("offer received");
            assert_eq!(incoming.peer_address, peer_addr);
            let _ = incoming.reply.send(Ok(WebRtcOfferResponse {
                sdp: "v=0\r\nanswer\r\n".to_owned(),
                format: WebRtcOfferFormat {
                    width: 1920,
                    height: 1080,
                    fps: 60,
                    codec: "h264".to_owned(),
                    hdr: false,
                },
                can_control: true,
            }));
        });
        let resp = slot
            .submit_offer(make_req(&valid_code), peer_addr)
            .expect("valid offer succeeds");
        assert_eq!(resp.sdp, "v=0\r\nanswer\r\n");
        assert!(resp.can_control);
        responder.join().unwrap();

        // Clearing the slot returns 503 again.
        slot.set(None);
        assert!(slot.get().is_none());
        let err = slot
            .submit_offer(make_req(&valid_code), peer_addr)
            .unwrap_err();
        assert_eq!(err.status, 503);
    }

    #[test]
    fn classify_media_start_rejection_distinguishes_capture_from_encoder_errors() {
        use super::classify_media_start_rejection;

        let capture_errors = [
            anyhow::anyhow!("Could not create GraphicsCaptureItem for monitor."),
            anyhow::anyhow!("Could not initialize DXGI Desktop Duplication."),
            anyhow::anyhow!("Could not find DXGI output for the selected monitor."),
            anyhow::anyhow!("The selected display is no longer connected."),
            anyhow::anyhow!("No primary display was found."),
            anyhow::anyhow!("ScreenCaptureKit stream could not start."),
            anyhow::anyhow!("Could not create GraphicsCaptureItem for monitor.")
                .context("Windows desktop capture or encoding failed."),
        ];
        for err in &capture_errors {
            assert_eq!(
                classify_media_start_rejection(err, false),
                b"display capture unavailable (switch host to virtual display)"
            );
            assert_eq!(
                classify_media_start_rejection(err, true),
                b"display capture unavailable"
            );
        }

        let encoder_errors = [
            anyhow::anyhow!("Installed NVIDIA NVENC driver API 11.0 is older than required 12.0."),
            anyhow::anyhow!("Could not start the Windows hardware encoder.")
                .context("Windows desktop capture or encoding failed."),
        ];
        for err in &encoder_errors {
            assert_eq!(
                classify_media_start_rejection(err, false),
                b"encoder unavailable"
            );
            assert_eq!(
                classify_media_start_rejection(err, true),
                b"encoder unavailable"
            );
        }
    }

    #[test]
    fn should_fallback_fixed_target_to_virtual_checks_target_and_support() {
        use remoters_core::video::{Codec, Format};

        use super::{HostDisplayTarget, should_fallback_fixed_to_virtual};
        use crate::platform::display::VirtualResolution;

        let fixed = HostDisplayTarget::Fixed {
            display_id: 1,
            format: Format {
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                frames_per_second: 60,
                hdr: false,
            },
        };
        assert!(should_fallback_fixed_to_virtual(fixed, false, true));
        assert!(!should_fallback_fixed_to_virtual(fixed, true, true));
        assert!(!should_fallback_fixed_to_virtual(fixed, false, false));

        let virt = HostDisplayTarget::Virtual(VirtualResolution::Adaptive);
        assert!(!should_fallback_fixed_to_virtual(virt, false, true));
    }
}
