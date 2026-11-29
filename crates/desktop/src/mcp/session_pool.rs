//! Headless QUIC/`iroh` viewer session manager for the Hybrid Computer-Use MCP Server.

use std::{
    collections::HashMap,
    net::SocketAddrV4,
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use image::RgbaImage;
use remoters_core::{
    Button, Control, HostDisplayDescriptor, Input, Point, UiTreeRequest, UiTreeSnapshot,
    account::{AccountClient, AccountStorage, DeviceRecord, RelayTicketRequest},
    network::{self, Pairing, nat_relay::IrohConnectConfig},
    session::{
        AuxSender, ClipboardData, CodecPreference, FileTransferPurpose, SessionAuxiliary,
        StreamPreference, ViewerSession,
    },
    video::{Format, ReceivedFrame},
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, mpsc, watch},
    task::JoinHandle,
    time::timeout,
};

use crate::{
    codec::{self, Decoder},
    mcp::{
        input::{
            VK_COMMAND, VK_CONTROL, VK_SHIFT, ascii_char_to_vk, element_center_point,
            should_use_clipboard_paste,
        },
        protocol::JsonRpcNotification,
        vision::{self, CropRegion},
    },
};

const UI_TREE_CACHE_TTL: Duration = Duration::from_secs(5);
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(2500);
const DISPLAYS_WAIT: Duration = Duration::from_millis(800);

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// Decoded RGBA frame published by the background decoder thread.
#[derive(Clone)]
pub struct DecodedRgbaFrame {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    #[allow(dead_code)]
    pub captured_at: Instant,
    pub rgba: RgbaImage,
}

/// Per-session human-in-the-loop pause and human-preemption circuit-breaker state.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct SessionSafetyState {
    pub host_can_control: bool,
    pub paused: bool,
    pub preempted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
}

impl SessionSafetyState {
    pub fn new(host_can_control: bool) -> Self {
        if host_can_control {
            Self {
                host_can_control: true,
                paused: false,
                preempted: false,
                pause_reason: None,
            }
        } else {
            Self {
                host_can_control: false,
                paused: true,
                preempted: true,
                pause_reason: Some(
                    "Host session is view-only or another controller already holds control."
                        .to_owned(),
                ),
            }
        }
    }

    /// Trips the human-preemption circuit-breaker when the host revokes control.
    pub fn trip_preemption(&mut self, reason: impl Into<String>) {
        self.host_can_control = false;
        self.paused = true;
        self.preempted = true;
        self.pause_reason = Some(reason.into());
    }

    /// Pauses agent input when `request_human_help` is called.
    pub fn pause_for_human(&mut self, reason: impl Into<String>) {
        self.paused = true;
        self.pause_reason = Some(reason.into());
    }

    /// Resumes agent input if the host still permits control.
    pub fn resume(&mut self) -> Result<()> {
        ensure!(
            self.host_can_control,
            "Cannot resume input: host control is revoked or view-only ({}).",
            self.pause_reason
                .as_deref()
                .unwrap_or("control unavailable")
        );
        self.paused = false;
        self.preempted = false;
        self.pause_reason = None;
        Ok(())
    }

    /// Verifies that mutating input / write operations are currently allowed on this session.
    pub fn ensure_can_mutate(&self) -> Result<()> {
        if self.preempted {
            bail!(
                "Circuit-breaker active: human preemption or host control revocation ({}). Wait for the human operator or reconnect.",
                self.pause_reason
                    .as_deref()
                    .unwrap_or("control revoked by host")
            );
        }
        if self.paused {
            bail!(
                "Session is paused for human-in-the-loop assistance ({}). Call resume_session once the human is finished.",
                self.pause_reason
                    .as_deref()
                    .unwrap_or("paused by request_human_help")
            );
        }
        if !self.host_can_control {
            bail!("Host session is view-only and does not accept input.");
        }
        Ok(())
    }
}

/// Parameters for opening a new headless MCP viewer session.
#[derive(Clone, Debug, Default)]
pub struct OpenSessionRequest {
    pub device_id: Option<String>,
    pub address: Option<String>,
    pub pairing_code: Option<String>,
    /// `"virtual"` (default), `"primary"`, or a specific display ID.
    pub display: Option<String>,
    pub max_fps: Option<u16>,
    pub bitrate_mbps: Option<u16>,
}

/// Summary metadata returned by `open_session` and `list_sessions`.
#[derive(Clone, Debug, Serialize)]
pub struct SessionSummary {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub device_name: String,
    pub platform: String,
    pub transport: String,
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub active_display_id: String,
    pub displays: Vec<HostDisplayDescriptor>,
    pub safety: SessionSafetyState,
}

