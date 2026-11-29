use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use tokio::sync::Notify;

pub(super) const MAX_RELATIVE_PATH_BYTES: usize = 1024;
pub(super) const HOST_AUDIO_QUEUE_CAPACITY: usize = 4;
pub(super) const VIEWER_AUDIO_CHANNEL_CAPACITY: usize = 8;
pub(super) const VIEWER_MIC_QUEUE_CAPACITY: usize = 4;
pub(super) const HOST_MIC_QUEUE_CAPACITY: usize = 6;
pub(super) const MAX_PENDING_FILE_BATCHES: usize = 16;
pub(super) const PENDING_FILE_BATCH_TTL: Duration = Duration::from_secs(300);

pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_CLIPBOARD_FILES_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_CLIPBOARD_FILES_COUNT: usize = 100;
pub const MAX_DROP_FILES_COUNT: usize = 10_000;
pub const MAX_FILE_TRANSFER_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_CURSOR_DIMENSION: u16 = 128;
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u8 = 2;
pub const MAX_AUDIO_SAMPLES: usize = 9_600;
pub const MIC_SAMPLE_RATE: u32 = AUDIO_SAMPLE_RATE;
pub const MIC_CHANNELS: u8 = 1;
pub const MAX_MIC_SAMPLES: usize = MAX_AUDIO_SAMPLES;
pub const MIC_FRAME_HEADER_BYTES: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ClipboardImageFormat {
    Png = 1,
    Jpeg = 2,
    Gif = 3,
    Webp = 4,
    Bmp = 5,
    Svg = 6,
    Tiff = 7,
}

