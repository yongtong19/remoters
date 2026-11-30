//! Async framed JSON-RPC 2.0 & multiplexed stream client for `herdr-core` (`hc`).

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

use super::{
    host_bridge::{AsyncReadSend, AsyncWriteSend},
    protocol::{
        FRAME_AUTOMATIC_INPUT, FRAME_CLOSE, FRAME_CREDIT, FRAME_DATA, FRAME_FOCUS,
        FRAME_HEADER_BYTES, FRAME_RESIZE, HerdrTemplate, HerdrTerminal, decode_frame_header,
        encode_credit_payload, encode_focus_payload, encode_frame, encode_resize_payload,
    },
};

const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_HELLO_LINE_BYTES: usize = 1024 * 1024;
const MAX_BUFFERED_CHANNEL_FRAMES: usize = 64;
const MAX_PUT_FILE_BYTES: usize = 8 * 1024 * 1024;
const PUT_CHUNK_BYTES: usize = 512 * 1024;

pub type AttachDataCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;
pub type AttachCloseCallback = Arc<dyn Fn(Option<String>) + Send + Sync>;

enum ChannelConsumer {
    Events(mpsc::UnboundedSender<Value>),
    Attach {
        on_data: AttachDataCallback,
        on_close: AttachCloseCallback,
    },
}

struct ClientShared {
    next_rpc_id: AtomicU64,
    closed: AtomicBool,
    outbound_tx: mpsc::UnboundedSender<Vec<u8>>,
    pending_rpcs: Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>,
    channels: Mutex<HashMap<u32, ChannelConsumer>>,
    early_frames: Mutex<HashMap<u32, Vec<(u8, Vec<u8>)>>>,
}

impl ClientShared {
    fn send_frame(&self, channel: u32, kind: u8, payload: &[u8]) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            bail!("herdr connection is closed.");
        }
        let wire = encode_frame(channel, kind, payload)?;
        self.outbound_tx
            .send(wire)
            .map_err(|_| anyhow!("herdr writer task stopped."))
    }

    fn register_channel(&self, channel: u32, consumer: ChannelConsumer) {
        let early = {
            let mut early_map = self.early_frames.lock().unwrap_or_else(|e| e.into_inner());
            early_map.remove(&channel)
        };
        if let Some(frames) = early {
            let mut closed_reason: Option<Option<String>> = None;
            for (kind, payload) in frames {
                match kind {
                    FRAME_DATA | FRAME_AUTOMATIC_INPUT => {
                        let len = payload.len();
                        Self::deliver_data_to(&consumer, &payload);
                        if len > 0 {
                            let _ = self.send_frame(
                                channel,
                                FRAME_CREDIT,
                                &encode_credit_payload(len as u32),
                            );
                        }
                    }
                    FRAME_CLOSE => {
                        closed_reason = Some(parse_close_reason(&payload));
                    }
                    _ => {}
                }
            }
            if let Some(reason) = closed_reason {
                if let ChannelConsumer::Attach { on_close, .. } = consumer {
                    on_close(reason);
                }
                return;
            }
        }
        self.channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(channel, consumer);
    }

    fn deliver_data_to(consumer: &ChannelConsumer, payload: &[u8]) {
        match consumer {
            ChannelConsumer::Events(tx) => {
                for line in payload.split(|&b| b == b'\n') {
                    if line.is_empty() {
                        continue;
                    }
                    if let Ok(val) = serde_json::from_slice::<Value>(line) {
                        let _ = tx.send(val);
                    }
                }
            }
            ChannelConsumer::Attach { on_data, .. } => {
                on_data(payload);
            }
        }
    }

    fn fail_all(&self, reason: &str) {
        self.closed.store(true, Ordering::Release);
        {
            let mut pending = self.pending_rpcs.lock().unwrap_or_else(|e| e.into_inner());
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err(anyhow!("{reason}")));
            }
        }
        {
            let mut ch = self.channels.lock().unwrap_or_else(|e| e.into_inner());
            for (_, consumer) in ch.drain() {
                if let ChannelConsumer::Attach { on_close, .. } = consumer {
                    on_close(Some(reason.to_owned()));
                }
            }
        }
        self.early_frames
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