#[derive(Default)]
struct SharedSessionMeta {
    displays: Vec<HostDisplayDescriptor>,
    active_display_id: String,
    last_clipboard: Option<ClipboardData>,
    last_ui_tree: Option<(UiTreeSnapshot, Instant)>,
    safety: SessionSafetyState,
    auto_switch_virtual: bool,
    auto_switched_virtual: bool,
}

struct ManagedSession {
    id: String,
    device_id: Option<String>,
    device_name: String,
    platform: String,
    transport: String,
    format: Format,
    aux: AuxSender,
    input_tx: mpsc::Sender<Input>,
    frame_rx: watch::Receiver<Option<Arc<DecodedRgbaFrame>>>,
    meta: Arc<StdMutex<SharedSessionMeta>>,
    stop_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl ManagedSession {
    fn summary(&self) -> SessionSummary {
        let meta = self
            .meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        SessionSummary {
            session_id: self.id.clone(),
            device_id: self.device_id.clone(),
            device_name: self.device_name.clone(),
            platform: self.platform.clone(),
            transport: self.transport.clone(),
            width: self.format.width,
            height: self.format.height,
            fps: self.format.frames_per_second,
            active_display_id: meta.active_display_id.clone(),
            displays: meta.displays.clone(),
            safety: meta.safety.clone(),
        }
    }

    fn shutdown(&mut self) {
        let _ = self.stop_tx.send(true);
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

impl Drop for ManagedSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Manages active headless MCP viewer sessions and saved account server access.
pub struct SessionPool {
    account_server_override: Option<String>,
    readonly: bool,
    sessions: Mutex<HashMap<String, Arc<ManagedSession>>>,
    notifier: mpsc::UnboundedSender<JsonRpcNotification>,
}

/// Returns whether `open_session` should auto-switch to a host virtual display.
/// Always `false` in `--mcp-readonly` mode so read-only sessions never mutate host display state.
fn should_auto_switch_virtual(readonly: bool, requested_display: &str) -> bool {
    !readonly && requested_display.eq_ignore_ascii_case("virtual")
}

/// Returns whether `open_session` should send an explicit non-virtual display switch.
fn should_explicit_switch_display(readonly: bool, auto_switch_virtual: bool) -> bool {
    !readonly && !auto_switch_virtual
}

/// Returns whether `request_human_help` should emit `Input::Release` to the remote host.
/// Always `false` in `--mcp-readonly` mode so read-only sessions never inject host input.
fn should_send_release_on_human_help(readonly: bool) -> bool {
    !readonly
}

impl SessionPool {
    pub fn new(
        account_server_override: Option<String>,
        readonly: bool,
        notifier: mpsc::UnboundedSender<JsonRpcNotification>,
    ) -> Self {
        Self {
            account_server_override,
            readonly,
            sessions: Mutex::new(HashMap::new()),
            notifier,
        }
    }

    /// Loads saved account client & bearer token from `account.json` (respecting
    /// `--account-server` / `REMOTERS_ACCOUNT_SERVER` and `REMOTERS_CONFIG_DIR`).
    pub fn load_account_auth(&self) -> Result<(AccountClient, String)> {
        let storage = AccountStorage::load().context(
            "Could not load Remote.rs account storage; sign in via the desktop app first.",
        )?;
        let server_url = self
            .account_server_override
            .clone()
            .or_else(|| {
                std::env::var("REMOTERS_ACCOUNT_SERVER")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or(storage.server_url);
        let token = storage
            .session
            .map(|s| s.token)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| {
                anyhow!("No signed-in Remote.rs account session found in account.json.")
            })?;
        let client = AccountClient::new(&server_url)?;
        Ok((client, token))
    }

    /// Lists devices from the configured Remote.rs account server.
    pub async fn list_devices(&self) -> Result<Vec<DeviceRecord>> {
        let (client, token) = self.load_account_auth()?;
        client.list_devices(&token).await
    }

    /// Sends Wake-on-LAN to a device via the account server.
    pub async fn wake_device(
        &self,
        device_id: &str,
        mac_address: Option<String>,
        broadcast_addr: Option<String>,
        relay_via_device_id: Option<String>,
    ) -> Result<remoters_core::account::WolResponse> {
        let (client, token) = self.load_account_auth()?;
        let req = remoters_core::account::WolRequest {
            mac_address,
            broadcast_addr,
            relay_via_device_id,
        };
        client.send_wol(&token, device_id, &req).await
    }

    /// Toggles privacy screen on a managed device via the account server control channel.
    pub async fn set_privacy_screen(
        &self,
        device_id: &str,
        enabled: bool,
    ) -> Result<remoters_core::account::DeviceCommandResponse> {
        let (client, token) = self.load_account_auth()?;
        client
            .send_device_command(
                &token,
                device_id,
                &remoters_core::account::ServerToHostCommand::SetPrivacyScreen { enabled },
            )
            .await
    }

    /// Opens a real QUIC/`iroh` headless viewer session and spawns its frame decoder + aux loops.
    pub async fn open_session(&self, req: OpenSessionRequest) -> Result<SessionSummary> {
        let mut device_id = req
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let mut device_name = String::new();
        let mut platform = String::from("unknown");
        let mut direct_candidates: Vec<SocketAddrV4> = Vec::new();
        let mut pairing_code = req
            .pairing_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let mut iroh_config: Option<IrohConnectConfig> = None;

        if let Some(raw_addr) = req
            .address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let addr = network::endpoint(raw_addr)
                .with_context(|| format!("Invalid direct host address `{raw_addr}`."))?;
            direct_candidates.push(addr);
            if device_name.is_empty() {
                device_name = addr.to_string();
            }
        }

        if let Some(ref dev_id) = device_id
            && (direct_candidates.is_empty() || pairing_code.is_none())
        {
            let (client, token) = self.load_account_auth()?;
            let devices = client.list_devices(&token).await?;
            let record = devices
                .into_iter()
                .find(|d| d.device_id == *dev_id || d.name.eq_ignore_ascii_case(dev_id))
                .ok_or_else(|| anyhow!("Device `{dev_id}` not found in account directory."))?;
            device_id = Some(record.device_id.clone());
            device_name = record.name.clone();
            platform = record.platform.clone();

            if let Some(ref host_addr) = record.host_address
                && let Ok(parsed) = network::endpoint(host_addr)
                && !direct_candidates.contains(&parsed)
            {
                direct_candidates.push(parsed);
            }
            if pairing_code.is_none() {
                pairing_code = record.pairing_code.clone();
            }
            if let Some(ref ep_id) = record.iroh_endpoint_id
                && !ep_id.trim().is_empty()
            {
                let mut cfg = IrohConnectConfig::new(ep_id.clone());
                if let Some(ref relay) = record.iroh_relay_url {
                    cfg = cfg.with_relay_url(relay.clone());
                }
                let direct_sock_addrs: Vec<std::net::SocketAddr> = record
                    .iroh_direct_addrs
                    .iter()
                    .filter_map(|s| s.parse().ok())
                    .collect();
                if !direct_sock_addrs.is_empty() {
                    cfg = cfg.with_direct_addrs(direct_sock_addrs);
                }
                iroh_config = Some(cfg);
            } else if direct_candidates.is_empty() {
                // Attempt relay ticket discovery from the account server.
                if let Ok(ticket) = client
                    .request_relay_ticket(
                        token_opt(&token),
                        &record.device_id,
                        &RelayTicketRequest::default(),
                    )
                    .await
                {
                    if pairing_code.is_none() {
                        pairing_code = ticket.pairing_code.clone();
                    }
                    if let Some(ep_id) = ticket.iroh_endpoint_id {
                        let mut cfg = IrohConnectConfig::new(ep_id);
                        if let Some(relay) = ticket.iroh_relay_url {
                            cfg = cfg.with_relay_url(relay);
                        }
                        iroh_config = Some(cfg);
                    }
                }
            }
        }

        let code = pairing_code.ok_or_else(|| {
            anyhow!(
                "Pairing code is required (either pass `pairing_code` or target a sharing device in your account)."
            )
        })?;
        let pairing = Pairing::parse(&code).context("Invalid pairing code.")?;
        ensure!(
            !direct_candidates.is_empty() || iroh_config.is_some(),
            "No reachable direct address or iroh endpoint found for target host."
        );

        let stream_pref = StreamPreference {
            display: None,
            codec: CodecPreference::Auto,
            max_fps: req
                .max_fps
                .map(|f| f.clamp(30, remoters_core::video::MAX_FPS)),
            target_bitrate_mbps: req.bitrate_mbps.map(|b| b.clamp(5, 150)),
            supported_codecs: codec::viewer_supported_codec_mask(),
            hdr: false,
            input_only: false,
        };

        let mut viewer = ViewerSession::connect_with_iroh_fallback(
            &direct_candidates,
            pairing,
            stream_pref,
            iroh_config,
        )
        .await
        .context("Failed to connect headless viewer session to host.")?;

        let format = viewer.format();
        let can_control = viewer.can_control();
        let transport = format!("{:?}", viewer.transport_path());
        let aux = viewer.aux_sender();
        let aux_rx = viewer.take_aux_receiver();

        let requested_display = req
            .display
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("virtual")
            .to_owned();
        let auto_switch_virtual = should_auto_switch_virtual(self.readonly, &requested_display);

        let meta = Arc::new(StdMutex::new(SharedSessionMeta {
            displays: Vec::new(),
            active_display_id: String::new(),
            last_clipboard: None,
            last_ui_tree: None,
            safety: SessionSafetyState::new(can_control),
            auto_switch_virtual,
            auto_switched_virtual: false,
        }));

        let (frame_tx, frame_rx) = watch::channel::<Option<Arc<DecodedRgbaFrame>>>(None);
        let (stop_tx, stop_rx) = watch::channel(false);
        let (input_tx, mut input_rx) = mpsc::channel::<Input>(128);
        let (raw_frame_tx, raw_frame_rx) = std::sync::mpsc::sync_channel::<ReceivedFrame>(4);

        let session_id = format!("sess-{}", NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed));

        // Dedicated blocking decode thread converts incoming compressed access units to RGBA.
        let decode_frame_tx = frame_tx.clone();
        let decode_stop_rx = stop_rx.clone();
        std::thread::Builder::new()
            .name(format!("mcp-decode-{session_id}"))
            .spawn(move || {
                run_decode_thread(format, raw_frame_rx, decode_frame_tx, decode_stop_rx);
            })
            .context("Failed to spawn MCP frame decode thread.")?;

        // Aux receiver task: tracks HostDisplays, Clipboard, and ControlStatus circuit-breaker.
        let aux_meta = Arc::clone(&meta);
        let aux_sender_for_switch = aux.clone();
        let aux_notifier = self.notifier.clone();
        let aux_session_id = session_id.clone();
        let mut aux_stop = stop_rx.clone();
        let aux_task = tokio::spawn(async move {
            let Some(mut rx) = aux_rx else {
                return;
            };
            loop {
                tokio::select! {
                    _ = aux_stop.changed() => break,
                    item = rx.recv() => {
                        let Some(item) = item else { break; };
                        match item {
                            SessionAuxiliary::Clipboard(data) => {
                                aux_meta
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .last_clipboard = Some(data);
                            }
                            SessionAuxiliary::Control(Control::HostDisplays { displays, active_id }) => {
                                let switch_target = {
                                    let mut guard = aux_meta
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    let target = if guard.auto_switch_virtual && !guard.auto_switched_virtual {
                                        displays
                                            .iter()
                                            .find(|d| d.is_virtual && d.id != active_id)
                                            .map(|d| d.id.clone())
                                    } else {
                                        None
                                    };
                                    if target.is_some() {
                                        guard.auto_switched_virtual = true;
                                    }
                                    guard.displays = displays;
                                    guard.active_display_id = active_id;
                                    target
                                };
                                if let Some(target_id) = switch_target {
                                    let _ = aux_sender_for_switch.send_switch_display(target_id).await;
                                }
                            }
                            SessionAuxiliary::Control(Control::ControlStatus { can_control, reason }) => {
                                if !can_control {
                                    let msg = reason.unwrap_or_else(|| {
                                        "Control revoked by host or human operator.".to_owned()
                                    });
                                    aux_meta
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .safety
                                        .trip_preemption(msg.clone());
                                    let _ = aux_notifier.send(JsonRpcNotification::log_message(
                                        "warning",
                                        "remoters.safety",
                                        json!({
                                            "event": "human_preemption",
                                            "session_id": aux_session_id,
                                            "reason": msg,
                                        }),
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        // Viewer I/O task: drives `ViewerSession::recv()` and forwards outbound `Input` events.
        let mut io_stop = stop_rx.clone();
        let io_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = io_stop.changed() => {
                        viewer.disconnect().await;
                        break;
                    }
                    maybe_input = input_rx.recv() => {
                        match maybe_input {
                            Some(input) => {
                                if viewer.input(input).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    frame_res = viewer.recv() => {
                        match frame_res {
                            Ok(Some(frame)) => {
                                let _ = raw_frame_tx.try_send(frame);
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            }
        });

        // Explicit non-virtual display target (e.g. `"primary"` or specific display id) once displays arrive.
        // Skipped in `--mcp-readonly` mode so read-only sessions never mutate host display state.
        if should_explicit_switch_display(self.readonly, auto_switch_virtual) {
            let _ = tokio::time::sleep(Duration::from_millis(150)).await;
            let switch_id = {
                let guard = meta.lock().unwrap_or_else(|e| e.into_inner());
                if requested_display.eq_ignore_ascii_case("primary") {
                    guard
                        .displays
                        .iter()
                        .find(|d| d.is_primary)
                        .map(|d| d.id.clone())
                } else {
                    Some(requested_display.clone())
                }
            };
            if let Some(id) = switch_id {
                let _ = aux.send_switch_display(id).await;
            }
        } else {
            let _ = tokio::time::sleep(DISPLAYS_WAIT.min(Duration::from_millis(250))).await;
        }

        let managed = Arc::new(ManagedSession {
            id: session_id.clone(),
            device_id,
            device_name,
            platform,
            transport,
            format,
            aux,
            input_tx,
            frame_rx,
            meta,
            stop_tx,
            tasks: vec![aux_task, io_task],
        });
        let summary = managed.summary();
        self.sessions.lock().await.insert(session_id, managed);
        Ok(summary)
    }

    pub async fn close_session(&self, session_id: &str) -> Result<()> {
        let removed = self.sessions.lock().await.remove(session_id);
        let Some(session) = removed else {
            bail!("Unknown session_id `{session_id}`.");
        };
        let _ = session.stop_tx.send(true);
        Ok(())
    }

    pub async fn list_sessions(&self) -> Vec<SessionSummary> {
        let guard = self.sessions.lock().await;
        let mut out: Vec<SessionSummary> = guard.values().map(|s| s.summary()).collect();
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        out
    }

    async fn get_session(&self, session_id: &str) -> Result<Arc<ManagedSession>> {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| anyhow!("Unknown session_id `{session_id}`."))
    }

    pub async fn list_displays(
        &self,
        session_id: &str,
    ) -> Result<(Vec<HostDisplayDescriptor>, String)> {
        let session = self.get_session(session_id).await?;
        let guard = session.meta.lock().unwrap_or_else(|e| e.into_inner());
        Ok((guard.displays.clone(), guard.active_display_id.clone()))
    }

    pub async fn switch_display(&self, session_id: &str, display_id: String) -> Result<()> {
        let session = self.get_session(session_id).await?;
        self.ensure_session_can_mutate(&session)?;
        session.aux.send_switch_display(display_id).await
    }

    pub async fn get_ui_tree(
        &self,
        session_id: &str,
        req: UiTreeRequest,
    ) -> Result<UiTreeSnapshot> {
        let session = self.get_session(session_id).await?;
        let snapshot = session.aux.request_ui_tree(&req).await?;
        session
            .meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_ui_tree = Some((snapshot.clone(), Instant::now()));
        Ok(snapshot)
    }

    pub async fn latest_frame(&self, session_id: &str) -> Result<Arc<DecodedRgbaFrame>> {
        let session = self.get_session(session_id).await?;
        let mut rx = session.frame_rx.clone();
        if let Some(frame) = rx.borrow().clone() {
            return Ok(frame);
        }
        timeout(FIRST_FRAME_WAIT, async {
            loop {
                if rx.changed().await.is_err() {
                    bail!("Session video stream closed before first frame arrived.");
                }
                if let Some(frame) = rx.borrow().clone() {
                    return Ok(frame);
                }
            }
        })
        .await
        .context("Timed out waiting for decoded video frame from host.")?
    }

    pub async fn wait_for_change(
        &self,
        session_id: &str,
        timeout_ms: u64,
        region: Option<CropRegion>,
        threshold: f32,
    ) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        let baseline = self.latest_frame(session_id).await?;
        let mut rx = session.frame_rx.clone();
        let deadline = Duration::from_millis(timeout_ms.clamp(50, 30_000));
        let threshold = threshold.clamp(0.001, 1.0);
        let started = Instant::now();

        let wait_result = timeout(deadline, async {
            loop {
                if rx.changed().await.is_err() {
                    return Ok::<_, anyhow::Error>(None);
                }
                if let Some(current) = rx.borrow().clone()
                    && current.sequence != baseline.sequence
                {
                    let delta = vision::frame_visual_delta(&baseline.rgba, &current.rgba, region);
                    if delta >= threshold {
                        return Ok(Some((current, delta)));
                    }
                }
            }
        })
        .await;

        match wait_result {
            Ok(Ok(Some((frame, delta)))) => Ok(json!({
                "changed": true,
                "delta": delta,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "frame_sequence": frame.sequence,
                "width": frame.width,
                "height": frame.height,
            })),
            Ok(Ok(None)) => bail!("Session closed while waiting for visual change."),
            Ok(Err(err)) => Err(err),
            Err(_) => {
                let latest = rx.borrow().clone().unwrap_or(baseline);
                Ok(json!({
                    "changed": false,
                    "delta": 0.0,
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "frame_sequence": latest.sequence,
                    "width": latest.width,
                    "height": latest.height,
                }))
            }
        }
    }

    pub async fn click_element(
        &self,
        session_id: &str,
        element_id: u32,
        button: Button,
        double_click: bool,
    ) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        self.ensure_session_can_mutate(&session)?;

        let cached = {
            let guard = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .last_ui_tree
                .as_ref()
                .and_then(|(snap, ts)| (ts.elapsed() <= UI_TREE_CACHE_TTL).then(|| snap.clone()))
        };
        let snapshot = match cached {
            Some(snap) if snap.find_node(element_id).is_some() => snap,
            _ => {
                self.get_ui_tree(session_id, UiTreeRequest::default())
                    .await?
            }
        };
        let Some(node) = snapshot.find_node(element_id) else {
            bail!(
                "Element id {element_id} was not found in the current UI tree (window={:?}, nodes={}). Call get_ui_tree or screenshot(annotate_ui_tree=true) to inspect current elements, or use the `mouse` tool with pixel/normalized coordinates.",
                snapshot.window_title,
                snapshot.nodes.len()
            );
        };
        let screen_w = if snapshot.screen_width > 0 {
            snapshot.screen_width
        } else {
            u32::from(session.format.width)
        };
        let screen_h = if snapshot.screen_height > 0 {
            snapshot.screen_height
        } else {
            u32::from(session.format.height)
        };
        let pt = element_center_point(node, screen_w, screen_h)?;
        self.send_click_sequence(&session, pt, button, double_click)
            .await?;
        Ok(json!({
            "clicked": true,
            "element_id": node.id,
            "role": node.role,
            "name": node.name,
            "center": node.bounds.center(),
            "double_click": double_click,
        }))
    }

    pub async fn mouse_action(
        &self,
        session_id: &str,
        action: &str,
        x: f64,
        y: f64,
        end_x: Option<f64>,
        end_y: Option<f64>,
        button: Button,
        scroll_y: i16,
        scroll_x: i16,
        normalized: Option<bool>,
    ) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        self.ensure_session_can_mutate(&session)?;
        let (w, h) = self.frame_dimensions(&session);
        let pt = crate::mcp::input::resolve_point(x, y, w, h, normalized)?;

        match action {
            "move" => {
                self.send_input(&session, Input::Move(pt)).await?;
            }
            "click" => {
                self.send_click_sequence(&session, pt, button, false)
                    .await?;
            }
            "double_click" => {
                self.send_click_sequence(&session, pt, button, true).await?;
            }
            "right_click" => {
                self.send_click_sequence(&session, pt, Button::Right, false)
                    .await?;
            }
            "drag" => {
                let ex = end_x.ok_or_else(|| anyhow!("`drag` requires `end_x` and `end_y`."))?;
                let ey = end_y.ok_or_else(|| anyhow!("`drag` requires `end_x` and `end_y`."))?;
                let end_pt = crate::mcp::input::resolve_point(ex, ey, w, h, normalized)?;
                self.send_input(&session, Input::Move(pt)).await?;
                self.send_input(
                    &session,
                    Input::Button {
                        at: pt,
                        button,
                        down: true,
                    },
                )
                .await?;
                tokio::time::sleep(Duration::from_millis(30)).await;
                let steps = 8u32;
                for step in 1..=steps {
                    let t = f64::from(step) / f64::from(steps);
                    let ix = (f64::from(pt.x) + (f64::from(end_pt.x) - f64::from(pt.x)) * t).round()
                        as u16;
                    let iy = (f64::from(pt.y) + (f64::from(end_pt.y) - f64::from(pt.y)) * t).round()
                        as u16;
                    self.send_input(&session, Input::Move(Point { x: ix, y: iy }))
                        .await?;
                    tokio::time::sleep(Duration::from_millis(12)).await;
                }
                self.send_input(
                    &session,
                    Input::Button {
                        at: end_pt,
                        button,
                        down: false,
                    },
                )
                .await?;
            }
            "scroll" => {
                self.send_input(
                    &session,
                    Input::Scroll {
                        at: pt,
                        vertical: scroll_y,
                        horizontal: scroll_x,
                    },
                )
                .await?;
            }
            other => bail!(
                "Unsupported mouse action `{other}`; expected move, click, double_click, right_click, drag, or scroll."
            ),
        }
        Ok(json!({ "ok": true, "action": action }))
    }

    pub async fn type_text(&self, session_id: &str, text: &str) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        self.ensure_session_can_mutate(&session)?;
        if text.is_empty() {
            return Ok(json!({ "typed": 0, "method": "noop" }));
        }

        if should_use_clipboard_paste(text) {
            session
                .aux
                .send_clipboard(&ClipboardData::Text(text.to_owned()))
                .await?;
            tokio::time::sleep(Duration::from_millis(40)).await;
            let paste_mod = if session.platform.eq_ignore_ascii_case("macos") {
                VK_COMMAND
            } else {
                VK_CONTROL
            };
            self.send_hotkey_codes(&session, &[paste_mod, 0x56]).await?;
            Ok(json!({
                "typed": text.chars().count(),
                "method": "clipboard_paste",
            }))
        } else {
            for ch in text.chars() {
                if let Some((code, shift)) = ascii_char_to_vk(ch) {
                    if shift {
                        self.send_input(
                            &session,
                            Input::Key {
                                code: VK_SHIFT,
                                down: true,
                            },
                        )
                        .await?;
                    }
                    self.send_input(&session, Input::Key { code, down: true })
                        .await?;
                    self.send_input(&session, Input::Key { code, down: false })
                        .await?;
                    if shift {
                        self.send_input(
                            &session,
                            Input::Key {
                                code: VK_SHIFT,
                                down: false,
                            },
                        )
                        .await?;
                    }
                }
            }
            Ok(json!({
                "typed": text.chars().count(),
                "method": "direct_keys",
            }))
        }
    }

    pub async fn hotkey(&self, session_id: &str, keys: &[String]) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        self.ensure_session_can_mutate(&session)?;
        let codes = crate::mcp::input::parse_hotkey(keys)?;
        self.send_hotkey_codes(&session, &codes).await?;
        Ok(json!({ "ok": true, "keys": keys }))
    }

    pub async fn clipboard_read(&self, session_id: &str) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        let data = session
            .meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_clipboard
            .clone();
        match data {
            Some(ClipboardData::Text(text)) => Ok(json!({
                "kind": "text",
                "text": text,
            })),
            Some(ClipboardData::Image { format, bytes }) => Ok(json!({
                "kind": "image",
                "format": format!("{format:?}"),
                "bytes": bytes.len(),
            })),
            None => Ok(json!({
                "kind": "empty",
                "text": "",
            })),
        }
    }

    pub async fn clipboard_write(&self, session_id: &str, text: String) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        self.ensure_session_can_mutate(&session)?;
        let chars = text.chars().count();
        session
            .aux
            .send_clipboard(&ClipboardData::Text(text))
            .await?;
        Ok(json!({ "ok": true, "chars": chars }))
    }

    pub async fn send_files(
        &self,
        session_id: &str,
        paths: &[String],
        drop_point: Option<(f32, f32)>,
    ) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        self.ensure_session_can_mutate(&session)?;
        ensure!(!paths.is_empty(), "`paths` must contain at least one file.");
        let mut batch: Vec<(String, PathBuf)> = Vec::with_capacity(paths.len());
        for raw in paths {
            let pb = PathBuf::from(raw);
            let name = pb
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| anyhow!("Invalid file path `{raw}`."))?
                .to_owned();
            batch.push((name, pb));
        }
        let purpose = FileTransferPurpose::Drop { point: drop_point };
        let total_bytes = session
            .aux
            .send_file_batch(purpose, &batch, |_, _, _, _| {})
            .await?;
        Ok(json!({
            "ok": true,
            "files_sent": batch.len(),
            "total_bytes": total_bytes,
            "drop_point": drop_point,
        }))
    }

    pub async fn request_human_help(&self, session_id: &str, reason: &str) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        {
            let mut guard = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            guard.safety.pause_for_human(reason);
        }
        // Release any held keys/buttons on the host immediately so the human starts clean,
        // unless running in `--mcp-readonly` mode (which must never inject host input).
        if should_send_release_on_human_help(self.readonly) {
            let _ = session.input_tx.try_send(Input::Release);
        }
        let _ = self.notifier.send(JsonRpcNotification::log_message(
            "notice",
            "remoters.human_in_the_loop",
            json!({
                "event": "human_help_requested",
                "session_id": session_id,
                "device_name": session.device_name,
                "reason": reason,
            }),
        ));
        Ok(json!({
            "paused": true,
            "session_id": session_id,
            "device_name": session.device_name,
            "reason": reason,
            "next_step": "The human operator can now take over via the Remote.rs desktop or mobile client. Call resume_session(session_id) when ready to continue.",
        }))
    }

    pub async fn resume_session(&self, session_id: &str) -> Result<Value> {
        let session = self.get_session(session_id).await?;
        let mut guard = session.meta.lock().unwrap_or_else(|e| e.into_inner());
        guard.safety.resume()?;
        Ok(json!({
            "paused": false,
            "session_id": session_id,
            "safety": guard.safety,
        }))
    }

    fn ensure_session_can_mutate(&self, session: &ManagedSession) -> Result<()> {
        ensure!(
            !self.readonly,
            "Refused: MCP session pool is running in read-only mode."
        );
        session
            .meta
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .safety
            .ensure_can_mutate()
    }

    fn frame_dimensions(&self, session: &ManagedSession) -> (u32, u32) {
        if let Some(frame) = session.frame_rx.borrow().as_ref() {
            (frame.width, frame.height)
        } else {
            (
                u32::from(session.format.width),
                u32::from(session.format.height),
            )
        }
    }

    async fn send_input(&self, session: &ManagedSession, input: Input) -> Result<()> {
        session
            .input_tx
            .send(input)
            .await
            .map_err(|_| anyhow!("Viewer session input channel closed."))
    }

    async fn send_click_sequence(
        &self,
        session: &ManagedSession,
        at: Point,
        button: Button,
        double_click: bool,
    ) -> Result<()> {
        self.send_input(session, Input::Move(at)).await?;
        let clicks = if double_click { 2 } else { 1 };
        for i in 0..clicks {
            self.send_input(
                session,
                Input::Button {
                    at,
                    button,
                    down: true,
                },
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.send_input(
                session,
                Input::Button {
                    at,
                    button,
                    down: false,
                },
            )
            .await?;
            if i + 1 < clicks {
                tokio::time::sleep(Duration::from_millis(45)).await;
            }
        }
        Ok(())
    }

    async fn send_hotkey_codes(&self, session: &ManagedSession, codes: &[u16]) -> Result<()> {
        for &code in codes {
            self.send_input(session, Input::Key { code, down: true })
                .await?;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        for &code in codes.iter().rev() {
            self.send_input(session, Input::Key { code, down: false })
                .await?;
        }
        Ok(())
    }
}

fn token_opt(token: &str) -> Option<&str> {
    let trimmed = token.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn run_decode_thread(
    format: Format,
    rx: std::sync::mpsc::Receiver<ReceivedFrame>,
    tx: watch::Sender<Option<Arc<DecodedRgbaFrame>>>,
    stop: watch::Receiver<bool>,
) {
    let mut decoder = match create_headless_decoder(format) {
        Ok(dec) => dec,
        Err(err) => {
            eprintln!("MCP headless decoder init failed: {err:#}");
            return;
        }
    };
    let mut seq = 0u64;
    while !*stop.borrow() {
        let frame = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(frame) => frame,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if let Ok(Some(video_frame)) = decoder.decode(&frame)
            && let Some(rgba) = vision::video_frame_to_rgba(&video_frame)
        {
            seq = seq.saturating_add(1);
            let decoded = Arc::new(DecodedRgbaFrame {
                sequence: seq,
                width: rgba.width(),
                height: rgba.height(),
                captured_at: Instant::now(),
                rgba,
            });
            let _ = tx.send(Some(decoded));
        }
    }
}

fn create_headless_decoder(format: Format) -> Result<Decoder> {
    #[cfg(target_os = "macos")]
    {
        Ok(Decoder::with_format(format))
    }
    #[cfg(target_os = "linux")]
    {
        // Pass `None` GPU device so Linux decoder uses CPU-accessible BGRA software/ffmpeg frames.
        Ok(Decoder::with_gpu_and_format(None, format))
    }
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::{
            Foundation::HMODULE,
            Graphics::{
                Direct3D::D3D_DRIVER_TYPE_HARDWARE,
                Direct3D11::{
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    D3D11_SDK_VERSION, D3D11CreateDevice,
                },
            },
        };
        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .context("Failed to create headless D3D11 device for MCP decoder.")?;
        let device = device.context("Missing headless D3D11 device.")?;
        Ok(Decoder::with_format(device, format))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = format;
        bail!("Headless video decoding is unsupported on this OS.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_circuit_breaker_handles_pause_resume_and_preemption() {
        let mut s = SessionSafetyState::new(true);
        assert!(s.ensure_can_mutate().is_ok());

        s.pause_for_human("Need 2FA login");
        let err = s.ensure_can_mutate().unwrap_err();
        assert!(err.to_string().contains("paused"));
        assert!(err.to_string().contains("Need 2FA login"));

        s.resume().expect("resume after human help");
        assert!(s.ensure_can_mutate().is_ok());

        s.trip_preemption("Human operator took control");
        let err2 = s.ensure_can_mutate().unwrap_err();
        assert!(err2.to_string().contains("Circuit-breaker"));
        assert!(
            s.resume().is_err(),
            "cannot resume once host revoked control"
        );

        let vo = SessionSafetyState::new(false);
        assert!(vo.ensure_can_mutate().is_err());
    }

    #[test]
    fn readonly_mode_suppresses_display_switches_and_input_release() {
        assert!(!should_auto_switch_virtual(true, "virtual"));
        assert!(!should_explicit_switch_display(true, false));
        assert!(!should_send_release_on_human_help(true));

        assert!(should_auto_switch_virtual(false, "virtual"));
        assert!(!should_auto_switch_virtual(false, "primary"));
        assert!(should_explicit_switch_display(false, false));
        assert!(!should_explicit_switch_display(false, true));
        assert!(should_send_release_on_human_help(false));
    }
}
