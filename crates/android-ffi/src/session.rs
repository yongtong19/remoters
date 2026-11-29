use std::{
    collections::{HashMap, VecDeque},
    net::{SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JClass, JObject, JString},
    sys::{jboolean, jint, jlong},
};
use remoters_core::{
    Input, Point,
    account::{AccountClient, RelayTicketRequest, RelayTicketResponse},
    network::{
        self, Pairing,
        nat_relay::{IrohConnectConfig, format_error_chain_dedup},
    },
    session::{
        FileTransferPurpose, ReceivedFile, ReceivedFileBatch, SessionAuxiliary, StreamPreference,
        ViewerSession,
    },
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::{
    input::{
        build_stream_preference, clamp_point, map_bitrate_mbps, map_gamepad_input, map_key_input,
        map_pointer_button, map_scroll_input,
    },
    jni_bridge::{
        call_on_audio_pcm, call_on_closed, call_on_file_batch_received_json,
        call_on_file_transfer_completed, call_on_file_transfer_progress, call_on_ready,
        call_on_stats_json, call_on_video_frame, read_jstring, read_optional_trimmed_jstring,
    },
    types::{StatsAccumulator, TransportSnapshot},
};

const STATS_INTERVAL: Duration = Duration::from_millis(500);
const MAX_COMMAND_QUEUE: usize = 512;
const GAMEPAD_SOFT_LIMIT: usize = 96;
const DIRECT_CONNECT_BEFORE_RELAY_TIMEOUT: Duration = Duration::from_secs(3);
const FILE_PROGRESS_STEP_BYTES: u64 = 64 * 1024;

static FILE_STAGING_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn file_staging_dir_slot() -> &'static Mutex<Option<PathBuf>> {
    FILE_STAGING_DIR.get_or_init(|| Mutex::new(None))
}

pub(crate) fn set_global_file_staging_dir(dir: PathBuf) {
    let mut guard = file_staging_dir_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(dir);
}

pub(crate) fn global_file_staging_dir() -> Option<PathBuf> {
    file_staging_dir_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[derive(Deserialize)]
struct OutboundFileEntryJson {
    name: String,
    path: String,
}

#[derive(Serialize)]
struct ReceivedFileItemJson {
    #[serde(rename = "relativePath")]
    relative_path: String,
    #[serde(rename = "savedPath")]
    saved_path: String,
    bytes: u64,
}

#[derive(Serialize)]
struct ReceivedFileBatchJson {
    #[serde(rename = "batchId")]
    batch_id: u64,
    #[serde(rename = "stagingDir")]
    staging_dir: String,
    #[serde(rename = "totalBytes")]
    total_bytes: u64,
    files: Vec<ReceivedFileItemJson>,
}

pub(crate) fn parse_file_batch_entries_json(raw: &str) -> Result<Vec<(String, PathBuf)>> {
    let parsed: Vec<OutboundFileEntryJson> =
        serde_json::from_str(raw).context("Invalid file batch JSON payload.")?;
    ensure!(!parsed.is_empty(), "File batch cannot be empty.");
    let mut entries = Vec::with_capacity(parsed.len());
    for item in parsed {
        let name = item.name.trim();
        let path = item.path.trim();
        ensure!(!name.is_empty(), "File entry name cannot be empty.");
        ensure!(!path.is_empty(), "File entry path cannot be empty.");
        entries.push((name.to_owned(), PathBuf::from(path)));
    }
    Ok(entries)
}

pub(crate) fn serialize_received_file_batch_json(batch: &ReceivedFileBatch) -> String {
    let payload = ReceivedFileBatchJson {
        batch_id: batch.batch_id,
        staging_dir: batch.staging_dir.to_string_lossy().into_owned(),
        total_bytes: batch.total_bytes,
        files: batch
            .files
            .iter()
            .map(|f| ReceivedFileItemJson {
                relative_path: f.relative_path.clone(),
                saved_path: f.saved_path.to_string_lossy().into_owned(),
                bytes: f.bytes,
            })
            .collect(),
    };
    serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned())
}

pub(crate) fn serialize_received_file_json(file: &ReceivedFile) -> String {
    let staging_dir = file
        .saved_path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let payload = ReceivedFileBatchJson {
        batch_id: 0,
        staging_dir,
        total_bytes: file.bytes,
        files: vec![ReceivedFileItemJson {
            relative_path: file.relative_path.clone(),
            saved_path: file.saved_path.to_string_lossy().into_owned(),
            bytes: file.bytes,
        }],
    };
    serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned())
}