impl ClipboardImageFormat {
    pub(super) fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Png),
            2 => Some(Self::Jpeg),
            3 => Some(Self::Gif),
            4 => Some(Self::Webp),
            5 => Some(Self::Bmp),
            6 => Some(Self::Svg),
            7 => Some(Self::Tiff),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClipboardData {
    Text(String),
    Image {
        format: ClipboardImageFormat,
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceivedFile {
    pub relative_path: String,
    pub saved_path: PathBuf,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileTransferPurpose {
    Drop { point: Option<(f32, f32)> },
    Clipboard,
}

impl FileTransferPurpose {
    pub fn validate(&self) -> Result<()> {
        if let Self::Drop {
            point: Some((x, y)),
        } = *self
        {
            ensure!(
                x.is_finite()
                    && y.is_finite()
                    && (0.0..=1.0).contains(&x)
                    && (0.0..=1.0).contains(&y),
                "Drop coordinates ({x}, {y}) must be finite and within 0.0..=1.0."
            );
        }
        Ok(())
    }

    pub(super) fn staging_subdir(&self) -> &'static str {
        match self {
            Self::Drop { .. } => "drop",
            Self::Clipboard => "clipboard",
        }
    }

    pub(super) fn max_batch_count(&self) -> usize {
        match self {
            Self::Drop { .. } => MAX_DROP_FILES_COUNT,
            Self::Clipboard => MAX_CLIPBOARD_FILES_COUNT,
        }
    }

    pub(super) fn max_single_file_bytes(&self) -> u64 {
        match self {
            Self::Drop { .. } => MAX_FILE_TRANSFER_BYTES,
            Self::Clipboard => MAX_CLIPBOARD_FILES_TOTAL_BYTES,
        }
    }

    pub(super) fn max_batch_total_bytes(&self) -> Option<u64> {
        match self {
            Self::Drop { .. } => None,
            Self::Clipboard => Some(MAX_CLIPBOARD_FILES_TOTAL_BYTES),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FileTransferMetadata {
    pub purpose: FileTransferPurpose,
    pub batch_id: u64,
    pub batch_index: u32,
    pub batch_total: u32,
}

impl FileTransferMetadata {
    pub fn validate(&self) -> Result<()> {
        self.purpose.validate()?;
        ensure!(
            self.batch_total >= 1,
            "File batch total count must be at least 1."
        );
        let max_count = self.purpose.max_batch_count();
        ensure!(
            usize::try_from(self.batch_total).is_ok_and(|total| total <= max_count),
            "File batch count ({}) exceeds limit ({max_count}).",
            self.batch_total
        );
        ensure!(
            self.batch_index < self.batch_total,
            "File batch index ({}) out of range for total ({}).",
            self.batch_index,
            self.batch_total
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReceivedFileBatch {
    pub purpose: FileTransferPurpose,
    pub batch_id: u64,
    pub staging_dir: PathBuf,
    pub files: Vec<ReceivedFile>,
    pub paths: Vec<PathBuf>,
    pub total_bytes: u64,
}

impl ReceivedFileBatch {
    /// Returns deduplicated top-level paths inside `staging_dir` in batch order.
    /// Flat files resolve to their own `saved_path`; nested folder entries resolve to their
    /// top-level folder inside `staging_dir` so OS clipboard/drop delivery preserves directories.
    pub fn top_level_paths(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(self.paths.len());
        for path in &self.paths {
            let entry = path
                .strip_prefix(&self.staging_dir)
                .ok()
                .and_then(|rel| rel.components().next())
                .and_then(|comp| match comp {
                    Component::Normal(name) => Some(self.staging_dir.join(name)),
                    _ => None,
                })
                .unwrap_or_else(|| path.clone());
            if seen.insert(entry.clone()) {
                out.push(entry);
            }
        }
        out
    }
}

pub fn default_file_staging_dir() -> PathBuf {
    std::env::temp_dir().join("remoters-staging")
}

pub fn next_file_batch_id() -> u64 {
    static NEXT_BATCH_ID: std::sync::OnceLock<AtomicU64> = std::sync::OnceLock::new();
    let counter = NEXT_BATCH_ID.get_or_init(|| {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| (d.as_micros() as u64).wrapping_shl(16))
            .unwrap_or(1u64 << 16)
            .max(1);
        AtomicU64::new(seed)
    });
    counter.fetch_add(1, Ordering::Relaxed)
}

struct PendingFileBatch {
    purpose: FileTransferPurpose,
    batch_total: u32,
    staging_dir: PathBuf,
    in_flight: HashSet<u32>,
    completed: BTreeMap<u32, ReceivedFile>,
    reserved_bytes: u64,
    last_activity: Instant,
}

#[derive(Default)]
pub(super) struct FileBatchTracker {
    pending: HashMap<u64, PendingFileBatch>,
}

impl FileBatchTracker {
    fn evict_stale(&mut self, now: Instant) {
        let stale: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, batch)| {
                batch.in_flight.is_empty()
                    && now.saturating_duration_since(batch.last_activity) >= PENDING_FILE_BATCH_TTL
            })
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            if let Some(batch) = self.pending.remove(&id) {
                let _ = std::fs::remove_dir_all(&batch.staging_dir);
            }
        }
    }

    pub(super) fn reserve_slot(
        &mut self,
        meta: FileTransferMetadata,
        file_size: u64,
        staging_root: &Path,
    ) -> Result<PathBuf> {
        meta.validate()?;
        ensure!(
            file_size <= meta.purpose.max_single_file_bytes(),
            "Incoming file exceeds size limit."
        );
        let now = Instant::now();
        self.evict_stale(now);

        if !self.pending.contains_key(&meta.batch_id) {
            if self.pending.len() >= MAX_PENDING_FILE_BATCHES
                && let Some((&oldest_id, _)) = self
                    .pending
                    .iter()
                    .filter(|(_, b)| b.in_flight.is_empty())
                    .min_by_key(|(_, b)| b.last_activity)
                && let Some(evicted) = self.pending.remove(&oldest_id)
            {
                let _ = std::fs::remove_dir_all(&evicted.staging_dir);
            }
            ensure!(
                self.pending.len() < MAX_PENDING_FILE_BATCHES,
                "Too many concurrent incomplete file batches."
            );
            let staging_dir = staging_root
                .join(meta.purpose.staging_subdir())
                .join(meta.batch_id.to_string());
            self.pending.insert(
                meta.batch_id,
                PendingFileBatch {
                    purpose: meta.purpose,
                    batch_total: meta.batch_total,
                    staging_dir,
                    in_flight: HashSet::new(),
                    completed: BTreeMap::new(),
                    reserved_bytes: 0,
                    last_activity: now,
                },
            );
        }

        let batch = self
            .pending
            .get_mut(&meta.batch_id)
            .context("Missing pending file batch.")?;
        ensure!(
            batch.purpose == meta.purpose && batch.batch_total == meta.batch_total,
            "File batch metadata mismatch for batch {}.",
            meta.batch_id
        );
        ensure!(
            !batch.in_flight.contains(&meta.batch_index)
                && !batch.completed.contains_key(&meta.batch_index),
            "Duplicate file index {} in batch {}.",
            meta.batch_index,
            meta.batch_id
        );
        let next_total_bytes = batch
            .reserved_bytes
            .checked_add(file_size)
            .context("File batch byte total overflow.")?;
        if let Some(limit) = meta.purpose.max_batch_total_bytes() {
            ensure!(
                next_total_bytes <= limit,
                "Incoming file batch exceeds {limit}-byte total size limit."
            );
        }
        batch.reserved_bytes = next_total_bytes;
        batch.in_flight.insert(meta.batch_index);
        batch.last_activity = now;
        Ok(batch.staging_dir.clone())
    }

    pub(super) fn abort_slot(&mut self, batch_id: u64, batch_index: u32, file_size: u64) {
        let should_remove = if let Some(batch) = self.pending.get_mut(&batch_id) {
            if batch.in_flight.remove(&batch_index) {
                batch.reserved_bytes = batch.reserved_bytes.saturating_sub(file_size);
            }
            batch.last_activity = Instant::now();
            batch.in_flight.is_empty() && batch.completed.is_empty()
        } else {
            false
        };
        if should_remove {
            self.pending.remove(&batch_id);
        }
    }

    pub(super) fn complete_slot(
        &mut self,
        batch_id: u64,
        batch_index: u32,
        file: ReceivedFile,
    ) -> Result<Option<ReceivedFileBatch>> {
        let is_complete = {
            let batch = self
                .pending
                .get_mut(&batch_id)
                .context("Pending file batch disappeared before completion.")?;
            batch.in_flight.remove(&batch_index);
            batch.completed.insert(batch_index, file);
            batch.last_activity = Instant::now();
            batch.completed.len() == batch.batch_total as usize
        };
        if !is_complete {
            return Ok(None);
        }
        let batch = self
            .pending
            .remove(&batch_id)
            .context("Missing completed file batch.")?;
        let files: Vec<ReceivedFile> = batch.completed.into_values().collect();
        let paths: Vec<PathBuf> = files.iter().map(|f| f.saved_path.clone()).collect();
        let total_bytes: u64 = files.iter().map(|f| f.bytes).sum();
        Ok(Some(ReceivedFileBatch {
            purpose: batch.purpose,
            batch_id,
            staging_dir: batch.staging_dir,
            files,
            paths,
            total_bytes,
        }))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum CursorShape {
    #[default]
    Arrow = 0,
    IBeam = 1,
    Crosshair = 2,
    ClosedHand = 3,
    OpenHand = 4,
    PointingHand = 5,
    ResizeLeft = 6,
    ResizeRight = 7,
    ResizeLeftRight = 8,
    ResizeUp = 9,
    ResizeDown = 10,
    ResizeUpDown = 11,
    ResizeUpLeftDownRight = 12,
    ResizeUpRightDownLeft = 13,
    ResizeColumn = 14,
    ResizeRow = 15,
    IBeamVertical = 16,
    OperationNotAllowed = 17,
    DragLink = 18,
    DragCopy = 19,
    ContextualMenu = 20,
    Hidden = 21,
}

impl CursorShape {
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Arrow),
            1 => Some(Self::IBeam),
            2 => Some(Self::Crosshair),
            3 => Some(Self::ClosedHand),
            4 => Some(Self::OpenHand),
            5 => Some(Self::PointingHand),
            6 => Some(Self::ResizeLeft),
            7 => Some(Self::ResizeRight),
            8 => Some(Self::ResizeLeftRight),
            9 => Some(Self::ResizeUp),
            10 => Some(Self::ResizeDown),
            11 => Some(Self::ResizeUpDown),
            12 => Some(Self::ResizeUpLeftDownRight),
            13 => Some(Self::ResizeUpRightDownLeft),
            14 => Some(Self::ResizeColumn),
            15 => Some(Self::ResizeRow),
            16 => Some(Self::IBeamVertical),
            17 => Some(Self::OperationNotAllowed),
            18 => Some(Self::DragLink),
            19 => Some(Self::DragCopy),
            20 => Some(Self::ContextualMenu),
            21 => Some(Self::Hidden),
            _ => None,
        }
    }
}

impl TryFrom<u8> for CursorShape {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self> {
        Self::from_byte(value).with_context(|| format!("Unknown cursor shape: {value}."))
    }
}

impl From<CursorShape> for u8 {
    fn from(shape: CursorShape) -> Self {
        shape as u8
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CursorImage {
    pub width: u16,
    pub height: u16,
    pub hotspot_x: u16,
    pub hotspot_y: u16,
    pub rgba: Vec<u8>,
}

impl CursorImage {
    pub fn new(
        width: u16,
        height: u16,
        hotspot_x: u16,
        hotspot_y: u16,
        rgba: Vec<u8>,
    ) -> Result<Self> {
        let image = Self {
            width,
            height,
            hotspot_x,
            hotspot_y,
            rgba,
        };
        image.validate()?;
        Ok(image)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.width >= 1
                && self.height >= 1
                && self.width <= MAX_CURSOR_DIMENSION
                && self.height <= MAX_CURSOR_DIMENSION,
            "Cursor image dimensions must be between 1x1 and {MAX_CURSOR_DIMENSION}x{MAX_CURSOR_DIMENSION}."
        );
        let expected_len = usize::from(self.width) * usize::from(self.height) * 4;
        ensure!(
            self.rgba.len() == expected_len,
            "Cursor image RGBA buffer length ({}) does not match {}x{}x4 ({expected_len}).",
            self.rgba.len(),
            self.width,
            self.height
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CursorUpdate {
    pub shape: CursorShape,
    pub custom: Option<CursorImage>,
}

impl CursorUpdate {
    pub const fn new(shape: CursorShape) -> Self {
        Self {
            shape,
            custom: None,
        }
    }

    pub fn with_custom(shape: CursorShape, image: CursorImage) -> Result<Self> {
        image.validate()?;
        Ok(Self {
            shape,
            custom: Some(image),
        })
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(image) = &self.custom {
            image.validate()?;
        }
        Ok(())
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        match &self.custom {
            None => Ok(vec![self.shape as u8, 0]),
            Some(image) => {
                let mut out = Vec::with_capacity(10 + image.rgba.len());
                out.push(self.shape as u8);
                out.push(1);
                out.extend_from_slice(&image.width.to_be_bytes());
                out.extend_from_slice(&image.height.to_be_bytes());
                out.extend_from_slice(&image.hotspot_x.to_be_bytes());
                out.extend_from_slice(&image.hotspot_y.to_be_bytes());
                out.extend_from_slice(&image.rgba);
                Ok(out)
            }
        }
    }
}

impl From<CursorShape> for CursorUpdate {
    fn from(shape: CursorShape) -> Self {
        Self::new(shape)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioFrame {
    pub sample_rate: u32,
    pub channels: u8,
    pub pcm: Vec<i16>,
}

impl AudioFrame {
    pub fn new(sample_rate: u32, channels: u8, pcm: Vec<i16>) -> Result<Self> {
        let frame = Self {
            sample_rate,
            channels,
            pcm,
        };
        frame.validate()?;
        Ok(frame)
    }

    pub fn validate(&self) -> Result<()> {
        validate_audio_params(self.sample_rate, self.channels, self.pcm.len())
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let sample_count = u16::try_from(self.pcm.len())
            .context("Audio frame sample count exceeds wire limit.")?;
        let mut out = Vec::with_capacity(8 + self.pcm.len() * 2);
        out.extend_from_slice(&self.sample_rate.to_be_bytes());
        out.push(self.channels);
        out.push(0);
        out.extend_from_slice(&sample_count.to_be_bytes());
        for &sample in &self.pcm {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        Ok(out)
    }
}

pub(super) fn validate_audio_params(
    sample_rate: u32,
    channels: u8,
    sample_count: usize,
) -> Result<()> {
    ensure!(
        (8_000..=96_000).contains(&sample_rate),
        "Audio sample rate {sample_rate} must be between 8000 and 96000 Hz."
    );
    ensure!(
        (1..=2).contains(&channels),
        "Audio channel count {channels} must be 1 or 2."
    );
    ensure!(sample_count > 0, "Audio frame PCM buffer cannot be empty.");
    ensure!(
        sample_count <= MAX_AUDIO_SAMPLES,
        "Audio frame sample count ({sample_count}) exceeds maximum ({MAX_AUDIO_SAMPLES})."
    );
    ensure!(
        sample_count % usize::from(channels) == 0,
        "Audio frame sample count ({sample_count}) must be a multiple of channel count ({channels})."
    );
    Ok(())
}

struct AudioQueueState {
    frames: VecDeque<AudioFrame>,
    closed: bool,
}

pub(super) struct AudioSendQueue {
    state: std::sync::Mutex<AudioQueueState>,
    pub(super) notify: Notify,
}

impl AudioSendQueue {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new(AudioQueueState {
                frames: VecDeque::with_capacity(HOST_AUDIO_QUEUE_CAPACITY),
                closed: false,
            }),
            notify: Notify::new(),
        })
    }

    pub(super) fn push(&self, frame: AudioFrame) -> Result<()> {
        frame.validate()?;
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.closed {
                bail!("Host audio channel closed.");
            }
            if state.frames.len() >= HOST_AUDIO_QUEUE_CAPACITY {
                state.frames.pop_front();
            }
            state.frames.push_back(frame);
        }
        self.notify.notify_one();
        Ok(())
    }

    pub(super) fn pop(&self) -> Option<AudioFrame> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.frames.pop_front()
    }

    pub(super) fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
        state.frames.clear();
    }
}

pub(super) struct AudioQueueGuard(pub(super) Arc<AudioSendQueue>);

impl Drop for AudioQueueGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

use crate::{
    coherence::{CoherenceHostEvent, CoherenceViewerCommand},
    protocol::Control,
    static_frame::StaticFrameBatch,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MicFrame {
    pub sequence: u32,
    pub timestamp_ms: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub pcm: Vec<i16>,
}

impl MicFrame {
    pub fn new(
        sequence: u32,
        timestamp_ms: u32,
        sample_rate: u32,
        channels: u8,
        pcm: Vec<i16>,
    ) -> Result<Self> {
        let frame = Self {
            sequence,
            timestamp_ms,
            sample_rate,
            channels,
            pcm,
        };
        frame.validate()?;
        Ok(frame)
    }

    pub fn validate(&self) -> Result<()> {
        validate_audio_params(self.sample_rate, self.channels, self.pcm.len())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let sample_count =
            u16::try_from(self.pcm.len()).context("Mic frame sample count exceeds wire limit.")?;
        let mut out = Vec::with_capacity(MIC_FRAME_HEADER_BYTES + self.pcm.len() * 2);
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        out.extend_from_slice(&self.sample_rate.to_be_bytes());
        out.push(self.channels);
        out.push(0);
        out.extend_from_slice(&sample_count.to_be_bytes());
        for &sample in &self.pcm {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= MIC_FRAME_HEADER_BYTES,
            "Mic frame header is truncated."
        );
        let sequence = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let timestamp_ms = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let sample_rate = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let channels = bytes[12];
        let _flags = bytes[13];
        let sample_count = usize::from(u16::from_be_bytes([bytes[14], bytes[15]]));
        validate_audio_params(sample_rate, channels, sample_count)?;
        let expected_len = MIC_FRAME_HEADER_BYTES + sample_count * 2;
        ensure!(
            bytes.len() == expected_len,
            "Mic frame length ({}) does not match expected ({expected_len}).",
            bytes.len()
        );
        let pcm = bytes[MIC_FRAME_HEADER_BYTES..]
            .chunks_exact(2)
            .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
            .collect();
        Ok(Self {
            sequence,
            timestamp_ms,
            sample_rate,
            channels,
            pcm,
        })
    }
}

/// Bounded drop-oldest jitter queue for reverse microphone frames.
/// Never blocks callers and always retains the newest frames so mic audio
/// cannot build unbounded latency or stall video/input paths.
pub struct MicJitterQueue {
    frames: VecDeque<MicFrame>,
    capacity: usize,
    dropped_frames: u64,
}

impl MicJitterQueue {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            frames: VecDeque::with_capacity(capacity),
            capacity,
            dropped_frames: 0,
        }
    }

    pub fn push(&mut self, frame: MicFrame) -> Result<usize> {
        frame.validate()?;
        let mut dropped = 0usize;
        while self.frames.len() >= self.capacity {
            if self.frames.pop_front().is_some() {
                dropped += 1;
                self.dropped_frames = self.dropped_frames.saturating_add(1);
            }
        }
        self.frames.push_back(frame);
        Ok(dropped)
    }

    pub fn pop(&mut self) -> Option<MicFrame> {
        self.frames.pop_front()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }
}

struct MicFrameQueueState {
    jitter: MicJitterQueue,
    closed: bool,
}

pub(super) struct MicFrameQueue {
    state: std::sync::Mutex<MicFrameQueueState>,
    pub(super) notify: Notify,
}

impl MicFrameQueue {
    pub(super) fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new(MicFrameQueueState {
                jitter: MicJitterQueue::new(capacity),
                closed: false,
            }),
            notify: Notify::new(),
        })
    }

    pub(super) fn push(&self, frame: MicFrame) -> Result<usize> {
        frame.validate()?;
        let dropped = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.closed {
                bail!("Microphone audio channel closed.");
            }
            state.jitter.push(frame)?
        };
        self.notify.notify_one();
        Ok(dropped)
    }

    pub(super) fn pop(&self) -> Option<MicFrame> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.jitter.pop()
    }

    pub(super) fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.jitter.clear();
    }

    pub(super) fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.closed = true;
        state.jitter.clear();
        drop(state);
        self.notify.notify_waiters();
    }

    pub(super) fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .closed
    }

    pub(super) fn dropped_frames(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .jitter
            .dropped_frames()
    }
}

