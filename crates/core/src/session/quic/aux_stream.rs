use std::{
    future::Future,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use tokio::{
    sync::{Semaphore, mpsc, watch},
    task::JoinSet,
    time::timeout,
};

use super::{
    aux_types::{
        AudioFrame, AudioQueueGuard, AudioSendQueue, ClipboardData, ClipboardImageFormat,
        CursorImage, CursorShape, CursorUpdate, FileBatchTracker, FileTransferMetadata,
        FileTransferPurpose, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_TEXT_BYTES,
        MAX_CURSOR_DIMENSION, MAX_FILE_TRANSFER_BYTES, MAX_RELATIVE_PATH_BYTES,
        MIC_FRAME_HEADER_BYTES, MicFrame, MicFrameQueue, MicQueueGuard, ReceivedFile,
        SessionAuxiliary, create_safe_destination, next_file_batch_id, sanitize_relative_path,
        validate_audio_params,
    },
    conn::{QuicConnection, QuicReadExactError, QuicRecvStream, QuicSendStream},
    protocol::{CAP_AUX_AGENT, CAP_AUX_LZ4, LOCAL_AUX_CAPABILITIES},
    transport::{normal_close, normal_read_close},
};

use crate::{
    coherence::{CoherenceHostEvent, CoherenceViewerCommand, MAX_COHERENCE_MSG_BYTES},
    kvm::{KvmControlMessage, MAX_KVM_MSG_BYTES},
    protocol::{Control, HostDisplayDescriptor, MAX_CONTROL_JSON_BYTES},
    static_frame::{MAX_STATIC_FRAME_BYTES, StaticFrameBatch},
    ui_tree::{
        MAX_UI_TREE_ERROR_BYTES, MAX_UI_TREE_REQUEST_BYTES, MAX_UI_TREE_SNAPSHOT_BYTES,
        UiTreeHandler, UiTreeRequest, UiTreeSnapshot,
    },
};

const AUX_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const AUX_UI_TREE_TIMEOUT: Duration = Duration::from_secs(8);
const AUX_UI_TREE_COLLECT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_UI_TREE_QUERIES: usize = 2;
pub(super) const AUX_CLIPBOARD: u8 = 1;
const AUX_FILE: u8 = 2;
const AUX_CURSOR: u8 = 3;
pub(super) const AUX_AUDIO: u8 = 4;
const AUX_CURSOR_MODE: u8 = 5;
const AUX_CONTROL: u8 = 6;
pub(super) const AUX_MIC_AUDIO: u8 = 7;
pub(super) const AUX_MIC_STATE: u8 = 8;
pub(super) const AUX_FILE_BATCH: u8 = 9;
pub(super) const AUX_STATIC_FRAME: u8 = 10;
pub(super) const AUX_UI_TREE: u8 = 11;
pub(super) const AUX_COHERENCE: u8 = 12;
pub(super) const COHERENCE_DIR_VIEWER_CMD: u8 = 0;
pub(super) const COHERENCE_DIR_HOST_EVENT: u8 = 1;
pub(super) const AUX_KVM: u8 = 13;
pub(super) const AUX_CLIPBOARD_LZ4: u8 = 14;
pub(super) const AUX_FILE_BATCH_LZ4: u8 = 15;
pub(super) const AUX_CAPABILITIES: u8 = 16;
pub(super) const AUX_AGENT: u8 = 17;

/// Write half of a multiplexed bidirectional `AUX_AGENT` QUIC stream.
pub struct AgentQuicSend(QuicSendStream);

impl AgentQuicSend {
    pub async fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        self.0
            .write_all(buf)
            .await
            .map_err(|err| anyhow::anyhow!("Agent QUIC stream write failed: {err}"))
    }

    pub fn finish(&mut self) -> Result<()> {
        self.0.finish()
    }

    pub fn reset(&mut self, code: u32) {
        self.0.reset(code);
    }
}

/// Read half of a multiplexed bidirectional `AUX_AGENT` QUIC stream.
pub struct AgentQuicRecv(QuicRecvStream);

impl AgentQuicRecv {
    pub async fn read_chunk(&mut self, max_len: usize) -> Result<Option<Vec<u8>>> {
        let mut buf = vec![0u8; max_len.max(1)];
        match self.0.read(&mut buf).await {
            Ok(Some(n)) => {
                buf.truncate(n);
                Ok(Some(buf))
            }
            Ok(None) => Ok(None),
            Err(err) => Err(anyhow::anyhow!("Agent QUIC stream read failed: {err}")),
        }
    }

    pub async fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        self.0
            .read_exact(buf)
            .await
            .map_err(|err| anyhow::anyhow!("Agent QUIC stream read_exact failed: {err}"))
    }

    pub fn stop(&mut self, code: u32) {
        self.0.stop(code);
    }
}

pub type AgentStreamFuture = Pin<Box<dyn Future<Output = Result<()>> + Send>>;
pub type AgentStreamHandler =
    Arc<dyn Fn(AgentQuicSend, AgentQuicRecv) -> AgentStreamFuture + Send + Sync>;
const FILE_PURPOSE_DROP_NO_POINT: u8 = 0;
const FILE_PURPOSE_DROP_POINT: u8 = 1;
const FILE_PURPOSE_CLIPBOARD: u8 = 2;
pub(super) const AUX_FILE_CHUNK_SIZE: usize = 128 * 1024;
pub(super) const AUX_CLIPBOARD_LZ4_THRESHOLD_BYTES: usize = 4096;
pub(super) const FILE_CHUNK_FLAG_RAW: u8 = 0;
pub(super) const FILE_CHUNK_FLAG_LZ4: u8 = 1;
const LZ4_LEN_PREFIX_BYTES: usize = 4;

const ALREADY_COMPRESSED_EXTENSIONS: &[&str] = &[
    "zip", "7z", "rar", "gz", "bz2", "xz", "zst", "dmg", "apk", "ipa", "deb", "mp4", "mkv", "mov",
    "webm", "mp3", "aac", "opus", "flac", "jpg", "jpeg", "png", "webp", "avif", "gif", "heic",
    "pdf", "woff2",
];