enum FileTransferEvent {
    Progress {
        transfer_id: i64,
        file_index: i32,
        file_count: i32,
        bytes_sent: i64,
        bytes_total: i64,
    },
    Completed {
        transfer_id: i64,
        total_bytes: i64,
        error: Option<String>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SessionRelayFallbackConfig {
    pub(crate) account_server_url: String,
    pub(crate) auth_token: String,
    pub(crate) device_id: String,
}

pub(crate) fn parse_relay_fallback_config(
    account_server_url: Option<&str>,
    auth_token: Option<&str>,
    device_id: Option<&str>,
) -> Option<SessionRelayFallbackConfig> {
    let account_server_url = account_server_url?.trim();
    let auth_token = auth_token?.trim();
    let device_id = device_id?.trim();
    if account_server_url.is_empty() || auth_token.is_empty() || device_id.is_empty() {
        return None;
    }
    Some(SessionRelayFallbackConfig {
        account_server_url: account_server_url.to_owned(),
        auth_token: auth_token.to_owned(),
        device_id: device_id.to_owned(),
    })
}

pub(crate) fn parse_session_target(
    address_raw: Option<&str>,
    relay_fallback: Option<&SessionRelayFallbackConfig>,
) -> Result<Option<SocketAddrV4>> {
    let trimmed = address_raw.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        if relay_fallback.is_some() {
            return Ok(None);
        }
        return Err(anyhow!("Enter a host address."));
    }
    match network::endpoint(trimmed) {
        Ok(addr) => Ok(Some(addr)),
        Err(_) if relay_fallback.is_some() => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn build_iroh_connect_config(
    ticket_resp: &RelayTicketResponse,
) -> Result<IrohConnectConfig> {
    let endpoint_id = ticket_resp
        .iroh_endpoint_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("Host has not published an iroh endpoint ID for relay fallback."))?;

    let relay_url = ticket_resp
        .iroh_relay_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .or_else(|| {
            let addr = ticket_resp.relay_addr.trim();
            (addr.starts_with("http://") || addr.starts_with("https://")).then_some(addr)
        })
        .map(ToOwned::to_owned);

    // Only pass dedicated iroh direct endpoints here; `host_candidates` carries the
    // direct QUIC listener (`:47821`, ALPN `remoters-desktop/7`), which rejects
    // `iroh` (`remoters/1`) with TLS alert 120 (`no_application_protocol`).
    let mut direct_addrs: Vec<SocketAddr> = Vec::new();
    for raw in ticket_resp.direct_addrs.iter() {
        if let Ok(addr) = raw.trim().parse::<SocketAddr>()
            && !direct_addrs.contains(&addr)
        {
            direct_addrs.push(addr);
        }
    }

    Ok(IrohConnectConfig::new(endpoint_id)
        .with_optional_relay_url(relay_url)
        .with_direct_addrs(direct_addrs))
}

async fn connect_viewer_session(
    direct_addr: Option<SocketAddrV4>,
    pairing: Pairing,
    preference: StreamPreference,
    relay_fallback: Option<SessionRelayFallbackConfig>,
) -> Result<ViewerSession> {
    let Some(ctx) = relay_fallback else {
        let addr = direct_addr.ok_or_else(|| anyhow!("Missing host address."))?;
        return ViewerSession::connect_with_stream_preference(addr, pairing, preference).await;
    };

    let direct_err = if let Some(addr) = direct_addr {
        match ViewerSession::connect_with_stream_preference_and_dial_timeout(
            addr,
            pairing.clone(),
            preference,
            DIRECT_CONNECT_BEFORE_RELAY_TIMEOUT,
        )
        .await
        {
            Ok(session) => return Ok(session),
            Err(error) => Some(error),
        }
    } else {
        None
    };

    let relay_result: Result<ViewerSession> = async {
        let client = AccountClient::new(&ctx.account_server_url)?;
        let ticket_resp = client
            .request_relay_ticket(
                Some(&ctx.auth_token),
                &ctx.device_id,
                &RelayTicketRequest::default(),
            )
            .await
            .context("Failed to request iroh relay ticket from account server")?;
        let iroh_config = build_iroh_connect_config(&ticket_resp)?;
        ViewerSession::connect_with_iroh_fallback(&[], pairing, preference, Some(iroh_config)).await
    }
    .await;

    match relay_result {
        Ok(session) => Ok(session),
        Err(relay_err) => match direct_err {
            Some(direct_err) => Err(anyhow!(
                "{} (iroh relay fallback unavailable: {})",
                format_error_chain_dedup(&direct_err),
                format_error_chain_dedup(&relay_err),
            )),
            None => Err(anyhow!("{}", format_error_chain_dedup(&relay_err))),
        },
    }
}

static SESSIONS: OnceLock<Mutex<HashMap<jlong, Arc<SessionController>>>> = OnceLock::new();
static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);

fn sessions() -> &'static Mutex<HashMap<jlong, Arc<SessionController>>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Eq, PartialEq)]
enum SessionCommand {
    Input(Input),
    SetBitrate(Option<u16>),
    SendFileBatch {
        transfer_id: i64,
        entries: Vec<(String, PathBuf)>,
    },
}

struct CommandQueueInner {
    queue: VecDeque<SessionCommand>,
    pending_move: Option<Point>,
    closed: bool,
}

struct CommandQueue {
    inner: Mutex<CommandQueueInner>,
    notify: Notify,
}

struct CommandSender {
    queue: Arc<CommandQueue>,
}

struct CommandReceiver {
    queue: Arc<CommandQueue>,
}

fn command_channel() -> (CommandSender, CommandReceiver) {
    let queue = Arc::new(CommandQueue {
        inner: Mutex::new(CommandQueueInner {
            queue: VecDeque::with_capacity(32),
            pending_move: None,
            closed: false,
        }),
        notify: Notify::new(),
    });
    (
        CommandSender {
            queue: queue.clone(),
        },
        CommandReceiver { queue },
    )
}

impl Drop for CommandSender {
    fn drop(&mut self) {
        let mut inner = self
            .queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.closed = true;
        drop(inner);
        self.queue.notify.notify_waiters();
    }
}

impl Drop for CommandReceiver {
    fn drop(&mut self) {
        let mut inner = self
            .queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.closed = true;
        drop(inner);
        self.queue.notify.notify_waiters();
    }
}

impl CommandSender {
    fn send(&self, command: SessionCommand) -> bool {
        let mut inner = self
            .queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.closed {
            return false;
        }
        match command {
            SessionCommand::Input(Input::Move(at)) => {
                // O(1) move coalescing: 120/240Hz touch/pointer updates never consume queue capacity.
                inner.pending_move = Some(at);
            }
            SessionCommand::Input(Input::Gamepad(state)) => {
                // Soft-drop high-rate gamepad updates under congestion without fragmenting pending moves.
                if inner.queue.len() >= GAMEPAD_SOFT_LIMIT {
                    return true;
                }
                inner
                    .queue
                    .push_back(SessionCommand::Input(Input::Gamepad(state)));
            }
            SessionCommand::Input(other) => {
                // Strictly preserve ordering: flush the latest pending move right before any
                // button, key, scroll, or release event.
                if inner.queue.len() >= MAX_COMMAND_QUEUE {
                    return false;
                }
                if let Some(at) = inner.pending_move.take() {
                    inner
                        .queue
                        .push_back(SessionCommand::Input(Input::Move(at)));
                }
                inner.queue.push_back(SessionCommand::Input(other));
            }
            other => {
                if inner.queue.len() >= MAX_COMMAND_QUEUE {
                    return false;
                }
                inner.queue.push_back(other);
            }
        }
        drop(inner);
        self.queue.notify.notify_one();
        true
    }
}

impl CommandReceiver {
    #[cfg(test)]
    fn try_recv(&self) -> Option<SessionCommand> {
        let mut inner = self
            .queue
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cmd) = inner.queue.pop_front() {
            return Some(cmd);
        }
        inner
            .pending_move
            .take()
            .map(|at| SessionCommand::Input(Input::Move(at)))
    }