pub(super) struct MicQueueGuard(pub(super) Arc<MicFrameQueue>);

impl Drop for MicQueueGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

pub struct MicFrameReceiver {
    queue: Arc<MicFrameQueue>,
}

impl MicFrameReceiver {
    pub(super) fn new(queue: Arc<MicFrameQueue>) -> Self {
        Self { queue }
    }

    pub async fn recv(&mut self) -> Option<MicFrame> {
        loop {
            let notified = self.queue.notify.notified();
            if let Some(frame) = self.queue.pop() {
                return Some(frame);
            }
            if self.queue.is_closed() {
                return None;
            }
            notified.await;
        }
    }

    pub fn try_recv(&mut self) -> Option<MicFrame> {
        self.queue.pop()
    }

    pub fn clear(&self) {
        self.queue.clear();
    }

    pub fn dropped_frames(&self) -> u64 {
        self.queue.dropped_frames()
    }
}

#[derive(Debug)]
pub enum SessionAuxiliary {
    Clipboard(ClipboardData),
    FileReceived(ReceivedFile),
    FileBatchReceived(ReceivedFileBatch),
    Cursor(CursorUpdate),
    HostCursorEmbedded(bool),
    Control(Control),
    MicState(bool),
    StaticFrame(StaticFrameBatch),
    CoherenceCommand(CoherenceViewerCommand),
    CoherenceEvent(CoherenceHostEvent),
    Kvm(crate::kvm::KvmControlMessage),
}

pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf> {
    ensure!(!raw.is_empty(), "Empty relative path.");
    ensure!(
        raw.len() <= MAX_RELATIVE_PATH_BYTES,
        "Relative path is too long."
    );
    ensure!(!raw.contains('\0'), "Path contains a NUL byte.");
    ensure!(
        !raw.starts_with('/') && !raw.starts_with('\\'),
        "Absolute paths are not allowed."
    );

    let mut clean = PathBuf::new();
    for segment in raw.split(['/', '\\']) {
        ensure!(
            !segment.is_empty() && segment != "." && segment != "..",
            "Invalid relative path segment."
        );
        ensure!(
            !segment
                .chars()
                .any(|ch| { ch < ' ' || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') }),
            "Path contains unsupported characters."
        );
        clean.push(segment);
    }
    ensure!(
        clean
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
            && clean.components().next().is_some(),
        "Invalid relative path."
    );
    Ok(clean)
}

pub fn unique_destination(root: &Path, relative: &Path) -> Result<PathBuf> {
    let candidate = root.join(relative);
    if std::fs::symlink_metadata(&candidate).is_err() {
        return Ok(candidate);
    }
    let parent = candidate.parent().unwrap_or(root);
    let file_name = candidate
        .file_name()
        .context("Missing file name.")?
        .to_string_lossy();
    let (stem, ext) = match candidate.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => {
            let stem = candidate
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| file_name.to_string());
            (stem, Some(ext.to_string()))
        }
        _ => (file_name.to_string(), None),
    };
    for index in 1..=10_000u32 {
        let name = match &ext {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let next = parent.join(name);
        if std::fs::symlink_metadata(&next).is_err() {
            return Ok(next);
        }
    }
    bail!("Too many duplicate files at destination.");
}

pub(super) fn create_safe_destination(
    root: &Path,
    relative: &Path,
) -> Result<(PathBuf, std::fs::File)> {
    std::fs::create_dir_all(root)?;
    let canon_root = std::fs::canonicalize(root)?;
    let components: Vec<_> = relative.components().collect();
    ensure!(
        !components.is_empty() && components.iter().all(|c| matches!(c, Component::Normal(_))),
        "Invalid relative destination path."
    );

    let mut current = root.to_path_buf();
    for dir_comp in &components[..components.len() - 1] {
        current.push(dir_comp);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "Destination path traverses a symbolic link."
                );
                ensure!(meta.is_dir(), "Destination parent is not a directory.");
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)?;
            }
            Err(err) => return Err(err.into()),
        }
    }

    let canon_parent = std::fs::canonicalize(&current)?;
    ensure!(
        canon_parent.starts_with(&canon_root),
        "Destination path escapes root directory."
    );

    let dest = unique_destination(root, relative)?;
    ensure!(
        dest.parent().is_some_and(|p| p == current),
        "Destination parent mismatch."
    );
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)?;
    Ok((dest, file))
}