pub(super) fn has_already_compressed_extension(relative_path: &str) -> bool {
    Path::new(relative_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ALREADY_COMPRESSED_EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

pub(super) enum ClipboardWirePayload<'a> {
    Raw(&'a [u8]),
    Lz4 {
        compressed: Vec<u8>,
        uncompressed_len: usize,
    },
}

pub(super) fn encode_clipboard_text_wire(
    text: &str,
    peer_supports_aux_lz4: bool,
) -> ClipboardWirePayload<'_> {
    let raw = text.as_bytes();
    if peer_supports_aux_lz4 && raw.len() > AUX_CLIPBOARD_LZ4_THRESHOLD_BYTES {
        let compressed = lz4_flex::block::compress(raw);
        if LZ4_LEN_PREFIX_BYTES
            .checked_add(compressed.len())
            .is_some_and(|lz4_total| lz4_total < raw.len())
        {
            return ClipboardWirePayload::Lz4 {
                compressed,
                uncompressed_len: raw.len(),
            };
        }
    }
    ClipboardWirePayload::Raw(raw)
}

pub(super) enum EncodedFileChunk {
    Raw {
        len: usize,
    },
    Lz4 {
        compressed: Vec<u8>,
        uncompressed_len: usize,
    },
}

pub(super) struct AdaptiveFileChunkEncoder {
    bypass_lz4: bool,
    chunks_seen: usize,
    initial_incompressible: usize,
    #[cfg(test)]
    pub(super) lz4_attempts: usize,
    #[cfg(test)]
    pub(super) lz4_emitted: usize,
    #[cfg(test)]
    pub(super) raw_emitted: usize,
}

impl AdaptiveFileChunkEncoder {
    pub(super) fn new(relative_path: &str) -> Self {
        Self {
            bypass_lz4: has_already_compressed_extension(relative_path),
            chunks_seen: 0,
            initial_incompressible: 0,
            #[cfg(test)]
            lz4_attempts: 0,
            #[cfg(test)]
            lz4_emitted: 0,
            #[cfg(test)]
            raw_emitted: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn is_bypassed(&self) -> bool {
        self.bypass_lz4
    }

    pub(super) fn encode_chunk(&mut self, chunk: &[u8]) -> EncodedFileChunk {
        let chunk_idx = self.chunks_seen;
        self.chunks_seen += 1;
        if self.bypass_lz4 || chunk.len() <= LZ4_LEN_PREFIX_BYTES {
            #[cfg(test)]
            {
                self.raw_emitted += 1;
            }
            return EncodedFileChunk::Raw { len: chunk.len() };
        }

        #[cfg(test)]
        {
            self.lz4_attempts += 1;
        }
        let compressed = lz4_flex::block::compress(chunk);
        let lz4_wire_len = LZ4_LEN_PREFIX_BYTES.saturating_add(compressed.len());

        // ZFS-style early abort: if the first 2 consecutive chunks of a file fail to compress
        // by at least ~5% (wire <= 95% of raw), mark the remainder of the file incompressible.
        if chunk_idx < 2 && lz4_wire_len.saturating_mul(20) > chunk.len().saturating_mul(19) {
            self.initial_incompressible += 1;
            if self.initial_incompressible >= 2 {
                self.bypass_lz4 = true;
            }
        }

        if lz4_wire_len < chunk.len() {
            #[cfg(test)]
            {
                self.lz4_emitted += 1;
            }
            EncodedFileChunk::Lz4 {
                compressed,
                uncompressed_len: chunk.len(),
            }
        } else {
            #[cfg(test)]
            {
                self.raw_emitted += 1;
            }
            EncodedFileChunk::Raw { len: chunk.len() }
        }
    }
}

/// Advertises local auxiliary capabilities (`AUX_CAPABILITIES = 16`) to a peer that indicated
/// support during handshake. Returns `true` iff the peer acknowledged cleanly with `ack = 0`.
pub(super) async fn advertise_aux_capabilities(connection: &QuicConnection, caps: u64) -> bool {
    let Ok((mut send, mut recv)) = connection.open_bi().await else {
        return false;
    };
    let _ = send.set_priority(8);
    let mut msg = [0u8; 9];
    msg[0] = AUX_CAPABILITIES;
    msg[1..9].copy_from_slice(&caps.to_be_bytes());
    if send.write_all(&msg).await.is_err() || send.finish().is_err() {
        return false;
    }
    let mut ack = [0u8; 1];
    matches!(
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await,
        Ok(Ok(())) if ack[0] == 0
    )
}

#[derive(Clone)]
pub(super) struct AuxFileConfig {
    pub(super) receive_dir: Option<PathBuf>,
    pub(super) staging_dir: Option<Arc<StdMutex<PathBuf>>>,
    pub(super) allow_drop_batch: bool,
    pub(super) allow_clipboard_batch: bool,
}

fn sanitize_wire_path(relative_path: &str) -> Result<String> {
    let sanitized = sanitize_relative_path(relative_path)?;
    let wire_path = sanitized
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    ensure!(
        wire_path.len() <= MAX_RELATIVE_PATH_BYTES && wire_path.len() <= usize::from(u16::MAX),
        "Relative file path is too long."
    );
    Ok(wire_path)
}

#[derive(Clone)]
pub struct AuxSender {
    pub(super) connection: QuicConnection,
    pub(super) cursor: Option<watch::Sender<Option<CursorUpdate>>>,
    pub(super) audio: Option<Arc<AudioSendQueue>>,
    pub(super) mic: Option<Arc<MicFrameQueue>>,
    pub(super) static_frame: Option<watch::Sender<Option<StaticFrameBatch>>>,
    pub(super) peer_aux_caps: Arc<AtomicU64>,
}

impl AuxSender {
    /// Returns `true` if the remote peer negotiated `CAP_AUX_LZ4` support.
    pub fn peer_supports_aux_lz4(&self) -> bool {
        (self.peer_aux_caps.load(Ordering::Acquire) & CAP_AUX_LZ4) != 0
    }

    /// Returns `true` if the remote peer negotiated `CAP_AUX_AGENT` support.
    pub fn peer_supports_agent(&self) -> bool {
        (self.peer_aux_caps.load(Ordering::Acquire) & CAP_AUX_AGENT) != 0
    }

    /// Opens a long-lived bidirectional `AUX_AGENT` stream to the remote host.
    pub async fn open_agent_stream(&self) -> Result<(AgentQuicSend, AgentQuicRecv)> {
        let (mut send, mut recv) = timeout(AUX_ACK_TIMEOUT, self.connection.open_bi())
            .await
            .context("Timed out opening AUX_AGENT stream.")??;
        send.set_priority(3)?;
        timeout(AUX_ACK_TIMEOUT, send.write_all(&[AUX_AGENT]))
            .await
            .context("Timed out writing AUX_AGENT stream header.")??;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack))
            .await
            .context("Timed out waiting for AUX_AGENT stream acknowledgement.")??;
        ensure!(
            ack[0] == 0,
            "Remote host rejected AUX_AGENT stream (view-only or unavailable)."
        );
        Ok((AgentQuicSend(send), AgentQuicRecv(recv)))
    }

    #[cfg(test)]
    pub(super) fn set_peer_aux_caps_for_test(&self, caps: u64) {
        self.peer_aux_caps.store(caps, Ordering::Release);
    }

    pub fn send_cursor(&self, update: CursorUpdate) -> Result<()> {
        update.validate()?;
        let cursor = self
            .cursor
            .as_ref()
            .context("Cursor updates can only be sent from the host.")?;
        cursor
            .send(Some(update))
            .map_err(|_| anyhow::anyhow!("Host cursor channel closed."))
    }

    pub fn send_static_frame(&self, batch: StaticFrameBatch) -> Result<()> {
        batch.validate()?;
        let static_frame = self
            .static_frame
            .as_ref()
            .context("Static frame overlays can only be sent from the host.")?;
        static_frame
            .send(Some(batch))
            .map_err(|_| anyhow::anyhow!("Host static frame channel closed."))
    }

    pub fn send_audio(&self, frame: AudioFrame) -> Result<()> {
        frame.validate()?;
        let audio = self
            .audio
            .as_ref()
            .context("Audio frames can only be sent from the host.")?;
        audio.push(frame)
    }

    pub fn send_mic_audio(&self, frame: MicFrame) -> Result<()> {
        frame.validate()?;
        let mic = self
            .mic
            .as_ref()
            .context("Microphone audio is unavailable in view-only or host sessions.")?;
        mic.push(frame).map(|_| ())
    }

    pub fn clear_mic_queue(&self) {
        if let Some(mic) = &self.mic {
            mic.clear();
        }
    }

    pub async fn send_mic_state(&self, enabled: bool) -> Result<()> {
        ensure!(
            self.mic.is_some(),
            "Microphone passthrough is unavailable in view-only or host sessions."
        );
        if !enabled {
            self.clear_mic_queue();
        }
        let (mut send, mut recv) = self.connection.open_bi().await?;
        send.set_priority(4)?;
        send.write_all(&[AUX_MIC_STATE, u8::from(enabled)]).await?;
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(ack[0] == 0, "Remote host rejected microphone passthrough.");
        Ok(())
    }

    pub async fn send_cursor_mode(&self, embedded: bool) -> Result<()> {
        let (mut send, mut recv) = self.connection.open_bi().await?;
        send.set_priority(4)?;
        send.write_all(&[AUX_CURSOR_MODE, u8::from(embedded)])
            .await?;
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(ack[0] == 0, "Remote host cursor mode update was rejected.");
        Ok(())
    }

    pub async fn send_control(&self, control: &Control) -> Result<()> {
        let payload = control.encode_json()?;
        let (mut send, mut recv) = self.connection.open_bi().await?;
        send.set_priority(4)?;
        let mut header = [0u8; 5];
        header[0] = AUX_CONTROL;
        header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        send.write_all(&header).await?;
        send.write_all(&payload).await?;
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(ack[0] == 0, "Remote control message was rejected.");
        Ok(())
    }

    pub async fn send_host_displays(
        &self,
        displays: Vec<HostDisplayDescriptor>,
        active_id: String,
    ) -> Result<()> {
        self.send_control(&Control::HostDisplays {
            displays,
            active_id,
        })
        .await
    }

    pub async fn send_switch_display(&self, display_id: String) -> Result<()> {
        self.send_control(&Control::SwitchDisplay { display_id })
            .await
    }

    pub async fn send_coherence_command(&self, command: &CoherenceViewerCommand) -> Result<()> {
        let payload = command.encode_json()?;
        let (mut send, mut recv) = self.connection.open_bi().await?;
        send.set_priority(4)?;
        let mut header = [0u8; 6];
        header[0] = AUX_COHERENCE;
        header[1] = COHERENCE_DIR_VIEWER_CMD;
        header[2..6].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        send.write_all(&header).await?;
        send.write_all(&payload).await?;
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(ack[0] == 0, "Remote host rejected coherence command.");
        Ok(())
    }

    pub async fn send_coherence_event(&self, event: &CoherenceHostEvent) -> Result<()> {
        let payload = event.encode_json()?;
        let (mut send, mut recv) = self.connection.open_bi().await?;
        send.set_priority(3)?;
        let mut header = [0u8; 6];
        header[0] = AUX_COHERENCE;
        header[1] = COHERENCE_DIR_HOST_EVENT;
        header[2..6].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        send.write_all(&header).await?;
        send.write_all(&payload).await?;
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(ack[0] == 0, "Remote viewer rejected coherence event.");
        Ok(())
    }

    pub async fn send_kvm(&self, message: &KvmControlMessage) -> Result<()> {
        let payload = message.encode_json()?;
        let (mut send, mut recv) = self.connection.open_bi().await?;
        send.set_priority(4)?;
        let mut header = [0u8; 5];
        header[0] = AUX_KVM;
        header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        send.write_all(&header).await?;
        send.write_all(&payload).await?;
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(
            ack[0] == 0,
            "Remote KVM/Sidecar control message was rejected."
        );
        Ok(())
    }

    pub async fn request_ui_tree(&self, req: &UiTreeRequest) -> Result<UiTreeSnapshot> {
        let payload = req.encode_json()?;
        let (mut send, mut recv) = timeout(AUX_UI_TREE_TIMEOUT, self.connection.open_bi())
            .await
            .context("Timed out opening UI tree stream.")??;
        send.set_priority(3)?;
        let mut header = [0u8; 5];
        header[0] = AUX_UI_TREE;
        header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        timeout(AUX_UI_TREE_TIMEOUT, async {
            send.write_all(&header).await?;
            send.write_all(&payload).await?;
            send.finish()?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("Timed out sending UI tree request.")??;

        timeout(AUX_UI_TREE_TIMEOUT, async {
            let mut resp_header = [0u8; 5];
            recv.read_exact(&mut resp_header).await?;
            let status = resp_header[0];
            let len = u32::from_be_bytes([
                resp_header[1],
                resp_header[2],
                resp_header[3],
                resp_header[4],
            ]) as usize;
            if status == 0 {
                ensure!(
                    (1..=MAX_UI_TREE_SNAPSHOT_BYTES).contains(&len),
                    "UI tree snapshot length ({len}) out of range."
                );
                let mut body = vec![0u8; len];
                recv.read_exact(&mut body).await?;
                UiTreeSnapshot::decode_json(&body)
            } else {
                ensure!(
                    len <= MAX_UI_TREE_ERROR_BYTES,
                    "UI tree error message length ({len}) out of range."
                );
                let mut body = vec![0u8; len];
                if len > 0 {
                    recv.read_exact(&mut body).await?;
                }
                let message = String::from_utf8_lossy(&body).trim().to_owned();
                if message.is_empty() {
                    bail!("Remote host rejected UI tree request.");
                }
                bail!("Remote host UI tree error: {message}");
            }
        })
        .await
        .context("Timed out waiting for host UI tree snapshot.")?
    }

    pub async fn send_clipboard(&self, data: &ClipboardData) -> Result<()> {
        match data {
            ClipboardData::Text(text) => {
                ensure!(
                    text.len() <= MAX_CLIPBOARD_TEXT_BYTES,
                    "Clipboard text exceeds the size limit."
                );
                let (mut send, mut recv) = self.connection.open_bi().await?;
                send.set_priority(2)?;
                match encode_clipboard_text_wire(text, self.peer_supports_aux_lz4()) {
                    ClipboardWirePayload::Lz4 {
                        compressed,
                        uncompressed_len,
                    } => {
                        let mut header = [0u8; 10];
                        header[0] = AUX_CLIPBOARD_LZ4;
                        header[1] = 0; // Text variant
                        header[2..6].copy_from_slice(&(compressed.len() as u32).to_be_bytes());
                        header[6..10].copy_from_slice(&(uncompressed_len as u32).to_be_bytes());
                        send.write_all(&header).await?;
                        send.write_all(&compressed).await?;
                    }
                    ClipboardWirePayload::Raw(payload) => {
                        let mut header = [0u8; 6];
                        header[0] = AUX_CLIPBOARD;
                        header[1] = 0;
                        header[2..6].copy_from_slice(&(payload.len() as u32).to_be_bytes());
                        send.write_all(&header).await?;
                        send.write_all(payload).await?;
                    }
                }
                send.finish()?;
                let mut ack = [0u8; 1];
                timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
                ensure!(ack[0] == 0, "Remote clipboard sync was rejected.");
                Ok(())
            }
            ClipboardData::Image { format, bytes } => {
                ensure!(
                    bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES,
                    "Clipboard image exceeds the size limit."
                );
                let (mut send, mut recv) = self.connection.open_bi().await?;
                send.set_priority(2)?;
                let mut header = [0u8; 6];
                header[0] = AUX_CLIPBOARD;
                header[1] = *format as u8;
                header[2..6].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
                send.write_all(&header).await?;
                send.write_all(bytes.as_slice()).await?;
                send.finish()?;
                let mut ack = [0u8; 1];
                timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
                ensure!(ack[0] == 0, "Remote clipboard sync was rejected.");
                Ok(())
            }
        }
    }

    pub async fn send_file<F>(
        &self,
        relative_path: &str,
        source_path: &Path,
        mut on_progress: F,
    ) -> Result<u64>
    where
        F: FnMut(u64, u64),
    {
        let wire_path = sanitize_wire_path(relative_path)?;
        let path_bytes = wire_path.as_bytes();

        let src = source_path.to_path_buf();
        let (mut file, file_size) = tokio::task::spawn_blocking(move || -> Result<_> {
            let meta = std::fs::metadata(&src)
                .with_context(|| format!("Cannot access {}.", src.display()))?;
            ensure!(meta.is_file(), "{} is not a regular file.", src.display());
            let len = meta.len();
            ensure!(
                len <= MAX_FILE_TRANSFER_BYTES,
                "File exceeds the 2 GiB transfer limit."
            );
            let file = std::fs::File::open(&src)
                .with_context(|| format!("Cannot open {}.", src.display()))?;
            Ok((file, len))
        })
        .await??;

        let (mut send, mut recv) = self.connection.open_bi().await?;
        send.set_priority(-5)?;
        let mut header = Vec::with_capacity(11 + path_bytes.len());
        header.push(AUX_FILE);
        header.extend_from_slice(&(path_bytes.len() as u16).to_be_bytes());
        header.extend_from_slice(path_bytes);
        header.extend_from_slice(&file_size.to_be_bytes());
        send.write_all(&header).await?;

        on_progress(0, file_size);
        let mut sent = 0u64;
        let mut buf = vec![0u8; AUX_FILE_CHUNK_SIZE];
        while sent < file_size {
            let (returned_file, returned_buf, count) =
                tokio::task::spawn_blocking(move || -> Result<_> {
                    let count = file.read(&mut buf)?;
                    Ok((file, buf, count))
                })
                .await??;
            file = returned_file;
            buf = returned_buf;
            if count == 0 {
                break;
            }
            send.write_all(&buf[..count]).await?;
            sent += count as u64;
            on_progress(sent, file_size);
        }
        ensure!(sent == file_size, "Source file changed size while sending.");
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(ack[0] == 0, "Remote host rejected the file transfer.");
        Ok(sent)
    }

    pub async fn send_file_with_metadata<F>(
        &self,
        meta: FileTransferMetadata,
        relative_path: &str,
        source_path: &Path,
        mut on_progress: F,
    ) -> Result<u64>
    where
        F: FnMut(u64, u64),
    {
        meta.validate()?;
        let wire_path = sanitize_wire_path(relative_path)?;
        let path_bytes = wire_path.as_bytes();
        let max_bytes = meta.purpose.max_single_file_bytes();

        let src = source_path.to_path_buf();
        let (mut file, file_size) = tokio::task::spawn_blocking(move || -> Result<_> {
            let fs_meta = std::fs::metadata(&src)
                .with_context(|| format!("Cannot access {}.", src.display()))?;
            ensure!(
                fs_meta.is_file(),
                "{} is not a regular file.",
                src.display()
            );
            let len = fs_meta.len();
            ensure!(
                len <= max_bytes,
                "File exceeds the {max_bytes}-byte transfer limit."
            );
            let file = std::fs::File::open(&src)
                .with_context(|| format!("Cannot open {}.", src.display()))?;
            Ok((file, len))
        })
        .await??;

        let (mut send, mut recv) = self.connection.open_bi().await?;
        let priority = match meta.purpose {
            FileTransferPurpose::Clipboard => -3,
            FileTransferPurpose::Drop { .. } => -5,
        };
        send.set_priority(priority)?;

        let use_lz4_framing = self.peer_supports_aux_lz4();
        let mut header = Vec::with_capacity(36 + path_bytes.len());
        header.push(if use_lz4_framing {
            AUX_FILE_BATCH_LZ4
        } else {
            AUX_FILE_BATCH
        });
        let (purpose_tag, drop_point) = match meta.purpose {
            FileTransferPurpose::Drop { point: None } => (FILE_PURPOSE_DROP_NO_POINT, None),
            FileTransferPurpose::Drop { point: Some(pt) } => (FILE_PURPOSE_DROP_POINT, Some(pt)),
            FileTransferPurpose::Clipboard => (FILE_PURPOSE_CLIPBOARD, None),
        };
        header.push(purpose_tag);
        header.extend_from_slice(&meta.batch_id.to_be_bytes());
        header.extend_from_slice(&meta.batch_index.to_be_bytes());
        header.extend_from_slice(&meta.batch_total.to_be_bytes());
        if let Some((x, y)) = drop_point {
            header.extend_from_slice(&x.to_be_bytes());
            header.extend_from_slice(&y.to_be_bytes());
        }
        header.extend_from_slice(&(path_bytes.len() as u16).to_be_bytes());
        header.extend_from_slice(path_bytes);
        header.extend_from_slice(&file_size.to_be_bytes());
        send.write_all(&header).await?;

        on_progress(0, file_size);
        let mut sent = 0u64;
        let mut buf = vec![0u8; AUX_FILE_CHUNK_SIZE];
        if use_lz4_framing {
            let mut encoder = AdaptiveFileChunkEncoder::new(&wire_path);
            while sent < file_size {
                let (returned_file, returned_buf, returned_encoder, count, encoded) =
                    tokio::task::spawn_blocking(move || -> Result<_> {
                        let count = file.read(&mut buf)?;
                        let encoded = if count == 0 {
                            None
                        } else {
                            Some(encoder.encode_chunk(&buf[..count]))
                        };
                        Ok((file, buf, encoder, count, encoded))
                    })
                    .await??;
                file = returned_file;
                buf = returned_buf;
                encoder = returned_encoder;
                let Some(encoded) = encoded else {
                    break;
                };
                match encoded {
                    EncodedFileChunk::Raw { len } => {
                        let mut chunk_hdr = [0u8; 5];
                        chunk_hdr[0] = FILE_CHUNK_FLAG_RAW;
                        chunk_hdr[1..5].copy_from_slice(&(len as u32).to_be_bytes());
                        send.write_all(&chunk_hdr).await?;
                        send.write_all(&buf[..len]).await?;
                    }
                    EncodedFileChunk::Lz4 {
                        compressed,
                        uncompressed_len,
                    } => {
                        let mut chunk_hdr = [0u8; 9];
                        chunk_hdr[0] = FILE_CHUNK_FLAG_LZ4;
                        chunk_hdr[1..5].copy_from_slice(&(compressed.len() as u32).to_be_bytes());
                        chunk_hdr[5..9].copy_from_slice(&(uncompressed_len as u32).to_be_bytes());
                        send.write_all(&chunk_hdr).await?;
                        send.write_all(&compressed).await?;
                    }
                }
                sent += count as u64;
                on_progress(sent, file_size);
            }
        } else {
            while sent < file_size {
                let (returned_file, returned_buf, count) =
                    tokio::task::spawn_blocking(move || -> Result<_> {
                        let count = file.read(&mut buf)?;
                        Ok((file, buf, count))
                    })
                    .await??;
                file = returned_file;
                buf = returned_buf;
                if count == 0 {
                    break;
                }
                send.write_all(&buf[..count]).await?;
                sent += count as u64;
                on_progress(sent, file_size);
            }
        }
        ensure!(sent == file_size, "Source file changed size while sending.");
        send.finish()?;
        let mut ack = [0u8; 1];
        timeout(AUX_ACK_TIMEOUT, recv.read_exact(&mut ack)).await??;
        ensure!(ack[0] == 0, "Remote peer rejected the file batch item.");
        Ok(sent)
    }

    pub async fn send_file_batch<F>(
        &self,
        purpose: FileTransferPurpose,
        files: &[(String, PathBuf)],
        mut on_progress: F,
    ) -> Result<u64>
    where
        F: FnMut(usize, usize, u64, u64),
    {
        purpose.validate()?;
        ensure!(!files.is_empty(), "File transfer batch cannot be empty.");
        let max_count = purpose.max_batch_count();
        ensure!(
            files.len() <= max_count,
            "File batch count ({}) exceeds limit ({max_count}).",
            files.len()
        );
        let batch_total = u32::try_from(files.len()).context("File batch count exceeds u32.")?;

        let mut validated_paths = Vec::with_capacity(files.len());
        for (rel, src) in files {
            let _ = sanitize_wire_path(rel)?;
            validated_paths.push(src.clone());
        }
        let max_single = purpose.max_single_file_bytes();
        let max_total = purpose.max_batch_total_bytes();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut total_bytes = 0u64;
            for src in validated_paths {
                let meta = std::fs::metadata(&src)
                    .with_context(|| format!("Cannot access {}.", src.display()))?;
                ensure!(meta.is_file(), "{} is not a regular file.", src.display());
                let len = meta.len();
                ensure!(
                    len <= max_single,
                    "File {} exceeds the {max_single}-byte transfer limit.",
                    src.display()
                );
                total_bytes = total_bytes
                    .checked_add(len)
                    .context("File batch total size overflow.")?;
                if let Some(limit) = max_total {
                    ensure!(
                        total_bytes <= limit,
                        "File batch exceeds the {limit}-byte total transfer limit."
                    );
                }
            }
            Ok(())
        })
        .await??;

        let batch_id = next_file_batch_id();
        let total_files = files.len();
        let mut total_sent = 0u64;
        for (index, (rel, src)) in files.iter().enumerate() {
            let meta = FileTransferMetadata {
                purpose,
                batch_id,
                batch_index: index as u32,
                batch_total,
            };
            let sent = self
                .send_file_with_metadata(meta, rel, src, |file_sent, file_total| {
                    on_progress(index, total_files, file_sent, file_total);
                })
                .await?;
            total_sent = total_sent.saturating_add(sent);
        }
        Ok(total_sent)
    }
}

pub(super) async fn recv_optional_aux(
    rx: &mut Option<mpsc::Receiver<SessionAuxiliary>>,
) -> Option<SessionAuxiliary> {
    match rx.as_mut() {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn cursor_send_loop(
    connection: QuicConnection,
    mut cursor_rx: watch::Receiver<Option<CursorUpdate>>,
) -> Result<()> {
    let mut stream: Option<(QuicSendStream, QuicRecvStream)> = None;
    loop {
        if cursor_rx.changed().await.is_err() {
            break;
        }
        let Some(update) = cursor_rx.borrow_and_update().clone() else {
            continue;
        };
        let encoded = update.encode()?;
        let send = match stream.as_mut() {
            Some((send, _)) => send,
            None => {
                let (mut send, recv) = connection.open_bi().await?;
                send.set_priority(4)?;
                send.write_all(&[AUX_CURSOR]).await?;
                &mut stream.insert((send, recv)).0
            }
        };
        send.write_all(&encoded).await?;
    }
    if let Some((mut send, _)) = stream {
        let _ = send.finish();
    }
    Ok(())
}

pub(super) async fn static_frame_send_loop(
    connection: QuicConnection,
    mut static_rx: watch::Receiver<Option<StaticFrameBatch>>,
) -> Result<()> {
    let mut stream: Option<(QuicSendStream, QuicRecvStream)> = None;
    loop {
        if static_rx.changed().await.is_err() {
            break;
        }
        let Some(batch) = static_rx.borrow_and_update().clone() else {
            continue;
        };
        let encoded = match batch.encode() {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let len_bytes = match u32::try_from(encoded.len()) {
            Ok(len) => len.to_be_bytes(),
            Err(_) => continue,
        };
        let send = match stream.as_mut() {
            Some((send, _)) => send,
            None => {
                let Ok((mut send, recv)) = connection.open_bi().await else {
                    return Ok(());
                };
                let _ = send.set_priority(-1);
                if send.write_all(&[AUX_STATIC_FRAME]).await.is_err() {
                    return Ok(());
                }
                &mut stream.insert((send, recv)).0
            }
        };
        if send.write_all(&len_bytes).await.is_err() || send.write_all(&encoded).await.is_err() {
            return Ok(());
        }
    }
    if let Some((mut send, _)) = stream {
        let _ = send.finish();
    }
    Ok(())
}

async fn read_static_frame_batch(recv: &mut QuicRecvStream) -> Result<Option<StaticFrameBatch>> {
    let mut len_bytes = [0u8; 4];
    match recv.read_exact(&mut len_bytes).await {
        Ok(()) => {}
        Err(QuicReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(QuicReadExactError::ReadError(error)) if normal_read_close(&error) => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    }
    let len = usize::try_from(u32::from_be_bytes(len_bytes))?;
    ensure!(
        (1..=MAX_STATIC_FRAME_BYTES).contains(&len),
        "Incoming static frame batch length ({len}) out of range."
    );
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload).await?;
    StaticFrameBatch::decode(&payload).map(Some)
}

async fn read_cursor_update(recv: &mut QuicRecvStream) -> Result<Option<CursorUpdate>> {
    let mut header = [0u8; 2];
    match recv.read_exact(&mut header).await {
        Ok(()) => {}
        Err(QuicReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(QuicReadExactError::ReadError(error)) if normal_read_close(&error) => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    }
    let shape = CursorShape::try_from(header[0])?;
    let has_custom = match header[1] {
        0 => false,
        1 => true,
        other => bail!("Invalid custom cursor flag: {other}."),
    };
    if !has_custom {
        return Ok(Some(CursorUpdate::new(shape)));
    }
    let mut meta = [0u8; 8];
    recv.read_exact(&mut meta).await?;
    let width = u16::from_be_bytes([meta[0], meta[1]]);
    let height = u16::from_be_bytes([meta[2], meta[3]]);
    let hotspot_x = u16::from_be_bytes([meta[4], meta[5]]);
    let hotspot_y = u16::from_be_bytes([meta[6], meta[7]]);
    ensure!(
        (1..=MAX_CURSOR_DIMENSION).contains(&width) && (1..=MAX_CURSOR_DIMENSION).contains(&height),
        "Cursor image dimensions out of range."
    );
    let rgba_len = usize::from(width) * usize::from(height) * 4;
    let mut rgba = vec![0u8; rgba_len];
    recv.read_exact(&mut rgba).await?;
    let image = CursorImage::new(width, height, hotspot_x, hotspot_y, rgba)?;
    CursorUpdate::with_custom(shape, image).map(Some)
}

pub(super) async fn audio_send_loop(
    connection: QuicConnection,
    queue: Arc<AudioSendQueue>,
) -> Result<()> {
    let _guard = AudioQueueGuard(queue.clone());
    let mut stream: Option<(QuicSendStream, QuicRecvStream)> = None;
    loop {
        let Some(frame) = queue.pop() else {
            queue.notify.notified().await;
            continue;
        };
        let encoded = frame.encode()?;
        let send = match stream.as_mut() {
            Some((send, _)) => send,
            None => {
                let (mut send, recv) = connection.open_bi().await?;
                send.set_priority(5)?;
                send.write_all(&[AUX_AUDIO]).await?;
                &mut stream.insert((send, recv)).0
            }
        };
        send.write_all(&encoded).await?;
    }
}

async fn read_audio_frame(recv: &mut QuicRecvStream) -> Result<Option<AudioFrame>> {
    let mut header = [0u8; 8];
    match recv.read_exact(&mut header).await {
        Ok(()) => {}
        Err(QuicReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(QuicReadExactError::ReadError(error)) if normal_read_close(&error) => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    }
    let sample_rate = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let channels = header[4];
    let _reserved = header[5];
    let sample_count = usize::from(u16::from_be_bytes([header[6], header[7]]));
    validate_audio_params(sample_rate, channels, sample_count)?;
    let mut raw = vec![0u8; sample_count * 2];
    recv.read_exact(&mut raw).await?;
    let pcm = raw
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    Ok(Some(AudioFrame {
        sample_rate,
        channels,
        pcm,
    }))
}

pub(super) async fn mic_send_loop(
    connection: QuicConnection,
    queue: Arc<MicFrameQueue>,
) -> Result<()> {
    let _guard = MicQueueGuard(queue.clone());
    let mut stream: Option<(QuicSendStream, QuicRecvStream)> = None;
    loop {
        let frame = loop {
            let notified = queue.notify.notified();
            if let Some(frame) = queue.pop() {
                break frame;
            }
            if queue.is_closed() {
                if let Some((mut send, _)) = stream.take() {
                    let _ = send.finish();
                }
                return Ok(());
            }
            notified.await;
        };
        let encoded = frame.encode()?;
        let send = match stream.as_mut() {
            Some((send, _)) => send,
            None => {
                let (mut send, recv) = connection.open_bi().await?;
                send.set_priority(5)?;
                send.write_all(&[AUX_MIC_AUDIO]).await?;
                &mut stream.insert((send, recv)).0
            }
        };
        send.write_all(&encoded).await?;
    }
}

async fn read_mic_frame(recv: &mut QuicRecvStream) -> Result<Option<MicFrame>> {
    let mut header = [0u8; MIC_FRAME_HEADER_BYTES];
    match recv.read_exact(&mut header).await {
        Ok(()) => {}
        Err(QuicReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(QuicReadExactError::ReadError(error)) if normal_read_close(&error) => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    }
    let sequence = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let timestamp_ms = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    let sample_rate = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let channels = header[12];
    let _flags = header[13];
    let sample_count = usize::from(u16::from_be_bytes([header[14], header[15]]));
    validate_audio_params(sample_rate, channels, sample_count)?;
    let mut raw = vec![0u8; sample_count * 2];
    recv.read_exact(&mut raw).await?;
    let pcm = raw
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    Ok(Some(MicFrame {
        sequence,
        timestamp_ms,
        sample_rate,
        channels,
        pcm,
    }))
}

async fn stream_incoming_file_to_disk(
    recv: &mut QuicRecvStream,
    root: PathBuf,
    rel_path: PathBuf,
    file_size: u64,
) -> Result<PathBuf> {
    let (dest_path, mut file) =
        tokio::task::spawn_blocking(move || create_safe_destination(&root, &rel_path)).await??;

    let stream_result: Result<()> = async {
        let mut written = 0u64;
        let mut buf = vec![0u8; AUX_FILE_CHUNK_SIZE];
        while let Some(n) = recv.read(&mut buf).await? {
            ensure!(
                written.saturating_add(n as u64) <= file_size,
                "Received more bytes than declared."
            );
            let (returned_file, returned_buf) =
                tokio::task::spawn_blocking(move || -> Result<_> {
                    file.write_all(&buf[..n])?;
                    Ok((file, buf))
                })
                .await??;
            file = returned_file;
            buf = returned_buf;
            written += n as u64;
        }
        ensure!(written == file_size, "Truncated file transfer.");
        tokio::task::spawn_blocking(move || file.flush()).await??;
        Ok(())
    }
    .await;

    if let Err(error) = stream_result {
        let cleanup = dest_path.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(cleanup)).await;
        Err(error)
    } else {
        Ok(dest_path)
    }
}

async fn stream_incoming_lz4_file_to_disk(
    recv: &mut QuicRecvStream,
    root: PathBuf,
    rel_path: PathBuf,
    file_size: u64,
) -> Result<PathBuf> {
    let (dest_path, mut file) =
        tokio::task::spawn_blocking(move || create_safe_destination(&root, &rel_path)).await??;

    let stream_result: Result<()> = async {
        let mut written = 0u64;
        let mut wire_buf = vec![0u8; AUX_FILE_CHUNK_SIZE];
        while written < file_size {
            let mut chunk_hdr = [0u8; 5];
            recv.read_exact(&mut chunk_hdr).await?;
            let flags = chunk_hdr[0];
            let wire_len = usize::try_from(u32::from_be_bytes([
                chunk_hdr[1],
                chunk_hdr[2],
                chunk_hdr[3],
                chunk_hdr[4],
            ]))?;
            match flags {
                FILE_CHUNK_FLAG_RAW => {
                    ensure!(
                        (1..=AUX_FILE_CHUNK_SIZE).contains(&wire_len),
                        "Incoming raw file chunk length ({wire_len}) out of range."
                    );
                    ensure!(
                        written.saturating_add(wire_len as u64) <= file_size,
                        "Received more bytes than declared."
                    );
                    recv.read_exact(&mut wire_buf[..wire_len]).await?;
                    let (returned_file, returned_buf) =
                        tokio::task::spawn_blocking(move || -> Result<_> {
                            file.write_all(&wire_buf[..wire_len])?;
                            Ok((file, wire_buf))
                        })
                        .await??;
                    file = returned_file;
                    wire_buf = returned_buf;
                    written += wire_len as u64;
                }
                FILE_CHUNK_FLAG_LZ4 => {
                    let mut uncompressed_bytes = [0u8; 4];
                    recv.read_exact(&mut uncompressed_bytes).await?;
                    let uncompressed_len =
                        usize::try_from(u32::from_be_bytes(uncompressed_bytes))?;
                    // Strict zip-bomb guard BEFORE allocating or calling decompress.
                    ensure!(
                        (1..=AUX_FILE_CHUNK_SIZE).contains(&uncompressed_len),
                        "Incoming LZ4 file chunk uncompressed length ({uncompressed_len}) exceeds limit ({AUX_FILE_CHUNK_SIZE})."
                    );
                    ensure!(
                        (1..=AUX_FILE_CHUNK_SIZE).contains(&wire_len),
                        "Incoming LZ4 file chunk wire length ({wire_len}) out of range."
                    );
                    ensure!(
                        written.saturating_add(uncompressed_len as u64) <= file_size,
                        "Incoming LZ4 file chunk exceeds declared file size."
                    );
                    recv.read_exact(&mut wire_buf[..wire_len]).await?;
                    let (returned_file, returned_buf) =
                        tokio::task::spawn_blocking(move || -> Result<_> {
                            let decompressed =
                                lz4_flex::block::decompress(&wire_buf[..wire_len], uncompressed_len)
                                    .map_err(|err| {
                                        anyhow::anyhow!("Failed to decompress LZ4 file chunk: {err}")
                                    })?;
                            ensure!(
                                decompressed.len() == uncompressed_len,
                                "LZ4 file chunk decompressed size ({}) does not match declared length ({uncompressed_len}).",
                                decompressed.len()
                            );
                            file.write_all(&decompressed)?;
                            Ok((file, wire_buf))
                        })
                        .await??;
                    file = returned_file;
                    wire_buf = returned_buf;
                    written += uncompressed_len as u64;
                }
                other => bail!("Unsupported LZ4 file chunk flag: {other}."),
            }
        }
        let mut trailing = [0u8; 1];
        ensure!(
            recv.read(&mut trailing).await?.is_none(),
            "Trailing bytes after completed LZ4 file transfer."
        );
        tokio::task::spawn_blocking(move || file.flush()).await??;
        Ok(())
    }
    .await;

    if let Err(error) = stream_result {
        let cleanup = dest_path.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(cleanup)).await;
        Err(error)
    } else {
        Ok(dest_path)
    }
}

async fn read_relative_path_and_size(recv: &mut QuicRecvStream) -> Result<(String, PathBuf, u64)> {
    let mut path_len_bytes = [0u8; 2];
    recv.read_exact(&mut path_len_bytes).await?;
    let path_len = usize::from(u16::from_be_bytes(path_len_bytes));
    ensure!(
        (1..=MAX_RELATIVE_PATH_BYTES).contains(&path_len),
        "Invalid incoming file path length."
    );
    let mut path_bytes = vec![0u8; path_len];
    recv.read_exact(&mut path_bytes).await?;
    let raw_path = String::from_utf8(path_bytes).context("Invalid UTF-8 relative path.")?;
    let rel_path = sanitize_relative_path(&raw_path)?;
    let mut size_bytes = [0u8; 8];
    recv.read_exact(&mut size_bytes).await?;
    let file_size = u64::from_be_bytes(size_bytes);
    Ok((raw_path, rel_path, file_size))
}

async fn write_ui_tree_response(
    send: &mut QuicSendStream,
    status: u8,
    payload: &[u8],
) -> Result<()> {
    let mut header = [0u8; 5];
    header[0] = status;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    send.write_all(&header).await?;
    if !payload.is_empty() {
        send.write_all(payload).await?;
    }
    send.finish()?;
    Ok(())
}

async fn write_ui_tree_error(send: &mut QuicSendStream, message: &str) {
    let mut bytes = message.as_bytes();
    if bytes.len() > MAX_UI_TREE_ERROR_BYTES {
        let mut end = MAX_UI_TREE_ERROR_BYTES;
        while end > 0 && !message.is_char_boundary(end) {
            end -= 1;
        }
        bytes = &bytes[..end];
    }
    let _ = write_ui_tree_response(send, 1, bytes).await;
}

async fn handle_ui_tree_stream(
    mut send: QuicSendStream,
    mut recv: QuicRecvStream,
    ui_tree_handler: Option<UiTreeHandler>,
    ui_tree_semaphore: Arc<Semaphore>,
) -> Result<()> {
    let req_result: Result<UiTreeRequest> = timeout(AUX_UI_TREE_TIMEOUT, async {
        let mut len_bytes = [0u8; 4];
        recv.read_exact(&mut len_bytes).await?;
        let len = u32::from_be_bytes(len_bytes) as usize;
        ensure!(
            (1..=MAX_UI_TREE_REQUEST_BYTES).contains(&len),
            "UI tree request length ({len}) out of range."
        );
        let mut payload = vec![0u8; len];
        recv.read_exact(&mut payload).await?;
        UiTreeRequest::decode_json(&payload)
    })
    .await
    .context("Timed out reading UI tree request.")?;

    let req = match req_result {
        Ok(req) => req,
        Err(err) => {
            write_ui_tree_error(&mut send, &format!("Invalid UI tree request: {err}")).await;
            return Err(err);
        }
    };

    let Some(handler) = ui_tree_handler else {
        write_ui_tree_error(
            &mut send,
            "UI tree inspection is not supported on this host.",
        )
        .await;
        bail!("UI tree inspection is not supported on this host.");
    };

    let _permit = match timeout(AUX_UI_TREE_COLLECT_TIMEOUT, ui_tree_semaphore.acquire()).await {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => {
            write_ui_tree_error(&mut send, "UI tree handler shutting down.").await;
            bail!("UI tree semaphore closed.");
        }
        Err(_) => {
            write_ui_tree_error(&mut send, "Host UI tree collector busy.").await;
            bail!("Host UI tree collector busy.");
        }
    };

    let max_nodes = req.max_nodes;
    let snapshot = match timeout(AUX_UI_TREE_COLLECT_TIMEOUT, handler(req)).await {
        Ok(Ok(mut snap)) => {
            snap.sanitize(max_nodes);
            snap
        }
        Ok(Err(err)) => {
            write_ui_tree_error(&mut send, &format!("UI tree collection failed: {err}")).await;
            return Err(err);
        }
        Err(_) => {
            write_ui_tree_error(&mut send, "Host UI tree collection timed out.").await;
            bail!("Host UI tree collection timed out.");
        }
    };

    let encoded = match snapshot.encode_json() {
        Ok(bytes) => bytes,
        Err(err) => {
            write_ui_tree_error(
                &mut send,
                &format!("Failed to encode UI tree snapshot: {err}"),
            )
            .await;
            return Err(err);
        }
    };
    timeout(
        AUX_UI_TREE_TIMEOUT,
        write_ui_tree_response(&mut send, 0, &encoded),
    )
    .await
    .context("Timed out writing UI tree response.")??;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn accept_aux_loop(
    connection: QuicConnection,
    allow_incoming: bool,
    allow_cursor: bool,
    file_config: AuxFileConfig,
    tx: mpsc::Sender<SessionAuxiliary>,
    audio_tx: Option<mpsc::Sender<AudioFrame>>,
    mic_tx: Option<Arc<MicFrameQueue>>,
    ui_tree_handler: Option<UiTreeHandler>,
    agent_stream_handler: Option<AgentStreamHandler>,
    peer_aux_caps: Arc<AtomicU64>,
) -> Result<()> {
    let _mic_guard = mic_tx.clone().map(MicQueueGuard);
    let batch_tracker = Arc::new(StdMutex::new(FileBatchTracker::default()));
    let ui_tree_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_UI_TREE_QUERIES));
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            stream = connection.accept_bi() => match stream {
                Ok((send, recv)) => {
                    let tx = tx.clone();
                    let audio_tx = audio_tx.clone();
                    let mic_tx = mic_tx.clone();
                    let file_config = file_config.clone();
                    let batch_tracker = batch_tracker.clone();
                    let ui_tree_handler = ui_tree_handler.clone();
                    let ui_tree_semaphore = ui_tree_semaphore.clone();
                    let agent_stream_handler = agent_stream_handler.clone();
                    let peer_aux_caps = peer_aux_caps.clone();
                    tasks.spawn(async move {
                        let _ = handle_aux_stream(
                            send,
                            recv,
                            allow_incoming,
                            allow_cursor,
                            file_config,
                            batch_tracker,
                            tx,
                            audio_tx,
                            mic_tx,
                            ui_tree_handler,
                            ui_tree_semaphore,
                            agent_stream_handler,
                            peer_aux_caps,
                        )
                        .await;
                    });
                }
                Err(error) if normal_close(&error) => return Ok(()),
                Err(_) => return Ok(()),
            },
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_aux_stream(
    mut send: QuicSendStream,
    mut recv: QuicRecvStream,
    allow_incoming: bool,
    allow_cursor: bool,
    file_config: AuxFileConfig,
    batch_tracker: Arc<StdMutex<FileBatchTracker>>,
    tx: mpsc::Sender<SessionAuxiliary>,
    audio_tx: Option<mpsc::Sender<AudioFrame>>,
    mic_tx: Option<Arc<MicFrameQueue>>,
    ui_tree_handler: Option<UiTreeHandler>,
    ui_tree_semaphore: Arc<Semaphore>,
    agent_stream_handler: Option<AgentStreamHandler>,
    peer_aux_caps: Arc<AtomicU64>,
) -> Result<()> {
    let mut kind = [0u8; 1];
    recv.read_exact(&mut kind).await?;
    if kind[0] == AUX_UI_TREE {
        return handle_ui_tree_stream(send, recv, ui_tree_handler, ui_tree_semaphore).await;
    }
    if kind[0] == AUX_AGENT {
        if !allow_incoming {
            let _ = send.write_all(&[1u8]).await;
            let _ = send.finish();
            bail!("Agent streams are disabled for view-only sessions.");
        }
        let Some(handler) = agent_stream_handler else {
            let _ = send.write_all(&[1u8]).await;
            let _ = send.finish();
            bail!("Agent streams are not supported on this host.");
        };
        send.write_all(&[0u8]).await?;
        return handler(AgentQuicSend(send), AgentQuicRecv(recv)).await;
    }
    if kind[0] == AUX_CURSOR {
        if !allow_cursor {
            let _ = send.write_all(&[1u8]).await;
            let _ = send.finish();
            bail!("Incoming cursor updates are viewer-only.");
        }
        while let Some(update) = read_cursor_update(&mut recv).await? {
            tx.send(SessionAuxiliary::Cursor(update))
                .await
                .context("Auxiliary receiver closed.")?;
        }
        let _ = send.finish();
        return Ok(());
    }
    if kind[0] == AUX_STATIC_FRAME {
        if !allow_cursor {
            let _ = send.write_all(&[1u8]).await;
            let _ = send.finish();
            bail!("Incoming static frames are viewer-only.");
        }
        while let Some(batch) = read_static_frame_batch(&mut recv).await? {
            tx.send(SessionAuxiliary::StaticFrame(batch))
                .await
                .context("Auxiliary receiver closed.")?;
        }
        let _ = send.finish();
        return Ok(());
    }
    if kind[0] == AUX_AUDIO {
        let Some(audio_tx) = audio_tx else {
            let _ = send.write_all(&[1u8]).await;
            let _ = send.finish();
            bail!("Incoming audio streams are viewer-only.");
        };
        while let Some(frame) = read_audio_frame(&mut recv).await? {
            let _ = audio_tx.try_send(frame);
        }
        let _ = send.finish();
        return Ok(());
    }
    if kind[0] == AUX_MIC_AUDIO {
        let Some(mic_tx) = (if allow_incoming { mic_tx } else { None }) else {
            let _ = send.write_all(&[1u8]).await;
            let _ = send.finish();
            bail!("Incoming microphone audio streams are disabled.");
        };
        while let Some(frame) = read_mic_frame(&mut recv).await? {
            let _ = mic_tx.push(frame);
        }
        let _ = send.finish();
        return Ok(());
    }
    let outcome: Result<()> = match kind[0] {
        AUX_CAPABILITIES => {
            async {
                let mut caps_bytes = [0u8; 8];
                recv.read_exact(&mut caps_bytes).await?;
                let advertised = u64::from_be_bytes(caps_bytes) & LOCAL_AUX_CAPABILITIES;
                peer_aux_caps.store(advertised, Ordering::Release);
                Ok(())
            }
            .await
        }
        AUX_CLIPBOARD => {
            if !allow_incoming {
                Err(anyhow::anyhow!("Incoming clipboard disabled."))
            } else {
                let mut meta = [0u8; 5];
                recv.read_exact(&mut meta).await?;
                let variant = meta[0];
                let len = u32::from_be_bytes([meta[1], meta[2], meta[3], meta[4]]) as usize;
                let data = if variant == 0 {
                    ensure!(
                        len <= MAX_CLIPBOARD_TEXT_BYTES,
                        "Clipboard text exceeds limit."
                    );
                    let mut bytes = vec![0u8; len];
                    recv.read_exact(&mut bytes).await?;
                    ClipboardData::Text(
                        String::from_utf8(bytes).context("Invalid UTF-8 clipboard text.")?,
                    )
                } else {
                    let format = ClipboardImageFormat::from_byte(variant)
                        .context("Unsupported clipboard image format.")?;
                    ensure!(
                        len <= MAX_CLIPBOARD_IMAGE_BYTES,
                        "Clipboard image exceeds limit."
                    );
                    let mut bytes = vec![0u8; len];
                    recv.read_exact(&mut bytes).await?;
                    ClipboardData::Image { format, bytes }
                };
                tx.send(SessionAuxiliary::Clipboard(data))
                    .await
                    .context("Auxiliary receiver closed.")?;
                Ok(())
            }
        }
        AUX_CLIPBOARD_LZ4 => {
            async {
                ensure!(allow_incoming, "Incoming clipboard disabled.");
                let mut meta = [0u8; 9];
                recv.read_exact(&mut meta).await?;
                let variant = meta[0];
                ensure!(variant == 0, "Unsupported LZ4 clipboard variant: {variant}.");
                let wire_len =
                    usize::try_from(u32::from_be_bytes([meta[1], meta[2], meta[3], meta[4]]))?;
                let uncompressed_len =
                    usize::try_from(u32::from_be_bytes([meta[5], meta[6], meta[7], meta[8]]))?;
                // Strict zip-bomb guard BEFORE allocating or decompressing.
                ensure!(
                    (1..=MAX_CLIPBOARD_TEXT_BYTES).contains(&uncompressed_len),
                    "Compressed clipboard text length ({uncompressed_len}) out of allowed range."
                );
                ensure!(
                    (1..=MAX_CLIPBOARD_TEXT_BYTES).contains(&wire_len),
                    "Compressed clipboard wire length ({wire_len}) out of allowed range."
                );
                let mut compressed = vec![0u8; wire_len];
                recv.read_exact(&mut compressed).await?;
                let bytes = lz4_flex::block::decompress(&compressed, uncompressed_len)
                    .map_err(|err| {
                        anyhow::anyhow!("Failed to decompress LZ4 clipboard text: {err}")
                    })?;
                ensure!(
                    bytes.len() == uncompressed_len,
                    "LZ4 clipboard decompressed length ({}) does not match declared length ({uncompressed_len}).",
                    bytes.len()
                );
                let text = String::from_utf8(bytes).context("Invalid UTF-8 clipboard text.")?;
                tx.send(SessionAuxiliary::Clipboard(ClipboardData::Text(text)))
                    .await
                    .context("Auxiliary receiver closed.")?;
                Ok(())
            }
            .await
        }
        AUX_FILE => {
            async {
                ensure!(allow_incoming, "Incoming files disabled.");
                let root = file_config
                    .receive_dir
                    .context("No destination folder configured.")?;
                let (raw_path, rel_path, file_size) =
                    read_relative_path_and_size(&mut recv).await?;
                ensure!(
                    file_size <= MAX_FILE_TRANSFER_BYTES,
                    "Incoming file exceeds size limit."
                );
                let dest_path =
                    stream_incoming_file_to_disk(&mut recv, root, rel_path, file_size).await?;
                tx.send(SessionAuxiliary::FileReceived(ReceivedFile {
                    relative_path: raw_path,
                    saved_path: dest_path,
                    bytes: file_size,
                }))
                .await
                .context("Auxiliary receiver closed.")?;
                Ok(())
            }
            .await
        }
        AUX_FILE_BATCH | AUX_FILE_BATCH_LZ4 => {
            let is_lz4 = kind[0] == AUX_FILE_BATCH_LZ4;
            async move {
                ensure!(allow_incoming, "Incoming file batches disabled.");
                let mut fixed = [0u8; 17];
                recv.read_exact(&mut fixed).await?;
                let purpose_tag = fixed[0];
                let batch_id = u64::from_be_bytes(fixed[1..9].try_into()?);
                let batch_index = u32::from_be_bytes(fixed[9..13].try_into()?);
                let batch_total = u32::from_be_bytes(fixed[13..17].try_into()?);
                let purpose = match purpose_tag {
                    FILE_PURPOSE_DROP_NO_POINT => FileTransferPurpose::Drop { point: None },
                    FILE_PURPOSE_DROP_POINT => {
                        let mut coords = [0u8; 8];
                        recv.read_exact(&mut coords).await?;
                        let x = f32::from_be_bytes(coords[0..4].try_into()?);
                        let y = f32::from_be_bytes(coords[4..8].try_into()?);
                        FileTransferPurpose::Drop {
                            point: Some((x, y)),
                        }
                    }
                    FILE_PURPOSE_CLIPBOARD => FileTransferPurpose::Clipboard,
                    other => bail!("Invalid file transfer purpose: {other}."),
                };
                match purpose {
                    FileTransferPurpose::Drop { .. } => {
                        ensure!(
                            file_config.allow_drop_batch,
                            "Incoming file drops are disabled on this peer."
                        );
                    }
                    FileTransferPurpose::Clipboard => {
                        ensure!(
                            file_config.allow_clipboard_batch,
                            "Incoming clipboard files are disabled on this peer."
                        );
                    }
                }
                let meta = FileTransferMetadata {
                    purpose,
                    batch_id,
                    batch_index,
                    batch_total,
                };
                meta.validate()?;
                let staging_root = file_config
                    .staging_dir
                    .as_ref()
                    .map(|dir| dir.lock().unwrap_or_else(|e| e.into_inner()).clone())
                    .context("No destination folder configured.")?;
                let (raw_path, rel_path, file_size) =
                    read_relative_path_and_size(&mut recv).await?;
                let batch_dir = batch_tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .reserve_slot(meta, file_size, &staging_root)?;

                let write_result = if is_lz4 {
                    stream_incoming_lz4_file_to_disk(&mut recv, batch_dir, rel_path, file_size)
                        .await
                } else {
                    stream_incoming_file_to_disk(&mut recv, batch_dir, rel_path, file_size).await
                };
                let dest_path = match write_result {
                    Ok(path) => path,
                    Err(error) => {
                        batch_tracker
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .abort_slot(meta.batch_id, meta.batch_index, file_size);
                        return Err(error);
                    }
                };

                let received = ReceivedFile {
                    relative_path: raw_path,
                    saved_path: dest_path,
                    bytes: file_size,
                };
                let completed_batch = batch_tracker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .complete_slot(meta.batch_id, meta.batch_index, received)?;
                if let Some(batch) = completed_batch {
                    tx.send(SessionAuxiliary::FileBatchReceived(batch))
                        .await
                        .context("Auxiliary receiver closed.")?;
                }
                Ok(())
            }
            .await
        }
        AUX_CURSOR_MODE => {
            if !allow_incoming {
                Err(anyhow::anyhow!("Incoming cursor mode updates disabled."))
            } else {
                let mut flag = [0u8; 1];
                recv.read_exact(&mut flag).await?;
                ensure!(flag[0] <= 1, "Invalid host cursor mode flag: {}.", flag[0]);
                tx.send(SessionAuxiliary::HostCursorEmbedded(flag[0] == 1))
                    .await
                    .context("Auxiliary receiver closed.")?;
                Ok(())
            }
        }
        AUX_CONTROL => {
            let mut len_bytes = [0u8; 4];
            recv.read_exact(&mut len_bytes).await?;
            let len = u32::from_be_bytes(len_bytes) as usize;
            ensure!(
                (1..=MAX_CONTROL_JSON_BYTES).contains(&len),
                "Control message length out of range."
            );
            let mut payload = vec![0u8; len];
            recv.read_exact(&mut payload).await?;
            let control = Control::decode_json(&payload)?;
            if !allow_incoming && matches!(control, Control::SwitchDisplay { .. }) {
                Err(anyhow::anyhow!(
                    "Display switching is disabled for view-only sessions."
                ))
            } else {
                tx.send(SessionAuxiliary::Control(control))
                    .await
                    .context("Auxiliary receiver closed.")?;
                Ok(())
            }
        }
        AUX_MIC_STATE => {
            if !allow_incoming || mic_tx.is_none() {
                Err(anyhow::anyhow!(
                    "Incoming microphone state updates disabled."
                ))
            } else {
                let mut flag = [0u8; 1];
                recv.read_exact(&mut flag).await?;
                ensure!(flag[0] <= 1, "Invalid microphone state flag: {}.", flag[0]);
                let enabled = flag[0] == 1;
                if !enabled && let Some(queue) = &mic_tx {
                    queue.clear();
                }
                tx.send(SessionAuxiliary::MicState(enabled))
                    .await
                    .context("Auxiliary receiver closed.")?;
                Ok(())
            }
        }
        AUX_COHERENCE => {
            async {
                let mut sub = [0u8; 5];
                recv.read_exact(&mut sub).await?;
                let dir = sub[0];
                let len = u32::from_be_bytes([sub[1], sub[2], sub[3], sub[4]]) as usize;
                ensure!(
                    (1..=MAX_COHERENCE_MSG_BYTES).contains(&len),
                    "Coherence message length ({len}) out of range."
                );
                let mut payload = vec![0u8; len];
                recv.read_exact(&mut payload).await?;
                match dir {
                    COHERENCE_DIR_VIEWER_CMD => {
                        ensure!(!allow_cursor, "Coherence viewer commands are host-only.");
                        let cmd = CoherenceViewerCommand::decode_json(&payload)?;
                        if !allow_incoming && cmd.is_mutating() {
                            bail!(
                                "Mutating coherence commands are disabled for view-only sessions."
                            );
                        }
                        tx.send(SessionAuxiliary::CoherenceCommand(cmd))
                            .await
                            .context("Auxiliary receiver closed.")?;
                        Ok(())
                    }
                    COHERENCE_DIR_HOST_EVENT => {
                        ensure!(allow_cursor, "Coherence host events are viewer-only.");
                        let event = CoherenceHostEvent::decode_json(&payload)?;
                        tx.send(SessionAuxiliary::CoherenceEvent(event))
                            .await
                            .context("Auxiliary receiver closed.")?;
                        Ok(())
                    }
                    other => bail!("Invalid coherence message direction: {other}."),
                }
            }
            .await
        }
        AUX_KVM => {
            let mut len_bytes = [0u8; 4];
            recv.read_exact(&mut len_bytes).await?;
            let len = u32::from_be_bytes(len_bytes) as usize;
            ensure!(
                (1..=MAX_KVM_MSG_BYTES).contains(&len),
                "KVM control message length ({len}) out of range."
            );
            let mut payload = vec![0u8; len];
            recv.read_exact(&mut payload).await?;
            let message = KvmControlMessage::decode_json(&payload)?;
            if !allow_incoming && message.is_mutating() {
                Err(anyhow::anyhow!(
                    "KVM and Sidecar control is disabled for view-only sessions."
                ))
            } else {
                tx.send(SessionAuxiliary::Kvm(message))
                    .await
                    .context("Auxiliary receiver closed.")?;
                Ok(())
            }
        }
        _ => Err(anyhow::anyhow!("Unknown auxiliary stream type.")),
    };

    let ack = if outcome.is_ok() { [0u8] } else { [1u8] };
    let _ = send.write_all(&ack).await;
    let _ = send.finish();
    outcome
}