    async fn recv(&mut self) -> Option<SessionCommand> {
        loop {
            let notified = self.queue.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut inner = self
                    .queue
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(cmd) = inner.queue.pop_front() {
                    return Some(cmd);
                }
                if let Some(at) = inner.pending_move.take() {
                    return Some(SessionCommand::Input(Input::Move(at)));
                }
                if inner.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

struct SessionController {
    commands: CommandSender,
    audio_muted: Arc<AtomicBool>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
}

impl SessionController {
    fn send_command(&self, command: SessionCommand) {
        let _ = self.commands.send(command);
    }

    fn set_audio_muted(&self, muted: bool) {
        self.audio_muted.store(muted, Ordering::Relaxed);
    }

    fn stop(&self) {
        if let Ok(mut guard) = self.stop.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }
}

fn with_session(handle: jlong, f: impl FnOnce(&SessionController)) {
    if handle <= 0 {
        return;
    }
    let controller = sessions()
        .lock()
        .ok()
        .and_then(|map| map.get(&handle).cloned());
    if let Some(controller) = controller {
        f(&controller);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_session_worker(
    jvm: JavaVM,
    callback: GlobalRef,
    address: Option<SocketAddrV4>,
    pairing: Pairing,
    preference: StreamPreference,
    relay_fallback: Option<SessionRelayFallbackConfig>,
    mut commands: CommandReceiver,
    audio_muted: Arc<AtomicBool>,
    mut stop_rx: oneshot::Receiver<()>,
    handle: jlong,
) {
    let Ok(mut env) = jvm.attach_current_thread() else {
        let _ = sessions().lock().map(|mut map| map.remove(&handle));
        return;
    };

    let outcome: Result<()> = (|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("Failed to create session Tokio runtime.")?;

        rt.block_on(async {
            let mut session = tokio::select! {
                _ = &mut stop_rx => return Ok(()),
                result = connect_viewer_session(address, pairing, preference, relay_fallback) => result?,
            };

            if let Some(staging_dir) = global_file_staging_dir() {
                session.set_file_staging_dir(staging_dir);
            }

            let format = session.format();
            call_on_ready(&mut env, callback.as_obj(), !session.can_control(), format.hdr);
            let mut audio_rx = session.take_audio_receiver();
            let mut audio_open = audio_rx.is_some();
            let mut aux_rx = session.take_aux_receiver();
            let mut aux_open = aux_rx.is_some();
            let (file_event_tx, mut file_event_rx) = mpsc::unbounded_channel::<FileTransferEvent>();
            let mut stats = StatsAccumulator::new(format);
            let mut stats_tick = tokio::time::interval(STATS_INTERVAL);
            stats_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            let loop_result: Result<()> = loop {
                tokio::select! {
                    biased;
                    _ = &mut stop_rx => break Ok(()),
                    command = commands.recv() => {
                        match command {
                            Some(SessionCommand::Input(input)) => {
                                if let Err(error) = session.input(input).await {
                                    break Err(error);
                                }
                            }
                            Some(SessionCommand::SetBitrate(mbps)) => {
                                if let Err(error) = session.set_bitrate_mbps(mbps).await {
                                    break Err(error);
                                }
                            }
                            Some(SessionCommand::SendFileBatch { transfer_id, entries }) => {
                                if !session.can_control() {
                                    call_on_file_transfer_completed(
                                        &mut env,
                                        callback.as_obj(),
                                        transfer_id,
                                        0,
                                        Some("File transfer requires control permission."),
                                    );
                                } else {
                                    let aux_sender = session.aux_sender();
                                    let tx = file_event_tx.clone();
                                    tokio::spawn(async move {
                                        let mut last_idx: usize = usize::MAX;
                                        let mut last_reported: u64 = 0;
                                        let result = aux_sender
                                            .send_file_batch(
                                                FileTransferPurpose::Drop { point: None },
                                                &entries,
                                                |file_index, file_count, bytes_sent, bytes_total| {
                                                    let index_changed = file_index != last_idx;
                                                    let finished = bytes_sent >= bytes_total;
                                                    let delta = bytes_sent.saturating_sub(last_reported);
                                                    if index_changed || finished || delta >= FILE_PROGRESS_STEP_BYTES {
                                                        last_idx = file_index;
                                                        last_reported = bytes_sent;
                                                        let _ = tx.send(FileTransferEvent::Progress {
                                                            transfer_id,
                                                            file_index: file_index as i32,
                                                            file_count: file_count as i32,
                                                            bytes_sent: bytes_sent as i64,
                                                            bytes_total: bytes_total as i64,
                                                        });
                                                    }
                                                },
                                            )
                                            .await;
                                        match result {
                                            Ok(total_bytes) => {
                                                let _ = tx.send(FileTransferEvent::Completed {
                                                    transfer_id,
                                                    total_bytes: total_bytes as i64,
                                                    error: None,
                                                });
                                            }
                                            Err(error) => {
                                                let _ = tx.send(FileTransferEvent::Completed {
                                                    transfer_id,
                                                    total_bytes: 0,
                                                    error: Some(format!("{error:#}")),
                                                });
                                            }
                                        }
                                    });
                                }
                            }
                            None => break Ok(()),
                        }
                    }
                    Some(file_event) = file_event_rx.recv() => {
                        match file_event {
                            FileTransferEvent::Progress {
                                transfer_id,
                                file_index,
                                file_count,
                                bytes_sent,
                                bytes_total,
                            } => {
                                call_on_file_transfer_progress(
                                    &mut env,
                                    callback.as_obj(),
                                    transfer_id,
                                    file_index,
                                    file_count,
                                    bytes_sent,
                                    bytes_total,
                                );
                            }
                            FileTransferEvent::Completed {
                                transfer_id,
                                total_bytes,
                                error,
                            } => {
                                call_on_file_transfer_completed(
                                    &mut env,
                                    callback.as_obj(),
                                    transfer_id,
                                    total_bytes,
                                    error.as_deref(),
                                );
                            }
                        }
                    }
                    aux = async {
                        match aux_rx.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    }, if aux_open => {
                        match aux {
                            Some(SessionAuxiliary::FileBatchReceived(batch)) => {
                                let json = serialize_received_file_batch_json(&batch);
                                call_on_file_batch_received_json(&mut env, callback.as_obj(), &json);
                            }
                            Some(SessionAuxiliary::FileReceived(file)) => {
                                let json = serialize_received_file_json(&file);
                                call_on_file_batch_received_json(&mut env, callback.as_obj(), &json);
                            }
                            Some(_) => {}
                            None => aux_open = false,
                        }
                    }
                    audio = async {
                        match audio_rx.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    }, if audio_open => {
                        match audio {
                            Some(frame) => {
                                if !audio_muted.load(Ordering::Relaxed) {
                                    call_on_audio_pcm(
                                        &mut env,
                                        callback.as_obj(),
                                        frame.sample_rate,
                                        frame.channels,
                                        &frame.pcm,
                                    );
                                }
                            }
                            None => audio_open = false,
                        }
                    }
                    _ = stats_tick.tick() => {
                        let transport = session.transport_stats();
                        let json = stats.flush_json(
                            Instant::now(),
                            TransportSnapshot {
                                rtt: transport.rtt,
                                lost_packets: transport.lost_packets,
                                udp_video_active: session.udp_video_active(),
                                supports_rfi: session.supports_rfi(),
                                fec_recovered_frames: session.fec_recovered_frames(),
                                fec_erased_frames: session.fec_erased_frames(),
                                relayed: session.transport_path().is_relayed(),
                            },
                        );
                        call_on_stats_json(&mut env, callback.as_obj(), &json);
                    }
                    frame = session.recv() => {
                        match frame {
                            Ok(Some(frame)) => {
                                let rtt = session.rtt();
                                stats.record_frame(
                                    frame.bytes.len(),
                                    frame.host_latency_us,
                                    rtt,
                                    frame.rfi_recovery,
                                );
                                call_on_video_frame(&mut env, callback.as_obj(), format, &frame);
                            }
                            Ok(None) => break Ok(()),
                            Err(error) => break Err(error),
                        }
                    }
                }
            };

            session.disconnect().await;
            loop_result
        })
    })();

    let _ = sessions().lock().map(|mut map| map.remove(&handle));

    match outcome {
        Ok(()) => call_on_closed(&mut env, callback.as_obj(), None),
        Err(error) => {
            let msg = format!("{error:#}");
            call_on_closed(&mut env, callback.as_obj(), Some(&msg));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_session_internal<'local>(
    env: &mut JNIEnv<'local>,
    address: &JString<'local>,
    code: &JString<'local>,
    width: jint,
    height: jint,
    codec_pref: jint,
    supported_codecs: jint,
    hdr: jboolean,
    max_fps: jint,
    bitrate_mbps: jint,
    relay_fallback: Option<SessionRelayFallbackConfig>,
    callback: &JObject<'local>,
) -> jlong {
    if callback.is_null() {
        return 0;
    }

    let setup: Result<(
        Option<SocketAddrV4>,
        Pairing,
        StreamPreference,
        JavaVM,
        GlobalRef,
    )> = (|| {
        let address_str = read_optional_trimmed_jstring(env, address)?;
        let code_str = read_jstring(env, code)?;
        let addr = parse_session_target(address_str.as_deref(), relay_fallback.as_ref())?;
        let pairing = Pairing::parse(&code_str)?;
        let preference = build_stream_preference(
            width,
            height,
            codec_pref,
            supported_codecs,
            hdr != 0,
            max_fps,
            bitrate_mbps,
        )?;
        let jvm = env.get_java_vm().context("Failed to acquire JavaVM.")?;
        let global_cb = env
            .new_global_ref(callback)
            .context("Failed to retain SessionCallback.")?;
        Ok((addr, pairing, preference, jvm, global_cb))
    })();

    let (addr, pairing, preference, jvm, global_cb) = match setup {
        Ok(parsed) => parsed,
        Err(error) => {
            let msg = format!("{error:#}");
            call_on_closed(env, callback, Some(&msg));
            return 0;
        }
    };

    let (cmd_tx, cmd_rx) = command_channel();
    let audio_muted = Arc::new(AtomicBool::new(false));
    let (stop_tx, stop_rx) = oneshot::channel();
    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed).max(1);
    let controller = Arc::new(SessionController {
        commands: cmd_tx,
        audio_muted: audio_muted.clone(),
        stop: Mutex::new(Some(stop_tx)),
    });

    if let Ok(mut map) = sessions().lock() {
        map.insert(handle, controller);
    }

    let worker_cb = global_cb.clone();
    let spawn_result = thread::Builder::new()
        .name("android-viewer".into())
        .spawn(move || {
            run_session_worker(
                jvm,
                worker_cb,
                addr,
                pairing,
                preference,
                relay_fallback,
                cmd_rx,
                audio_muted,
                stop_rx,
                handle,
            );
        });

    if let Err(error) = spawn_result {
        let _ = sessions().lock().map(|mut map| map.remove(&handle));
        let msg = format!("Failed to start viewer thread: {error}");
        call_on_closed(env, callback, Some(&msg));
        return 0;
    }

    handle
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionStart<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    address: JString<'local>,
    code: JString<'local>,
    width: jint,
    height: jint,
    codec_pref: jint,
    supported_codecs: jint,
    hdr: jboolean,
    max_fps: jint,
    bitrate_mbps: jint,
    callback: JObject<'local>,
) -> jlong {
    start_session_internal(
        &mut env,
        &address,
        &code,
        width,
        height,
        codec_pref,
        supported_codecs,
        hdr,
        max_fps,
        bitrate_mbps,
        None,
        &callback,
    )
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionStartWithRelay<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    address: JString<'local>,
    code: JString<'local>,
    width: jint,
    height: jint,
    codec_pref: jint,
    supported_codecs: jint,
    hdr: jboolean,
    max_fps: jint,
    bitrate_mbps: jint,
    account_server_url: JString<'local>,
    auth_token: JString<'local>,
    device_id: JString<'local>,
    callback: JObject<'local>,
) -> jlong {
    if callback.is_null() {
        return 0;
    }
    let relay_fallback = match (|| -> Result<Option<SessionRelayFallbackConfig>> {
        let url = read_optional_trimmed_jstring(&mut env, &account_server_url)?;
        let token = read_optional_trimmed_jstring(&mut env, &auth_token)?;
        let dev = read_optional_trimmed_jstring(&mut env, &device_id)?;
        Ok(parse_relay_fallback_config(
            url.as_deref(),
            token.as_deref(),
            dev.as_deref(),
        ))
    })() {
        Ok(cfg) => cfg,
        Err(error) => {
            let msg = format!("{error:#}");
            call_on_closed(&mut env, &callback, Some(&msg));
            return 0;
        }
    };

    start_session_internal(
        &mut env,
        &address,
        &code,
        width,
        height,
        codec_pref,
        supported_codecs,
        hdr,
        max_fps,
        bitrate_mbps,
        relay_fallback,
        &callback,
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSendPointerMove<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    x: jint,
    y: jint,
) {
    let point = clamp_point(x, y);
    with_session(handle, |controller| {
        controller.send_command(SessionCommand::Input(Input::Move(point)));
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSendPointerButton<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    x: jint,
    y: jint,
    button: jint,
    down: jboolean,
) {
    let Some(button) = map_pointer_button(button) else {
        return;
    };
    let at = clamp_point(x, y);
    with_session(handle, |controller| {
        controller.send_command(SessionCommand::Input(Input::Button {
            at,
            button,
            down: down != 0,
        }));
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSendScroll<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    x: jint,
    y: jint,
    vertical: jint,
    horizontal: jint,
) {
    let input = map_scroll_input(x, y, vertical, horizontal);
    with_session(handle, |controller| {
        controller.send_command(SessionCommand::Input(input));
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSendKey<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    vk_code: jint,
    down: jboolean,
) {
    let Some(input) = map_key_input(vk_code, down != 0) else {
        return;
    };
    with_session(handle, |controller| {
        controller.send_command(SessionCommand::Input(input));
    });
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSendGamepad<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    slot: jint,
    connected: jboolean,
    buttons: jint,
    lt: jint,
    rt: jint,
    lx: jint,
    ly: jint,
    rx: jint,
    ry: jint,
) {
    let Some(input) = map_gamepad_input(slot, connected != 0, buttons, lt, rt, lx, ly, rx, ry)
    else {
        return;
    };
    with_session(handle, |controller| {
        controller.send_command(SessionCommand::Input(input));
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSetBitrate<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    bitrate_mbps: jint,
) {
    let mbps = map_bitrate_mbps(bitrate_mbps);
    with_session(handle, |controller| {
        controller.send_command(SessionCommand::SetBitrate(mbps));
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSetAudioMuted<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    muted: jboolean,
) {
    with_session(handle, |controller| {
        controller.set_audio_muted(muted != 0);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionReleaseAll<
    'local,
>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    with_session(handle, |controller| {
        controller.send_command(SessionCommand::Input(Input::Release));
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_setFileStagingDir<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    dir: JString<'local>,
) {
    if let Ok(Some(path)) = read_optional_trimmed_jstring(&mut env, &dir) {
        set_global_file_staging_dir(PathBuf::from(path));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionSendFileBatch<
    'local,
>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
    transfer_id: jlong,
    entries_json: JString<'local>,
) -> jboolean {
    let Ok(raw) = read_jstring(&mut env, &entries_json) else {
        return 0;
    };
    let Ok(entries) = parse_file_batch_entries_json(&raw) else {
        return 0;
    };
    let mut queued = false;
    with_session(handle, |controller| {
        queued = controller.commands.send(SessionCommand::SendFileBatch {
            transfer_id,
            entries,
        });
    });
    jboolean::from(queued)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_sessionStop<'local>(
    _env: JNIEnv<'local>,
    _class: JClass<'local>,
    handle: jlong,
) {
    if handle <= 0 {
        return;
    }
    let controller = sessions()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&handle));
    if let Some(controller) = controller {
        controller.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoters_core::{Button, GamepadState};

    fn pt(x: u16, y: u16) -> Point {
        Point { x, y }
    }

    #[test]
    fn command_queue_coalesces_high_hz_moves_and_preserves_event_ordering() {
        let (tx, rx) = command_channel();

        // Simulate 240Hz touch/pointer drag before a button press.
        for i in 0..1_000u16 {
            assert!(tx.send(SessionCommand::Input(Input::Move(pt(i, i + 1)))));
        }
        assert!(tx.send(SessionCommand::Input(Input::Button {
            at: pt(999, 1000),
            button: Button::Left,
            down: true,
        })));

        // More moves before a key event.
        for i in 10..500u16 {
            assert!(tx.send(SessionCommand::Input(Input::Move(pt(i, 20)))));
        }
        assert!(tx.send(SessionCommand::Input(Input::Key {
            code: 65,
            down: true,
        })));

        // Moves before scroll and release, plus a trailing move.
        assert!(tx.send(SessionCommand::Input(Input::Move(pt(1, 2)))));
        assert!(tx.send(SessionCommand::Input(Input::Move(pt(3, 4)))));
        assert!(tx.send(SessionCommand::Input(Input::Scroll {
            at: pt(3, 4),
            vertical: 120,
            horizontal: 0,
        })));
        assert!(tx.send(SessionCommand::Input(Input::Move(pt(5, 6)))));
        assert!(tx.send(SessionCommand::Input(Input::Release)));
        assert!(tx.send(SessionCommand::Input(Input::Move(pt(7, 8)))));
        assert!(tx.send(SessionCommand::Input(Input::Move(pt(9, 10)))));

        let mut drained = Vec::new();
        while let Some(cmd) = rx.try_recv() {
            drained.push(cmd);
        }

        assert_eq!(
            drained,
            vec![
                SessionCommand::Input(Input::Move(pt(999, 1000))),
                SessionCommand::Input(Input::Button {
                    at: pt(999, 1000),
                    button: Button::Left,
                    down: true,
                }),
                SessionCommand::Input(Input::Move(pt(499, 20))),
                SessionCommand::Input(Input::Key {
                    code: 65,
                    down: true,
                }),
                SessionCommand::Input(Input::Move(pt(3, 4))),
                SessionCommand::Input(Input::Scroll {
                    at: pt(3, 4),
                    vertical: 120,
                    horizontal: 0,
                }),
                SessionCommand::Input(Input::Move(pt(5, 6))),
                SessionCommand::Input(Input::Release),
                SessionCommand::Input(Input::Move(pt(9, 10))),
            ]
        );
    }

    #[test]
    fn command_queue_gamepad_soft_drops_without_breaking_move_coalescing() {
        let (tx, rx) = command_channel();

        for i in 0..200u16 {
            assert!(tx.send(SessionCommand::Input(Input::Move(pt(i, i)))));
        }

        // Flood gamepad state past GAMEPAD_SOFT_LIMIT.
        for i in 0..(GAMEPAD_SOFT_LIMIT + 40) {
            assert!(tx.send(SessionCommand::Input(Input::Gamepad(GamepadState {
                slot: 0,
                connected: true,
                buttons: i as u16,
                ..GamepadState::default()
            }))));
        }

        // Subsequent moves overwrite pending_move without fragmentation; Button still succeeds.
        for i in 200..400u16 {
            assert!(tx.send(SessionCommand::Input(Input::Move(pt(i, i)))));
        }
        assert!(tx.send(SessionCommand::Input(Input::Button {
            at: pt(399, 399),
            button: Button::Right,
            down: true,
        })));

        let mut drained = Vec::new();
        while let Some(cmd) = rx.try_recv() {
            drained.push(cmd);
        }

        // Expect exactly GAMEPAD_SOFT_LIMIT gamepads, followed by 1 coalesced move, then the button.
        assert_eq!(drained.len(), GAMEPAD_SOFT_LIMIT + 2);
        assert!(
            drained[..GAMEPAD_SOFT_LIMIT]
                .iter()
                .all(|cmd| matches!(cmd, SessionCommand::Input(Input::Gamepad(_))))
        );
        assert_eq!(
            drained[GAMEPAD_SOFT_LIMIT],
            SessionCommand::Input(Input::Move(pt(399, 399)))
        );
        assert_eq!(
            drained[GAMEPAD_SOFT_LIMIT + 1],
            SessionCommand::Input(Input::Button {
                at: pt(399, 399),
                button: Button::Right,
                down: true,
            })
        );
    }

    #[tokio::test]
    async fn command_queue_async_recv_delivers_coalesced_commands_and_closes() {
        let (tx, mut rx) = command_channel();
        let producer = tokio::spawn(async move {
            tx.send(SessionCommand::Input(Input::Move(pt(10, 10))));
            tx.send(SessionCommand::Input(Input::Move(pt(20, 30))));
            tx.send(SessionCommand::SetBitrate(Some(45)));
            drop(tx);
        });

        let mut received = Vec::new();
        while let Some(cmd) = rx.recv().await {
            received.push(cmd);
        }
        producer.await.unwrap();

        assert!(received.contains(&SessionCommand::SetBitrate(Some(45))));
        assert!(received.contains(&SessionCommand::Input(Input::Move(pt(20, 30)))));
        assert!(!received.contains(&SessionCommand::Input(Input::Move(pt(10, 10)))));
    }

    #[test]
    fn session_controller_audio_muted_toggles_atomic_flag() {
        let (cmd_tx, _cmd_rx) = command_channel();
        let audio_muted = Arc::new(AtomicBool::new(false));
        let (stop_tx, _stop_rx) = oneshot::channel();
        let controller = SessionController {
            commands: cmd_tx,
            audio_muted: audio_muted.clone(),
            stop: Mutex::new(Some(stop_tx)),
        };

        assert!(!audio_muted.load(Ordering::Relaxed));
        controller.set_audio_muted(true);
        assert!(audio_muted.load(Ordering::Relaxed));
        controller.set_audio_muted(false);
        assert!(!audio_muted.load(Ordering::Relaxed));
    }

    #[test]
    fn relay_fallback_config_and_target_parsing() {
        assert_eq!(parse_relay_fallback_config(None, None, None), None);
        assert_eq!(
            parse_relay_fallback_config(Some("http://10.0.2.2:8787"), Some(""), Some("dev-1")),
            None
        );
        let cfg = parse_relay_fallback_config(
            Some("  http://10.0.2.2:8787  "),
            Some(" tok_abc "),
            Some(" dev-1 "),
        )
        .unwrap();
        assert_eq!(
            cfg,
            SessionRelayFallbackConfig {
                account_server_url: "http://10.0.2.2:8787".into(),
                auth_token: "tok_abc".into(),
                device_id: "dev-1".into(),
            }
        );

        // Direct-only requires a valid address.
        assert!(parse_session_target(None, None).is_err());
        assert!(parse_session_target(Some("not-an-ip"), None).is_err());
        let direct = parse_session_target(Some("192.168.1.50:47821"), None)
            .unwrap()
            .unwrap();
        assert_eq!(direct.to_string(), "192.168.1.50:47821");

        // Relay-enabled permits empty/unparseable direct address (falls back directly to relay).
        assert_eq!(parse_session_target(None, Some(&cfg)).unwrap(), None);
        assert_eq!(parse_session_target(Some(""), Some(&cfg)).unwrap(), None);
        assert_eq!(
            parse_session_target(Some("invalid-host"), Some(&cfg)).unwrap(),
            None
        );
        assert_eq!(
            parse_session_target(Some("192.168.1.50:47821"), Some(&cfg))
                .unwrap()
                .unwrap()
                .to_string(),
            "192.168.1.50:47821"
        );
    }

    #[test]
    fn build_iroh_connect_config_handles_self_hosted_n0_and_missing_endpoint() {
        let missing = RelayTicketResponse::default();
        assert!(build_iroh_connect_config(&missing).is_err());

        let self_hosted = RelayTicketResponse {
            iroh_endpoint_id: Some("  endpoint-xyz  ".into()),
            iroh_relay_url: Some("https://relay.example.invalid".into()),
            direct_addrs: vec![
                "192.0.2.50:44359".into(),
                "not-a-socket".into(),
                "192.0.2.50:44359".into(),
            ],
            host_candidates: vec!["198.51.100.12:47821".into()],
            ..Default::default()
        };
        let cfg = build_iroh_connect_config(&self_hosted).unwrap();
        assert_eq!(cfg.endpoint_id, "endpoint-xyz");
        assert_eq!(
            cfg.relay_url.as_deref(),
            Some("https://relay.example.invalid")
        );
        assert!(!cfg.use_n0_defaults);
        assert_eq!(cfg.direct_addrs.len(), 1);
        assert_eq!(cfg.direct_addrs[0].to_string(), "192.0.2.50:44359");

        let n0_default = RelayTicketResponse {
            iroh_endpoint_id: Some("endpoint-n0".into()),
            ..Default::default()
        };
        let n0_cfg = build_iroh_connect_config(&n0_default).unwrap();
        assert_eq!(n0_cfg.endpoint_id, "endpoint-n0");
        assert!(n0_cfg.relay_url.is_none());
        assert!(n0_cfg.use_n0_defaults);
    }

    #[test]
    fn parses_outbound_file_batch_entries_and_rejects_invalid_payloads() {
        let entries = parse_file_batch_entries_json(
            r#"[{"name":"notes.txt","path":"/tmp/staging/notes.txt"},{"name":" img.png ","path":" /tmp/staging/img.png "}]"#,
        )
        .unwrap();
        assert_eq!(
            entries,
            vec![
                (
                    "notes.txt".to_owned(),
                    PathBuf::from("/tmp/staging/notes.txt")
                ),
                ("img.png".to_owned(), PathBuf::from("/tmp/staging/img.png")),
            ]
        );

        assert!(parse_file_batch_entries_json("[]").is_err());
        assert!(parse_file_batch_entries_json("not-json").is_err());
        assert!(parse_file_batch_entries_json(r#"[{"name":"","path":"/tmp/a"}]"#).is_err());
        assert!(parse_file_batch_entries_json(r#"[{"name":"a","path":"  "}]"#).is_err());
    }

    #[test]
    fn serializes_received_file_batch_and_single_file_json() {
        let batch = ReceivedFileBatch {
            purpose: FileTransferPurpose::Drop { point: None },
            batch_id: 42,
            staging_dir: PathBuf::from("/data/cache/incoming/batch-42"),
            files: vec![ReceivedFile {
                relative_path: "report.pdf".to_owned(),
                saved_path: PathBuf::from("/data/cache/incoming/batch-42/report.pdf"),
                bytes: 12_345,
            }],
            paths: vec![PathBuf::from("/data/cache/incoming/batch-42/report.pdf")],
            total_bytes: 12_345,
        };
        let encoded = serialize_received_file_batch_json(&batch);
        let v: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(v["batchId"], 42);
        assert_eq!(v["totalBytes"], 12_345);
        assert_eq!(v["stagingDir"], "/data/cache/incoming/batch-42");
        assert_eq!(v["files"][0]["relativePath"], "report.pdf");
        assert_eq!(
            v["files"][0]["savedPath"],
            "/data/cache/incoming/batch-42/report.pdf"
        );
        assert_eq!(v["files"][0]["bytes"], 12_345);

        let single = serialize_received_file_json(&batch.files[0]);
        let sv: serde_json::Value = serde_json::from_str(&single).unwrap();
        assert_eq!(sv["batchId"], 0);
        assert_eq!(sv["totalBytes"], 12_345);
        assert_eq!(sv["files"][0]["relativePath"], "report.pdf");
    }

    #[test]
    fn global_file_staging_dir_round_trips() {
        let dir = PathBuf::from("/tmp/remoters-android-test-staging");
        set_global_file_staging_dir(dir.clone());
        assert_eq!(global_file_staging_dir(), Some(dir));
    }
}