fn parse_close_reason(payload: &[u8]) -> Option<String> {
    if payload.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_slice::<Value>(payload) {
        for key in ["message", "reason", "error"] {
            if let Some(s) = v.get(key).and_then(Value::as_str) {
                return Some(s.to_owned());
            }
        }
    }
    String::from_utf8(payload.to_vec())
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

async fn read_hello_line(reader: &mut dyn AsyncReadSend) -> Result<Vec<u8>> {
    let mut line = Vec::with_capacity(512);
    loop {
        let mut byte = [0u8; 1];
        let n = reader.read(&mut byte).await?;
        if n == 0 {
            bail!("hc connect closed before completing hello handshake.");
        }
        if byte[0] == b'\n' {
            break;
        }
        if byte[0] != b'\r' {
            line.push(byte[0]);
        }
        ensure!(
            line.len() <= MAX_HELLO_LINE_BYTES,
            "hc hello response exceeded maximum line size."
        );
    }
    Ok(line)
}

#[derive(Debug, Deserialize)]
struct HelloResp {
    #[serde(default)]
    framed: bool,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    features: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ListResp {
    #[serde(default)]
    terminals: Vec<HerdrTerminal>,
}

#[derive(Debug, Deserialize)]
struct TemplatesResp {
    #[serde(default)]
    templates: Vec<HerdrTemplate>,
}

#[derive(Debug, Deserialize)]
struct SubscribeResp {
    channel: Option<u32>,
    #[serde(default)]
    terminals: Vec<HerdrTerminal>,
}

#[derive(Debug, Deserialize)]
struct AttachResp {
    channel: u32,
    terminal: HerdrTerminal,
    #[serde(default)]
    automatic_input: bool,
}

#[derive(Debug, Deserialize)]
struct PutResp {
    path: String,
    bytes: u64,
}

pub struct AttachedChannel {
    pub channel: u32,
    pub terminal: HerdrTerminal,
    pub automatic_input: bool,
}

pub struct HerdrFramedClient {
    pub hc_version: Option<String>,
    supports_put_chunks: bool,
    shared: Arc<ClientShared>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    writer_task: Mutex<Option<JoinHandle<()>>>,
}

impl HerdrFramedClient {
    pub async fn connect(
        mut writer: Box<dyn AsyncWriteSend>,
        mut reader: Box<dyn AsyncReadSend>,
    ) -> Result<Self> {
        let hello_req = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "hello",
            "params": { "framed": true }
        }))?;
        timeout(RPC_TIMEOUT, async {
            writer.write_all(&hello_req).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("Timed out sending hc hello.")??;

        let line = timeout(RPC_TIMEOUT, read_hello_line(&mut *reader))
            .await
            .context("Timed out waiting for hc hello response.")??;
        let rpc: Value = serde_json::from_slice(&line).context("Invalid JSON in hc hello.")?;
        if let Some(err) = rpc.get("error") {
            bail!("hc hello error: {err}");
        }
        let hello: HelloResp = serde_json::from_value(
            rpc.get("result")
                .cloned()
                .context("hc hello missing result")?,
        )?;
        ensure!(
            hello.framed,
            "hc core declined framed mode (version={:?}).",
            hello.version
        );

        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let shared = Arc::new(ClientShared {
            next_rpc_id: AtomicU64::new(2),
            closed: AtomicBool::new(false),
            outbound_tx,
            pending_rpcs: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            early_frames: Mutex::new(HashMap::new()),
        });

        let shared_w = Arc::clone(&shared);
        let writer_task = tokio::spawn(async move {
            while let Some(mut first) = outbound_rx.recv().await {
                if writer.write_all(&first).await.is_err() {
                    shared_w.fail_all("herdr write failed");
                    return;
                }
                while let Ok(more) = outbound_rx.try_recv() {
                    first = more;
                    if writer.write_all(&first).await.is_err() {
                        shared_w.fail_all("herdr write failed");
                        return;
                    }
                }
                if writer.flush().await.is_err() {
                    shared_w.fail_all("herdr flush failed");
                    return;
                }
            }
        });

        let shared_r = Arc::clone(&shared);
        let reader_task = tokio::spawn(async move {
            let mut hdr_buf = [0u8; FRAME_HEADER_BYTES];
            loop {
                if let Err(err) = reader.read_exact(&mut hdr_buf).await {
                    shared_r.fail_all(&format!("herdr stream closed: {err}"));
                    return;
                }
                let hdr = match decode_frame_header(&hdr_buf) {
                    Ok(hdr) => hdr,
                    Err(err) => {
                        shared_r.fail_all(&format!("herdr invalid frame header: {err:#}"));
                        return;
                    }
                };
                let mut payload = vec![0u8; hdr.len as usize];
                if !payload.is_empty()
                    && let Err(err) = reader.read_exact(&mut payload).await
                {
                    shared_r.fail_all(&format!("herdr stream truncated: {err}"));
                    return;
                }

                if hdr.channel == 0 {
                    if hdr.kind == FRAME_DATA {
                        match serde_json::from_slice::<Value>(&payload) {
                            Ok(val) => {
                                if let Some(id) = val.get("id").and_then(Value::as_u64) {
                                    let tx = shared_r
                                        .pending_rpcs
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .remove(&id);
                                    if let Some(tx) = tx {
                                        if let Some(err) = val.get("error") {
                                            let msg = err
                                                .get("message")
                                                .and_then(Value::as_str)
                                                .unwrap_or("unknown herdr RPC error");
                                            let _ = tx.send(Err(anyhow!("{msg}")));
                                        } else {
                                            let _ = tx.send(Ok(val
                                                .get("result")
                                                .cloned()
                                                .unwrap_or(Value::Null)));
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                shared_r
                                    .fail_all(&format!("herdr invalid JSON-RPC payload: {err}"));
                                return;
                            }
                        }
                    } else if hdr.kind == FRAME_CLOSE {
                        let reason =
                            parse_close_reason(&payload).unwrap_or_else(|| "closed by core".into());
                        shared_r.fail_all(&reason);
                        return;
                    }
                } else {
                    enum RouteOutcome {
                        Events(mpsc::UnboundedSender<Value>),
                        AttachData(AttachDataCallback),
                        AttachClosed(Option<String>, AttachCloseCallback),
                        Buffered,
                    }

                    let route = {
                        let mut ch_map =
                            shared_r.channels.lock().unwrap_or_else(|e| e.into_inner());
                        match ch_map.get(&hdr.channel) {
                            Some(ChannelConsumer::Events(tx)) => match hdr.kind {
                                FRAME_DATA | FRAME_AUTOMATIC_INPUT => {
                                    Some(RouteOutcome::Events(tx.clone()))
                                }
                                FRAME_CLOSE => {
                                    ch_map.remove(&hdr.channel);
                                    None
                                }
                                _ => None,
                            },
                            Some(ChannelConsumer::Attach { on_data, on_close }) => match hdr.kind {
                                FRAME_DATA | FRAME_AUTOMATIC_INPUT => {
                                    Some(RouteOutcome::AttachData(Arc::clone(on_data)))
                                }
                                FRAME_CLOSE => {
                                    let on_close = Arc::clone(on_close);
                                    ch_map.remove(&hdr.channel);
                                    Some(RouteOutcome::AttachClosed(
                                        parse_close_reason(&payload),
                                        on_close,
                                    ))
                                }
                                _ => None,
                            },
                            None => {
                                let mut early = shared_r
                                    .early_frames
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                let queue = early.entry(hdr.channel).or_default();
                                if queue.len() < MAX_BUFFERED_CHANNEL_FRAMES {
                                    queue.push((hdr.kind, std::mem::take(&mut payload)));
                                }
                                Some(RouteOutcome::Buffered)
                            }
                        }
                    };

                    match route {
                        Some(RouteOutcome::Events(tx)) => {
                            let len = payload.len();
                            for line in payload.split(|&b| b == b'\n') {
                                if line.is_empty() {
                                    continue;
                                }
                                if let Ok(val) = serde_json::from_slice::<Value>(line) {
                                    let _ = tx.send(val);
                                }
                            }
                            if len > 0 {
                                let _ = shared_r.send_frame(
                                    hdr.channel,
                                    FRAME_CREDIT,
                                    &encode_credit_payload(len as u32),
                                );
                            }
                        }
                        Some(RouteOutcome::AttachData(cb)) => {
                            let len = payload.len();
                            cb(&payload);
                            if len > 0 {
                                let _ = shared_r.send_frame(
                                    hdr.channel,
                                    FRAME_CREDIT,
                                    &encode_credit_payload(len as u32),
                                );
                            }
                        }
                        Some(RouteOutcome::AttachClosed(reason, cb)) => {
                            cb(reason);
                        }
                        Some(RouteOutcome::Buffered) | None => {}
                    }
                }
            }
        });

        let supports_put_chunks = hello.features.iter().any(|f| f == "put_chunks");
        Ok(Self {
            hc_version: hello.version,
            supports_put_chunks,
            shared,
            reader_task: Mutex::new(Some(reader_task)),
            writer_task: Mutex::new(Some(writer_task)),
        })
    }

    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.shared.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.shared
            .pending_rpcs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);

        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        if let Err(err) = self.shared.send_frame(0, FRAME_DATA, &body) {
            self.shared
                .pending_rpcs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(err);
        }

        match timeout(RPC_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(anyhow!("herdr RPC {method} cancelled (connection closed)")),
            Err(_) => {
                self.shared
                    .pending_rpcs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(anyhow!("Timed out calling herdr method {method}"))
            }
        }
    }

    pub async fn list_terminals(&self, all: bool) -> Result<Vec<HerdrTerminal>> {
        let res = self.request("terminal.list", json!({ "all": all })).await?;
        let parsed: ListResp = serde_json::from_value(res)?;
        Ok(parsed.terminals)
    }

    pub async fn list_templates(&self) -> Result<Vec<HerdrTemplate>> {
        let res = self.request("templates.list", json!({})).await?;
        let parsed: TemplatesResp = serde_json::from_value(res)?;
        Ok(parsed.templates)
    }

    pub async fn subscribe_events(
        &self,
    ) -> Result<(Vec<HerdrTerminal>, mpsc::UnboundedReceiver<Value>)> {
        let res = self.request("events.subscribe", json!({})).await?;
        let parsed: SubscribeResp = serde_json::from_value(res)?;
        let channel = parsed
            .channel
            .context("events.subscribe did not return a framed channel")?;
        let (tx, rx) = mpsc::unbounded_channel();
        self.shared
            .register_channel(channel, ChannelConsumer::Events(tx));
        Ok((parsed.terminals, rx))
    }

    pub async fn run_terminal(&self, params: Value) -> Result<HerdrTerminal> {
        let res = self.request("terminal.run", params).await?;
        let parsed: HerdrTerminal = serde_json::from_value(res)?;
        Ok(parsed)
    }

    pub async fn attach_terminal(
        &self,
        terminal: &str,
        cols: u16,
        rows: u16,
        on_data: AttachDataCallback,
        on_close: AttachCloseCallback,
    ) -> Result<AttachedChannel> {
        let res = self
            .request(
                "terminal.attach",
                json!({
                    "terminal": terminal,
                    "cols": cols.max(2),
                    "rows": rows.max(2),
                    "history": 2000u32,
                    "resumed": false,
                }),
            )
            .await?;
        let parsed: AttachResp = serde_json::from_value(res)?;
        self.shared.register_channel(
            parsed.channel,
            ChannelConsumer::Attach { on_data, on_close },
        );
        Ok(AttachedChannel {
            channel: parsed.channel,
            terminal: parsed.terminal,
            automatic_input: parsed.automatic_input,
        })
    }

    pub fn send_channel_data(
        &self,
        channel: u32,
        data: &[u8],
        automatic_input: bool,
    ) -> Result<()> {
        let kind = if automatic_input {
            FRAME_AUTOMATIC_INPUT
        } else {
            FRAME_DATA
        };
        self.shared.send_frame(channel, kind, data)
    }

    pub fn resize_channel(&self, channel: u32, cols: u16, rows: u16) -> Result<()> {
        self.shared.send_frame(
            channel,
            FRAME_RESIZE,
            &encode_resize_payload(cols.max(2), rows.max(2)),
        )
    }

    pub fn focus_channel(&self, channel: u32, focused: bool) -> Result<()> {
        self.shared
            .send_frame(channel, FRAME_FOCUS, &encode_focus_payload(focused))
    }

    pub fn close_channel(&self, channel: u32) -> Result<()> {
        self.shared
            .channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&channel);
        self.shared.send_frame(channel, FRAME_CLOSE, &[])
    }

    pub async fn interrupt_terminal(&self, terminal: &str) -> Result<()> {
        let _ = self
            .request("terminal.interrupt", json!({ "terminal": terminal }))
            .await?;
        Ok(())
    }

    pub async fn kill_terminal(&self, terminal: &str) -> Result<()> {
        let _ = self
            .request("terminal.kill", json!({ "terminal": terminal }))
            .await?;
        Ok(())
    }

    pub async fn remove_terminal(&self, terminal: &str) -> Result<()> {
        let _ = self
            .request("terminal.rm", json!({ "terminal": terminal }))
            .await?;
        Ok(())
    }

    pub async fn send_text(&self, terminal: &str, text: &str) -> Result<()> {
        let _ = self
            .request(
                "terminal.send",
                json!({ "terminal": terminal, "text": text }),
            )
            .await?;
        Ok(())
    }

    pub async fn put_file(&self, terminal: &str, local_path: &Path) -> Result<(String, u64)> {
        let bytes = tokio::fs::read(local_path)
            .await
            .with_context(|| format!("Failed to read {}", local_path.display()))?;
        ensure!(
            bytes.len() <= MAX_PUT_FILE_BYTES,
            "File exceeds 8 MiB limit for terminal.put_begin ({} bytes).",
            bytes.len()
        );
        let file_name = local_path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .context("File path has no valid UTF-8 filename.")?;

        if !self.supports_put_chunks {
            let b64 = crate::account_runtime::base64_encode(&bytes);
            let res = self
                .request(
                    "terminal.put",
                    json!({
                        "terminal": terminal,
                        "name": file_name,
                        "data": b64,
                    }),
                )
                .await?;
            let parsed: PutResp = serde_json::from_value(res)?;
            return Ok((parsed.path, parsed.bytes));
        }

        let now_nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seq = self.shared.next_rpc_id.fetch_add(1, Ordering::Relaxed) as u32;
        let transfer_id = format!("{now_nanos:016x}{:08x}{seq:08x}", std::process::id());
        let _ = self
            .request(
                "terminal.put_begin",
                json!({
                    "terminal": terminal,
                    "transfer": transfer_id,
                    "name": file_name,
                    "bytes": bytes.len(),
                }),
            )
            .await?;

        let mut offset = 0usize;
        while offset < bytes.len() {
            let end = (offset + PUT_CHUNK_BYTES).min(bytes.len());
            let b64 = crate::account_runtime::base64_encode(&bytes[offset..end]);
            if let Err(err) = self
                .request(
                    "terminal.put_chunk",
                    json!({
                        "transfer": transfer_id,
                        "offset": offset,
                        "data": b64,
                    }),
                )
                .await
            {
                let _ = self
                    .request("terminal.put_abort", json!({ "transfer": transfer_id }))
                    .await;
                return Err(err);
            }
            offset = end;
        }

        let res = match self
            .request("terminal.put_finish", json!({ "transfer": transfer_id }))
            .await
        {
            Ok(val) => val,
            Err(err) => {
                let _ = self
                    .request("terminal.put_abort", json!({ "transfer": transfer_id }))
                    .await;
                return Err(err);
            }
        };
        let parsed: PutResp = serde_json::from_value(res)?;
        Ok((parsed.path, parsed.bytes))
    }

    pub fn close(&self) {
        self.shared.fail_all("client shutdown");
        if let Some(h) = self
            .reader_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            h.abort();
        }
        if let Some(h) = self
            .writer_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            h.abort();
        }
    }
}

impl Drop for HerdrFramedClient {
    fn drop(&mut self) {
        self.close();
    }
}
