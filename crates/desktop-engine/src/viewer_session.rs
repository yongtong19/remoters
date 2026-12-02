use std::{
    collections::VecDeque,
    net::{SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use remoters_core::{
    CoherenceHostEvent, CoherenceViewerCommand, Control, GamepadState, HostDisplayDescriptor,
    Input, Point,
    account::{AccountClient, RelayTicketRequest, RelayTicketResponse},
    network::{
        Pairing,
        nat_relay::{IrohConnectConfig, format_error_chain_dedup},
    },
    session::{
        AuxSender, ClipboardData, CodecPreference, CursorUpdate, DisplayPreference,
        FileTransferPurpose, SessionAuxiliary, StaticFrameBatch, StreamPreference, ViewerSession,
    },
    video::{Codec, ReceivedFrame, nal_units, obu},
};
use tokio::{
    runtime::Builder,
    sync::{Notify, oneshot},
};

use crate::{
    codec::{self, Decoder},
    metrics::{LiveViewerMetrics, SessionTelemetry, ViewerStats},
    platform::VideoFrame,
};

const DECODE_QUEUE_CAPACITY: usize = 12;
const PRESENT_QUEUE_CAPACITY: usize = 8;
/// Strict drain-to-latest cap (1) in `LowestLatency` mode to eliminate sticky +1 frame backlog.
const LOWEST_LATENCY_QUEUE_CAPACITY: usize = 1;
const BALANCED_MIN_TARGET_FRAMES: usize = 1;
const BALANCED_MAX_TARGET_FRAMES: usize = 4;
const BALANCED_MAX_PRIME_WAIT: Duration = Duration::from_millis(36);
const BALANCED_TRIM_HYSTERESIS_VSYNCS: u8 = 6;
const LOW_MOTION_SIZE_RATIO: f64 = 0.7;
const FRAME_SIZE_EWMA_ALPHA: f64 = 0.05;
const DRIFT_DEPTH_EWMA_ALPHA: f64 = 0.05;
const DRIFT_IMBALANCE_EWMA_ALPHA: f64 = 0.02;
const DRIFT_TRIM_EXCESS_THRESHOLD: f64 = 0.85;
const DRIFT_TRIM_HYSTERESIS_VSYNCS: u8 = 12;
const STEADY_SURPLUS_TRIM_VSYNCS: u8 = 26;
const JITTER_RING_CAPACITY: usize = 256;
const ARRIVAL_IDLE_RESET: Duration = Duration::from_millis(120);
const MAX_COMMAND_QUEUE: usize = 512;
const GAMEPAD_SOFT_LIMIT: usize = 96;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum FramePacingMode {
    #[default]
    LowestLatency = 0,
    Balanced = 1,
}

impl FramePacingMode {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Balanced,
            _ => Self::LowestLatency,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::LowestLatency => "Low latency",
            Self::Balanced => "Balanced",
        }
    }
}

const PASTE_V_VK: u16 = 0x56;

fn enqueue_paste_shortcut(sink: &CommandSender, paste_mod_vk: u16) {
    let _ = sink.send(Command::Input(Input::Key {
        code: paste_mod_vk,
        down: true,
    }));
    let _ = sink.send(Command::Input(Input::Key {
        code: PASTE_V_VK,
        down: true,
    }));
    let _ = sink.send(Command::Input(Input::Key {
        code: PASTE_V_VK,
        down: false,
    }));
    let _ = sink.send(Command::Input(Input::Key {
        code: paste_mod_vk,
        down: false,
    }));
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MicStatusError {
    ViewOnly,
    PermissionDenied,
    NoDevice,
    Rejected,
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransferProgress {
    pub transfer_id: u64,
    pub file_name: String,
    pub file_index: usize,
    pub total_files: usize,
    pub bytes_sent: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: f64,
    pub is_clipboard: bool,
}

impl TransferProgress {
    pub fn percent(&self) -> u8 {
        if self.total_bytes == 0 {
            100
        } else {
            ((self.bytes_sent.saturating_mul(100)) / self.total_bytes).min(100) as u8
        }
    }
}

pub enum Event {
    Ready(bool),
    Cursor(CursorUpdate),
    StaticFrame(StaticFrameBatch),
    Clipboard(ClipboardData),
    ClipboardFiles(Vec<PathBuf>),
    HostDisplays {
        displays: Vec<HostDisplayDescriptor>,
        active_id: String,
    },
    Kvm(remoters_core::KvmControlMessage),
    MicStatus {
        enabled: bool,
        error: Option<MicStatusError>,
    },
    Coherence(CoherenceHostEvent),
    Transfer {
        message: String,
        error: bool,
        active: bool,
    },
    TransferProgress(TransferProgress),
    TransferFinished {
        transfer_id: u64,
        message: Option<String>,
        error: bool,
    },
    Closed(Result<()>),
}

#[derive(Debug)]
enum Command {
    Input(Input),
    SetBitrate(Option<u16>),
    RequestKeyframe,
    SetHostCursorEmbedded(bool),
    SwitchDisplay(String),
    SendKvm(remoters_core::KvmControlMessage),
    SetMicEnabled(bool),
    Coherence(CoherenceViewerCommand),
    Clipboard(ClipboardData),
    SendClipboardFiles {
        transfer_id: u64,
        files: Vec<(String, PathBuf)>,
        cancel_flag: Arc<AtomicBool>,
        cancel_notify: Arc<Notify>,
    },
    SendFiles {
        transfer_id: u64,
        files: Vec<(String, PathBuf)>,
        drop_point: Option<(f32, f32)>,
        cancel_flag: Arc<AtomicBool>,
        cancel_notify: Arc<Notify>,
    },
}

struct CommandQueueInner {
    queue: VecDeque<Command>,
    pending_move: Option<Point>,
    closed: bool,
}

struct CommandQueue {
    inner: Mutex<CommandQueueInner>,
    notify: Notify,
    senders: AtomicUsize,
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
        senders: AtomicUsize::new(1),
    });
    (
        CommandSender {
            queue: queue.clone(),
        },
        CommandReceiver { queue },
    )
}

impl Clone for CommandSender {
    fn clone(&self) -> Self {
        self.queue.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            queue: self.queue.clone(),
        }
    }
}

impl Drop for CommandSender {
    fn drop(&mut self) {
        if self.queue.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            let mut inner = self.queue.inner.lock().unwrap();
            inner.closed = true;
            drop(inner);
            self.queue.notify.notify_waiters();
        }
    }
}

impl Drop for CommandReceiver {
    fn drop(&mut self) {
        let mut inner = self.queue.inner.lock().unwrap();
        inner.closed = true;
        drop(inner);
        self.queue.notify.notify_waiters();
    }
}

impl CommandSender {
    fn send(&self, command: Command) -> bool {
        let mut inner = self.queue.inner.lock().unwrap();
        if inner.closed {
            return false;
        }
        match command {
            Command::Input(Input::Move(at)) => {
                inner.pending_move = Some(at);
            }
            Command::Input(Input::Gamepad(state)) => {
                if inner.queue.len() >= GAMEPAD_SOFT_LIMIT {
                    return true;
                }
                inner.queue.push_back(Command::Input(Input::Gamepad(state)));
            }
            Command::Input(other) => {
                // Strictly preserve ordering: commit the latest pending move before any
                // click, scroll, key, or release event.
                if inner.queue.len() >= MAX_COMMAND_QUEUE {
                    return false;
                }
                if let Some(at) = inner.pending_move.take() {
                    inner.queue.push_back(Command::Input(Input::Move(at)));
                }
                inner.queue.push_back(Command::Input(other));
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

    fn try_send_gamepad(&self, state: GamepadState) -> bool {
        let mut inner = self.queue.inner.lock().unwrap();
        if inner.closed {
            return true;
        }
        if inner.queue.len() >= GAMEPAD_SOFT_LIMIT {
            return false;
        }
        inner.queue.push_back(Command::Input(Input::Gamepad(state)));
        drop(inner);
        self.queue.notify.notify_one();
        true
    }
}

impl CommandReceiver {
    #[cfg(test)]
    fn try_recv(&self) -> Option<Command> {
        let mut inner = self.queue.inner.lock().unwrap();
        if let Some(cmd) = inner.queue.pop_front() {
            return Some(cmd);
        }
        inner
            .pending_move
            .take()
            .map(|at| Command::Input(Input::Move(at)))
    }

    async fn recv(&mut self) -> Option<Command> {
        loop {
            let notified = self.queue.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let mut inner = self.queue.inner.lock().unwrap();
            if let Some(cmd) = inner.queue.pop_front() {
                return Some(cmd);
            }
            if let Some(at) = inner.pending_move.take() {
                return Some(Command::Input(Input::Move(at)));
            }
            if inner.closed {
                return None;
            }
            drop(inner);
            notified.await;
        }
    }
}

struct DecodeQueueInner<T> {
    frames: VecDeque<(T, bool)>,
    closed: bool,
}

struct DecodeQueue<T> {
    inner: Mutex<DecodeQueueInner<T>>,
    available: Condvar,
    space: Notify,
    capacity: usize,
}

impl<T> DecodeQueue<T> {
    fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            inner: Mutex::new(DecodeQueueInner {
                frames: VecDeque::with_capacity(capacity),
                closed: false,
            }),
            available: Condvar::new(),
            space: Notify::new(),
            capacity,
        }
    }

    fn has_space(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        !inner.closed && inner.frames.len() < self.capacity
    }

    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    fn is_empty(&self) -> bool {
        self.inner.lock().unwrap().frames.is_empty()
    }

    async fn wait_space(&self) -> bool {
        loop {
            let notified = self.space.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let inner = self.inner.lock().unwrap();
            if inner.closed {
                return false;
            }
            if inner.frames.len() < self.capacity {
                return true;
            }
            drop(inner);
            notified.await;
        }
    }

    fn push(&self, item: T, random_access: bool, mode: FramePacingMode) -> usize {
        let mut inner = self.inner.lock().unwrap();
        if inner.closed {
            return 0;
        }
        let mut flushed = 0;
        if random_access && mode == FramePacingMode::LowestLatency && !inner.frames.is_empty() {
            flushed = inner.frames.len();
            inner.frames.clear();
        }
        inner.frames.push_back((item, random_access));
        drop(inner);
        self.available.notify_one();
        if flushed > 0 {
            self.space.notify_one();
        }
        flushed
    }

    fn pop_blocking(&self, mode: &AtomicU8) -> Option<(T, usize)> {
        let mut inner = self.inner.lock().unwrap();
        loop {
            if !inner.frames.is_empty() {
                let mut flushed = 0;
                let pacing = FramePacingMode::from_u8(mode.load(Ordering::Acquire));
                if pacing == FramePacingMode::LowestLatency
                    && inner.frames.len() > 1
                    && let Some(latest_kf) = inner.frames.iter().rposition(|(_, kf)| *kf)
                    && latest_kf > 0
                {
                    flushed = latest_kf;
                    inner.frames.drain(..latest_kf);
                }
                let (item, _) = inner.frames.pop_front().unwrap();
                drop(inner);
                self.space.notify_one();
                return Some((item, flushed));
            }
            if inner.closed {
                return None;
            }
            inner = self.available.wait(inner).unwrap();
        }
    }

    fn close(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.closed = true;
        drop(inner);
        self.available.notify_all();
        self.space.notify_waiters();
    }
}

struct DecodeQueueCloseGuard<T>(Arc<DecodeQueue<T>>);

impl<T> Drop for DecodeQueueCloseGuard<T> {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct ArrivalJitterEstimator {
    last_arrival: Option<Instant>,
    excess_us: [u64; JITTER_RING_CAPACITY],
    len: usize,
    next: usize,
}

impl ArrivalJitterEstimator {
    fn new() -> Self {
        Self {
            last_arrival: None,
            excess_us: [0; JITTER_RING_CAPACITY],
            len: 0,
            next: 0,
        }
    }

    fn observe(&mut self, now: Instant, cadence: Duration) {
        let prev = self.last_arrival.replace(now);
        let Some(prev) = prev else {
            return;
        };
        let dt = now.saturating_duration_since(prev);
        if dt > ARRIVAL_IDLE_RESET {
            return;
        }
        let excess = dt.saturating_sub(cadence).as_micros() as u64;
        self.excess_us[self.next] = excess;
        self.next = (self.next + 1) % JITTER_RING_CAPACITY;
        if self.len < JITTER_RING_CAPACITY {
            self.len += 1;
        }
    }

    fn tail_excess_ms(&self) -> f64 {
        if self.len == 0 {
            return 0.0;
        }
        let mut sorted = [0u64; JITTER_RING_CAPACITY];
        sorted[..self.len].copy_from_slice(&self.excess_us[..self.len]);
        sorted[..self.len].sort_unstable();
        let idx = if self.len >= 8 {
            self.len - 2
        } else {
            self.len - 1
        };
        sorted[idx] as f64 / 1000.0
    }
}

trait FramePayloadSize {
    fn encoded_bytes(&self) -> usize;
}

struct QueuedFrame<T> {
    frame: T,
    encoded_bytes: usize,
}

struct ClockDriftEstimator {
    arrivals_since_vsync: u32,
    smoothed_depth_excess: f64,
    smoothed_imbalance: f64,
    sustained_positive_vsyncs: u8,
    sustained_surplus_vsyncs: u8,
}

impl ClockDriftEstimator {
    fn new() -> Self {
        Self {
            arrivals_since_vsync: 0,
            smoothed_depth_excess: 0.0,
            smoothed_imbalance: 0.0,
            sustained_positive_vsyncs: 0,
            sustained_surplus_vsyncs: 0,
        }
    }

    fn reset(&mut self) {
        self.arrivals_since_vsync = 0;
        self.smoothed_depth_excess = 0.0;
        self.smoothed_imbalance = 0.0;
        self.sustained_positive_vsyncs = 0;
        self.sustained_surplus_vsyncs = 0;
    }

    fn record_arrival(&mut self) {
        self.arrivals_since_vsync = self.arrivals_since_vsync.saturating_add(1);
    }

    fn observe_vsync(&mut self, queue_len: usize, target: usize) -> bool {
        let arrivals = self.arrivals_since_vsync;
        self.arrivals_since_vsync = 0;

        let imbalance = arrivals as f64 - 1.0;
        self.smoothed_imbalance = self.smoothed_imbalance * (1.0 - DRIFT_IMBALANCE_EWMA_ALPHA)
            + imbalance * DRIFT_IMBALANCE_EWMA_ALPHA;

        let depth_excess = queue_len as f64 - target as f64;
        self.smoothed_depth_excess = self.smoothed_depth_excess * (1.0 - DRIFT_DEPTH_EWMA_ALPHA)
            + depth_excess * DRIFT_DEPTH_EWMA_ALPHA;

        if queue_len > target && arrivals > 0 {
            self.sustained_surplus_vsyncs = self.sustained_surplus_vsyncs.saturating_add(1);
        } else {
            self.sustained_surplus_vsyncs = 0;
        }

        let drift_ready = if queue_len > target
            && arrivals > 0
            && self.smoothed_depth_excess >= DRIFT_TRIM_EXCESS_THRESHOLD
            && self.smoothed_imbalance >= 0.0
        {
            self.sustained_positive_vsyncs = self.sustained_positive_vsyncs.saturating_add(1);
            self.sustained_positive_vsyncs >= DRIFT_TRIM_HYSTERESIS_VSYNCS
        } else {
            self.sustained_positive_vsyncs = 0;
            false
        };

        drift_ready || self.sustained_surplus_vsyncs >= STEADY_SURPLUS_TRIM_VSYNCS
    }

    fn on_trim(&mut self) {
        self.smoothed_depth_excess = (self.smoothed_depth_excess - 1.0).max(0.0);
        self.sustained_positive_vsyncs = 0;
        self.sustained_surplus_vsyncs = 0;
    }
}

struct PresentQueue<T> {
    queue: VecDeque<QueuedFrame<T>>,
    cadence: Duration,
    jitter: ArrivalJitterEstimator,
    drift: ClockDriftEstimator,
    avg_frame_bytes: f64,
    priming: bool,
    prime_started: Option<Instant>,
    excess_vsyncs: u8,
}

impl<T: FramePayloadSize> PresentQueue<T> {
    fn push(&mut self, frame: T, mode: FramePacingMode, now: Instant) -> (usize, bool) {
        let encoded_bytes = frame.encoded_bytes();
        self.push_with_size(frame, encoded_bytes, mode, now)
    }
}

impl<T> PresentQueue<T> {
    fn new(target_fps: u16) -> Self {
        let fps = u64::from(target_fps.clamp(1, remoters_core::video::MAX_FPS));
        Self {
            queue: VecDeque::with_capacity(PRESENT_QUEUE_CAPACITY + 1),
            cadence: Duration::from_nanos(1_000_000_000 / fps),
            jitter: ArrivalJitterEstimator::new(),
            drift: ClockDriftEstimator::new(),
            avg_frame_bytes: 0.0,
            priming: false,
            prime_started: None,
            excess_vsyncs: 0,
        }
    }

    fn set_target_fps(&mut self, target_fps: u16) {
        let fps = u64::from(target_fps.clamp(1, remoters_core::video::MAX_FPS));
        self.cadence = Duration::from_nanos(1_000_000_000 / fps);
    }

    fn target_frames(&self, mode: FramePacingMode) -> usize {
        match mode {
            FramePacingMode::LowestLatency => 1,
            FramePacingMode::Balanced => {
                let cadence_ms = (self.cadence.as_secs_f64() * 1000.0).max(1.0);
                let jitter_ms = self.jitter.tail_excess_ms();
                let buffered_ms = if jitter_ms > 3.0 {
                    (jitter_ms + 2.0).min(34.0)
                } else {
                    jitter_ms.max(1.0)
                };
                (buffered_ms / cadence_ms).ceil().clamp(
                    BALANCED_MIN_TARGET_FRAMES as f64,
                    BALANCED_MAX_TARGET_FRAMES as f64,
                ) as usize
            }
        }
    }

    fn push_with_size(
        &mut self,
        frame: T,
        encoded_bytes: usize,
        mode: FramePacingMode,
        now: Instant,
    ) -> (usize, bool) {
        self.jitter.observe(now, self.cadence);
        if encoded_bytes > 0 {
            let size = encoded_bytes as f64;
            if self.avg_frame_bytes == 0.0 {
                self.avg_frame_bytes = size;
            } else {
                self.avg_frame_bytes = self.avg_frame_bytes * (1.0 - FRAME_SIZE_EWMA_ALPHA)
                    + size * FRAME_SIZE_EWMA_ALPHA;
            }
        }
        match mode {
            FramePacingMode::LowestLatency => self.drift.reset(),
            FramePacingMode::Balanced => self.drift.record_arrival(),
        }
        let cap = match mode {
            FramePacingMode::LowestLatency => LOWEST_LATENCY_QUEUE_CAPACITY,
            FramePacingMode::Balanced => {
                (self.target_frames(mode) + 2).clamp(4, PRESENT_QUEUE_CAPACITY)
            }
        };
        let became_non_empty = self.queue.is_empty();
        self.queue.push_back(QueuedFrame {
            frame,
            encoded_bytes,
        });
        let mut dropped = 0;
        while self.queue.len() > cap {
            let evicted = match mode {
                FramePacingMode::LowestLatency => self.queue.pop_front().is_some(),
                FramePacingMode::Balanced => self.evict_low_motion_or_oldest(),
            };
            if !evicted {
                break;
            }
            dropped += 1;
        }
        (dropped, became_non_empty)
    }

    fn evict_low_motion_or_oldest(&mut self) -> bool {
        if self.queue.len() <= 1 {
            return false;
        }
        // Never evict the latest frame (index len - 1). Among older candidates,
        // prefer the smallest frame below 0.7 * avg_frame_bytes so trims hide
        // inside low-motion frames while preserving chronological order.
        let candidate_end = self.queue.len() - 1;
        if self.avg_frame_bytes > 0.0 {
            let threshold = self.avg_frame_bytes * LOW_MOTION_SIZE_RATIO;
            let mut best: Option<(usize, usize)> = None;
            for (idx, queued) in self.queue.iter().take(candidate_end).enumerate() {
                if queued.encoded_bytes > 0 && (queued.encoded_bytes as f64) < threshold {
                    match best {
                        None => best = Some((idx, queued.encoded_bytes)),
                        Some((_, best_bytes)) if queued.encoded_bytes < best_bytes => {
                            best = Some((idx, queued.encoded_bytes));
                        }
                        _ => {}
                    }
                }
            }
            if let Some((idx, _)) = best {
                self.queue.remove(idx);
                return true;
            }
        }
        self.queue.pop_front().is_some()
    }

    fn pop_for_vsync(&mut self, mode: FramePacingMode, now: Instant) -> (Option<T>, usize, bool) {
        if self.queue.is_empty() {
            self.priming = true;
            self.prime_started = None;
            self.excess_vsyncs = 0;
            self.drift.reset();
            return (None, 0, false);
        }
        match mode {
            FramePacingMode::LowestLatency => {
                self.priming = false;
                self.prime_started = None;
                self.excess_vsyncs = 0;
                self.drift.reset();
                let mut dropped = 0;
                while self.queue.len() > LOWEST_LATENCY_QUEUE_CAPACITY {
                    self.queue.pop_front();
                    dropped += 1;
                }
                let frame = self.queue.pop_front().map(|queued| queued.frame);
                (frame, dropped, !self.queue.is_empty())
            }
            FramePacingMode::Balanced => {
                let target = self.target_frames(mode);
                let just_primed = if self.priming {
                    let started = *self.prime_started.get_or_insert(now);
                    if self.queue.len() < target
                        && now.saturating_duration_since(started) < BALANCED_MAX_PRIME_WAIT
                    {
                        self.excess_vsyncs = 0;
                        return (None, 0, true);
                    }
                    self.priming = false;
                    self.prime_started = None;
                    self.drift.reset();
                    true
                } else {
                    false
                };
                let drift_trim = if just_primed {
                    false
                } else {
                    self.drift.observe_vsync(self.queue.len(), target)
                };
                let mut dropped = 0;
                if self.queue.len() > target + 2 {
                    self.queue.pop_front();
                    dropped = 1;
                    self.excess_vsyncs = 0;
                    self.drift.on_trim();
                } else if self.queue.len() > target + 1 {
                    self.excess_vsyncs = self.excess_vsyncs.saturating_add(1);
                    if self.excess_vsyncs >= BALANCED_TRIM_HYSTERESIS_VSYNCS || drift_trim {
                        if self.evict_low_motion_or_oldest() {
                            dropped = 1;
                        }
                        self.excess_vsyncs = 0;
                        self.drift.on_trim();
                    }
                } else {
                    self.excess_vsyncs = 0;
                    if drift_trim && self.queue.len() > target && self.evict_low_motion_or_oldest()
                    {
                        dropped = 1;
                        self.drift.on_trim();
                    }
                }
                let frame = self.queue.pop_front().map(|queued| queued.frame);
                (frame, dropped, !self.queue.is_empty())
            }
        }
    }

    fn has_pending(&self) -> bool {
        !self.queue.is_empty()
    }

    fn len(&self) -> usize {
        self.queue.len()
    }

    #[cfg(test)]
    fn avg_frame_bytes(&self) -> f64 {
        self.avg_frame_bytes
    }
}

fn is_random_access_frame(codec: Codec, bytes: &[u8]) -> bool {
    match codec {
        Codec::Av1 => obu::inspect_av1(bytes).unwrap_or(false),
        Codec::H264 => {
            let mut params = 0u8;
            let mut idr = false;
            for nal in nal_units(bytes) {
                match nal[0] & 0x1f {
                    7 => params |= 1,
                    8 => params |= 2,
                    5 => idr = true,
                    _ => {}
                }
            }
            idr && params == 3
        }
        Codec::Hevc => {
            let mut params = 0u8;
            let mut idr = false;
            for nal in nal_units(bytes) {
                match (nal[0] >> 1) & 0x3f {
                    32 => params |= 1,
                    33 => params |= 2,
                    34 => params |= 4,
                    19 | 20 => idr = true,
                    _ => {}
                }
            }
            idr && params == 7
        }
    }
}

#[cfg(target_os = "macos")]
fn has_picture_payload(codec: Codec, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    match codec {
        Codec::Av1 => true,
        Codec::H264 => nal_units(bytes).any(|nal| matches!(nal[0] & 0x1f, 1..=5)),
        Codec::Hevc => nal_units(bytes).any(|nal| matches!((nal[0] >> 1) & 0x3f, 0..=31)),
    }
}

#[cfg(target_os = "macos")]
fn may_reset_vt_session(codec: Codec, bytes: &[u8]) -> bool {
    match codec {
        Codec::Av1 | Codec::H264 => is_random_access_frame(codec, bytes),
        Codec::Hevc => {
            let mut params = 0u8;
            let mut keyframe = false;
            for nal in nal_units(bytes) {
                match (nal[0] >> 1) & 0x3f {
                    32 => params |= 1,
                    33 => params |= 2,
                    34 => params |= 4,
                    19..=21 => keyframe = true,
                    _ => {}
                }
            }
            keyframe && params == 7
        }
    }
}

struct PresentedFrame {
    frame: VideoFrame,
    received_at: Instant,
    decode_queue_wait: Duration,
    decoded_at: Instant,
    host_latency_us: u32,
    encoded_bytes: usize,
}

impl FramePayloadSize for PresentedFrame {
    fn encoded_bytes(&self) -> usize {
        self.encoded_bytes
    }
}

const CLIPBOARD_PROGRESS_PILL_MIN_BYTES: u64 = 1024 * 1024;
const CLIPBOARD_PROGRESS_PILL_MIN_ELAPSED: Duration = Duration::from_millis(250);

type ActiveTransferCancel = (u64, Arc<AtomicBool>, Arc<Notify>);

pub struct Connection {
    sink: CommandSender,
    pub events: Receiver<Event>,
    present_queue: Arc<Mutex<PresentQueue<PresentedFrame>>>,
    wake: Arc<Notify>,
    stats: Arc<Mutex<ViewerStats>>,
    telemetry: Arc<LiveViewerMetrics>,
    rtt_us: Arc<AtomicU64>,
    target_fps: Arc<AtomicU16>,
    audio_muted: Arc<AtomicBool>,
    frame_pacing: Arc<AtomicU8>,
    connected_gamepads: Arc<AtomicU8>,
    last_presented_encoded_bytes: AtomicUsize,
    replay_dvr: Arc<crate::replay_dvr::ReplayDvr>,
    next_transfer_id: AtomicU64,
    active_transfer_cancel: Mutex<Option<ActiveTransferCancel>>,
    _stop: oneshot::Sender<()>,
}

/// Optional direct decoded-frame callback bypassing the GPUI `PresentQueue` double-hop.
/// Used by `DesktopEngine` to publish zero-copy `VideoFrame`s straight into `VideoMailbox`
/// and trigger `video_wake_callback` immediately on decode completion.
pub type DirectFrameSink = Arc<dyn Fn(VideoFrame, usize, u64) + Send + Sync>;

impl Connection {
    #[allow(dead_code)]
    pub fn start(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: Option<DisplayPreference>,
        wake: Arc<Notify>,
        #[cfg(target_os = "windows")] device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<Self> {
        Self::start_with_stream_preference(
            address,
            pairing,
            StreamPreference {
                display: preference,
                ..StreamPreference::default()
            },
            wake,
            #[cfg(target_os = "windows")]
            device,
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelayFallbackContext {
    pub server_url: String,
    pub token: String,
    pub device_id: String,
    pub iroh_endpoint_id: Option<String>,
    pub iroh_relay_url: Option<String>,
    pub iroh_direct_addrs: Vec<String>,
}

const DIRECT_CONNECT_BEFORE_RELAY_TIMEOUT: Duration = Duration::from_secs(3);

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub(crate) fn build_iroh_connect_config(
    ticket: &RelayTicketResponse,
    fallback_endpoint_id: Option<&str>,
    fallback_relay_url: Option<&str>,
    fallback_direct_addrs: &[String],
) -> Result<IrohConnectConfig> {
    let endpoint_id = non_empty_trimmed(ticket.iroh_endpoint_id.as_deref())
        .or_else(|| non_empty_trimmed(fallback_endpoint_id))
        .ok_or_else(|| {
            anyhow!("Relay ticket did not include an iroh_endpoint_id for this host.")
        })?;
    let relay_url = non_empty_trimmed(ticket.iroh_relay_url.as_deref())
        .or_else(|| {
            let trimmed = ticket.relay_addr.trim();
            (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
                .then(|| trimmed.to_owned())
        })
        .or_else(|| non_empty_trimmed(fallback_relay_url));

    // Only pass dedicated iroh direct endpoints here; `host_candidates` carries the
    // direct QUIC listener (`:47821`, ALPN `remoters-desktop/7`), which rejects
    // `iroh` (`remoters/1`) with TLS alert 120 (`no_application_protocol`).
    let mut direct_addrs: Vec<SocketAddr> = Vec::new();
    for raw in ticket
        .direct_addrs
        .iter()
        .chain(fallback_direct_addrs.iter())
    {
        if let Ok(addr) = raw.trim().parse::<SocketAddr>()
            && !direct_addrs.contains(&addr)
        {
            direct_addrs.push(addr);
        }
    }

    let use_n0_defaults = relay_url.is_none();
    Ok(IrohConnectConfig::new(endpoint_id)
        .with_optional_relay_url(relay_url)
        .with_direct_addrs(direct_addrs)
        .with_use_n0_defaults(use_n0_defaults))
}

async fn connect_viewer_with_optional_relay(
    address: SocketAddrV4,
    pairing: Pairing,
    stream_preference: StreamPreference,
    relay_fallback: Option<RelayFallbackContext>,
) -> Result<ViewerSession> {
    let has_direct_target = address.port() > 0 && !address.ip().is_unspecified();
    let Some(ctx) = relay_fallback else {
        return ViewerSession::connect_with_stream_preference(address, pairing, stream_preference)
            .await;
    };

    let direct_err = if has_direct_target {
        match ViewerSession::connect_with_stream_preference_and_dial_timeout(
            address,
            pairing.clone(),
            stream_preference,
            DIRECT_CONNECT_BEFORE_RELAY_TIMEOUT,
        )
        .await
        {
            Ok(session) => return Ok(session),
            Err(err) => Some(err),
        }
    } else {
        None
    };

    let relay_result: Result<ViewerSession> = async {
        let client = AccountClient::new(&ctx.server_url)?;
        let ticket_resp = client
            .request_relay_ticket(
                Some(&ctx.token),
                &ctx.device_id,
                &RelayTicketRequest {
                    viewer_candidates: Vec::new(),
                    guest_token: None,
                },
            )
            .await?;
        let iroh_config = build_iroh_connect_config(
            &ticket_resp,
            ctx.iroh_endpoint_id.as_deref(),
            ctx.iroh_relay_url.as_deref(),
            &ctx.iroh_direct_addrs,
        )?;
        let effective_pairing = match non_empty_trimmed(ticket_resp.pairing_code.as_deref()) {
            Some(code) => Pairing::parse(&code).unwrap_or(pairing),
            None => pairing,
        };
        ViewerSession::connect_with_iroh_fallback(
            &[],
            effective_pairing,
            stream_preference,
            Some(iroh_config),
        )
        .await
    }
    .await;

    match (relay_result, direct_err) {
        (Ok(session), _) => Ok(session),
        (Err(relay_err), Some(direct_err)) => Err(anyhow!(
            "{} (iroh relay fallback unavailable: {})",
            format_error_chain_dedup(&direct_err),
            format_error_chain_dedup(&relay_err),
        )),
        (Err(relay_err), None) => Err(anyhow!("{}", format_error_chain_dedup(&relay_err))),
    }
}

impl Connection {
    #[allow(dead_code)]
    pub fn start_with_stream_preference(
        address: SocketAddrV4,
        pairing: Pairing,
        stream_preference: StreamPreference,
        wake: Arc<Notify>,
        #[cfg(target_os = "windows")] device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<Self> {
        Self::start_with_stream_preference_and_relay(
            address,
            pairing,
            stream_preference,
            None,
            wake,
            #[cfg(target_os = "windows")]
            device,
        )
    }

    pub fn start_with_stream_preference_and_relay(
        address: SocketAddrV4,
        pairing: Pairing,
        stream_preference: StreamPreference,
        relay_fallback: Option<RelayFallbackContext>,
        wake: Arc<Notify>,
        #[cfg(target_os = "windows")] device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<Self> {
        Self::start_with_direct_sink(
            address,
            pairing,
            stream_preference,
            relay_fallback,
            wake,
            None,
            #[cfg(target_os = "windows")]
            device,
        )
    }

    pub fn start_with_direct_sink(
        address: SocketAddrV4,
        pairing: Pairing,
        mut stream_preference: StreamPreference,
        relay_fallback: Option<RelayFallbackContext>,
        wake: Arc<Notify>,
        direct_frame_sink: Option<DirectFrameSink>,
        #[cfg(target_os = "windows")] device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<Self> {
        stream_preference.supported_codecs = codec::viewer_supported_codec_mask();
        stream_preference.hdr = stream_preference.hdr && codec::supports_hdr_decode();
        let codec_preference = stream_preference.codec;
        let (sink, mut commands) = command_channel();
        let gamepad_sink = sink.clone();
        let (events, receiver) = channel();
        let present_queue = Arc::new(Mutex::new(PresentQueue::new(60)));
        let worker_present_queue = present_queue.clone();
        let stats = Arc::new(Mutex::new(ViewerStats::new()));
        let worker_stats = stats.clone();
        let telemetry = Arc::new(LiveViewerMetrics::new());
        let worker_telemetry = telemetry.clone();
        let rtt_us = Arc::new(AtomicU64::new(0));
        let worker_rtt = rtt_us.clone();
        let target_fps = Arc::new(AtomicU16::new(60));
        let worker_target_fps = target_fps.clone();
        let audio_muted = Arc::new(AtomicBool::new(false));
        let worker_audio_muted = audio_muted.clone();
        let frame_pacing = Arc::new(AtomicU8::new(FramePacingMode::default().as_u8()));
        let worker_frame_pacing = frame_pacing.clone();
        let worker_wake = wake.clone();
        let connected_gamepads = Arc::new(AtomicU8::new(0));
        let worker_gamepads = connected_gamepads.clone();
        let replay_dvr = Arc::new(crate::replay_dvr::ReplayDvr::new(
            remoters_core::replay::ReplayDurationPreset::default(),
        ));
        let worker_replay_dvr = replay_dvr.clone();
        let (stop, mut stopped) = oneshot::channel();
        thread::Builder::new()
            .name("lan-viewer".into())
            .spawn(move || {
                let result = (|| {
                    Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()?
                        .block_on(async {
                            let mut session = tokio::select! {
                                _ = &mut stopped => return Ok(()),
                                session = connect_viewer_with_optional_relay(
                                    address,
                                    pairing,
                                    stream_preference,
                                    relay_fallback,
                                ) => session?,
                            };
                            let can_control = session.can_control();
                            let _ = events.send(Event::Ready(can_control));
                            worker_wake.notify_one();
                            let _gamepad_reader = can_control
                                .then(|| {
                                    let count_wake = worker_wake.clone();
                                    crate::gamepad::GamepadReader::start(
                                        worker_gamepads.clone(),
                                        move |_| count_wake.notify_one(),
                                        move |state| gamepad_sink.try_send_gamepad(state),
                                    )
                                })
                                .transpose()?;
                            let _viewer_debug_http =
                                crate::webrtc_http::start_viewer_debug_server();
                            let _viewer_debug_guard = ViewerDebugClearGuard;
                            let result = tokio::select! {
                                _ = &mut stopped => Ok(()),
                                result = run(
                                    address,
                                    &mut session,
                                    &mut commands,
                                    &events,
                                    worker_present_queue,
                                    worker_wake.clone(),
                                    worker_stats,
                                    worker_telemetry,
                                    worker_rtt,
                                    worker_target_fps,
                                    worker_audio_muted,
                                    worker_frame_pacing,
                                    worker_replay_dvr,
                                    direct_frame_sink,
                                    codec_preference,
                                    #[cfg(target_os = "windows")]
                                    device,
                                ) => result,
                            };
                            drop(_gamepad_reader);
                            session.disconnect().await;
                            result
                        })
                })();
                let _ = events.send(Event::Closed(result));
                worker_wake.notify_one();
            })?;
        Ok(Self {
            sink,
            events: receiver,
            present_queue,
            wake,
            stats,
            telemetry,
            rtt_us,
            target_fps,
            audio_muted,
            frame_pacing,
            connected_gamepads,
            last_presented_encoded_bytes: AtomicUsize::new(0),
            replay_dvr,
            next_transfer_id: AtomicU64::new(1),
            active_transfer_cancel: Mutex::new(None),
            _stop: stop,
        })
    }

    pub fn new_detached(wake: Arc<Notify>) -> Self {
        let (sink, _commands) = command_channel();
        let (_events, receiver) = channel();
        let (stop, _stopped) = oneshot::channel();
        Self {
            sink,
            events: receiver,
            present_queue: Arc::new(Mutex::new(PresentQueue::new(60))),
            wake,
            stats: Arc::new(Mutex::new(ViewerStats::new())),
            telemetry: Arc::new(LiveViewerMetrics::new()),
            rtt_us: Arc::new(AtomicU64::new(0)),
            target_fps: Arc::new(AtomicU16::new(60)),
            audio_muted: Arc::new(AtomicBool::new(false)),
            frame_pacing: Arc::new(AtomicU8::new(FramePacingMode::default().as_u8())),
            connected_gamepads: Arc::new(AtomicU8::new(0)),
            last_presented_encoded_bytes: AtomicUsize::new(0),
            replay_dvr: Arc::new(crate::replay_dvr::ReplayDvr::new(
                remoters_core::replay::ReplayDurationPreset::default(),
            )),
            next_transfer_id: AtomicU64::new(1),
            active_transfer_cancel: Mutex::new(None),
            _stop: stop,
        }
    }

    pub fn replay_dvr(&self) -> &Arc<crate::replay_dvr::ReplayDvr> {
        &self.replay_dvr
    }

    #[allow(dead_code)]
    pub fn connected_gamepads(&self) -> u8 {
        self.connected_gamepads.load(Ordering::Acquire)
    }

    pub fn set_audio_muted(&self, muted: bool) {
        self.audio_muted.store(muted, Ordering::Release);
    }

    pub fn set_frame_pacing(&self, mode: FramePacingMode) {
        self.frame_pacing.store(mode.as_u8(), Ordering::Release);
        self.wake.notify_one();
    }

    #[allow(dead_code)]
    pub fn frame_pacing(&self) -> FramePacingMode {
        FramePacingMode::from_u8(self.frame_pacing.load(Ordering::Acquire))
    }

    pub fn has_pending_frames(&self) -> bool {
        self.present_queue.lock().unwrap().has_pending()
    }

    pub fn take_frame_for_vsync(&self) -> (Option<VideoFrame>, bool) {
        let now = Instant::now();
        let mode = FramePacingMode::from_u8(self.frame_pacing.load(Ordering::Acquire));
        let (presented, pacer_dropped, keep_armed, depth, target_frames) = {
            let mut queue = self.present_queue.lock().unwrap();
            let (frame, dropped, keep_armed) = queue.pop_for_vsync(mode, now);
            (
                frame,
                dropped,
                keep_armed,
                queue.len(),
                queue.target_frames(mode),
            )
        };
        if pacer_dropped > 0 {
            self.telemetry.record_pacer_drop(pacer_dropped as u64);
            self.stats.lock().unwrap().record_drop(pacer_dropped as u64);
        }
        self.telemetry
            .record_present_queue_state(depth, target_frames);
        let Some(presented) = presented else {
            return (None, keep_armed);
        };
        let ui_handoff_wait = now.saturating_duration_since(presented.decoded_at);
        let queue_handoff_wait = presented.decode_queue_wait.saturating_add(ui_handoff_wait);
        let viewer_elapsed = now.saturating_duration_since(presented.received_at);
        let rtt = Duration::from_micros(self.rtt_us.load(Ordering::Relaxed));
        self.stats
            .lock()
            .unwrap()
            .record_present(ui_handoff_wait, rtt);
        self.telemetry.record_queue_wait(queue_handoff_wait);
        self.telemetry
            .record_e2e(presented.host_latency_us, rtt, viewer_elapsed);
        self.telemetry
            .record_present_interval(now, self.target_fps.load(Ordering::Relaxed));
        self.telemetry.record_present();
        self.last_presented_encoded_bytes
            .store(presented.encoded_bytes, Ordering::Relaxed);
        (Some(presented.frame), keep_armed)
    }

    pub fn last_presented_encoded_bytes(&self) -> usize {
        self.last_presented_encoded_bytes.load(Ordering::Relaxed)
    }

    pub fn telemetry(&self) -> SessionTelemetry {
        self.telemetry.snapshot()
    }

    #[must_use]
    pub fn input(&self, event: Input) -> bool {
        self.sink.send(Command::Input(event))
    }

    pub fn send_clipboard(&self, data: ClipboardData) {
        let _ = self.sink.send(Command::Clipboard(data));
    }

    pub(crate) fn send_clipboard_and_paste(
        &self,
        text: String,
        paste_mod_vk: u16,
        runtime: &tokio::runtime::Handle,
    ) {
        let _ = self
            .sink
            .send(Command::Clipboard(ClipboardData::Text(text)));
        let sink = self.sink.clone();
        runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            enqueue_paste_shortcut(&sink, paste_mod_vk);
        });
    }

    pub fn send_clipboard_files(&self, files: Vec<(String, PathBuf)>) -> u64 {
        let transfer_id = self.next_transfer_id.fetch_add(1, Ordering::Relaxed);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        *self
            .active_transfer_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((transfer_id, cancel_flag.clone(), cancel_notify.clone()));
        let _ = self.sink.send(Command::SendClipboardFiles {
            transfer_id,
            files,
            cancel_flag,
            cancel_notify,
        });
        transfer_id
    }

    pub fn send_files(&self, files: Vec<(String, PathBuf)>, drop_point: Option<(f32, f32)>) -> u64 {
        let transfer_id = self.next_transfer_id.fetch_add(1, Ordering::Relaxed);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(Notify::new());
        *self
            .active_transfer_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((transfer_id, cancel_flag.clone(), cancel_notify.clone()));
        let _ = self.sink.send(Command::SendFiles {
            transfer_id,
            files,
            drop_point,
            cancel_flag,
            cancel_notify,
        });
        transfer_id
    }

    pub fn cancel_active_transfer(&self) -> bool {
        let guard = self
            .active_transfer_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, flag, notify)) = guard.as_ref() {
            flag.store(true, Ordering::Release);
            notify.notify_waiters();
            true
        } else {
            false
        }
    }

    pub fn clear_transfer_cancel(&self, transfer_id: u64) {
        let mut guard = self
            .active_transfer_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.as_ref().is_some_and(|(id, _, _)| *id == transfer_id) {
            *guard = None;
        }
    }

    #[allow(dead_code)]
    pub fn set_bitrate_mbps(&self, mbps: Option<u16>) {
        let _ = self
            .sink
            .send(Command::SetBitrate(mbps.map(|m| m.clamp(5, 150))));
    }

    pub fn set_host_cursor_embedded(&self, embedded: bool) {
        let _ = self.sink.send(Command::SetHostCursorEmbedded(embedded));
    }

    pub fn request_keyframe(&self) {
        let _ = self.sink.send(Command::RequestKeyframe);
    }

    pub fn switch_display(&self, display_id: String) {
        let _ = self.sink.send(Command::SwitchDisplay(display_id));
    }

    pub fn send_kvm(&self, message: remoters_core::KvmControlMessage) {
        let _ = self.sink.send(Command::SendKvm(message));
    }

    pub fn set_mic_enabled(&self, enabled: bool) {
        let _ = self.sink.send(Command::SetMicEnabled(enabled));
    }

    pub fn send_coherence_command(&self, command: CoherenceViewerCommand) {
        let _ = self.sink.send(Command::Coherence(command));
    }
}

struct ViewerDebugClearGuard;

impl Drop for ViewerDebugClearGuard {
    fn drop(&mut self) {
        crate::debug::clear_viewer_session();
    }
}

fn should_disable_codec_on_decode_error(
    preference: CodecPreference,
    active_codec: Codec,
    decoded_any_frame_for_codec: bool,
) -> bool {
    preference == CodecPreference::Auto
        && active_codec != Codec::H264
        && !decoded_any_frame_for_codec
}

#[allow(clippy::too_many_arguments)]
async fn run(
    peer_address: SocketAddrV4,
    session: &mut ViewerSession,
    commands: &mut CommandReceiver,
    events: &Sender<Event>,
    present_queue: Arc<Mutex<PresentQueue<PresentedFrame>>>,
    wake: Arc<Notify>,
    stats: Arc<Mutex<ViewerStats>>,
    telemetry: Arc<LiveViewerMetrics>,
    rtt_us: Arc<AtomicU64>,
    target_fps: Arc<AtomicU16>,
    audio_muted: Arc<AtomicBool>,
    frame_pacing: Arc<AtomicU8>,
    replay_dvr: Arc<crate::replay_dvr::ReplayDvr>,
    direct_frame_sink: Option<DirectFrameSink>,
    codec_preference: CodecPreference,
    #[cfg(target_os = "windows")] device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
) -> Result<()> {
    let format = session.format();
    replay_dvr.set_format(format);
    telemetry.set_format(format);
    target_fps.store(format.frames_per_second, Ordering::Relaxed);
    present_queue
        .lock()
        .unwrap()
        .set_target_fps(format.frames_per_second);
    let initial_transport = session.transport_stats();
    rtt_us.store(initial_transport.rtt.as_micros() as u64, Ordering::Relaxed);
    telemetry.record_transport(initial_transport);
    let audio_replay_dvr = replay_dvr.clone();
    let audio_task = session.take_audio_receiver().map(|mut audio_rx| {
        tokio::spawn(async move {
            // Initialize audio playback off the session setup path so a stalled output device
            // (e.g. DisplayPort audio hanging for ~10s) never delays the first video frame.
            let Ok(player) =
                tokio::task::spawn_blocking(move || crate::audio::AudioPlayer::new(audio_muted))
                    .await
            else {
                return;
            };
            while audio_rx.try_recv().is_ok() {}
            while let Some(frame) = audio_rx.recv().await {
                audio_replay_dvr.record_audio_pcm(&frame);
                player.push_frame(&frame);
            }
        })
    });
    let mut aux_rx = session
        .take_aux_receiver()
        .context("Missing viewer auxiliary receiver.")?;
    let mut aux_open = true;
    let aux_tx = session.aux_sender();
    let decode_queue = Arc::new(DecodeQueue::<(ReceivedFrame, Instant)>::new(
        DECODE_QUEUE_CAPACITY,
    ));

    let decoder_queue = decode_queue.clone();
    let decode_present_queue = present_queue.clone();
    let decode_wake = wake.clone();
    let decode_stats = stats.clone();
    let decode_telemetry = telemetry.clone();
    let decode_pacing = frame_pacing.clone();
    let decode_rtt_us = rtt_us.clone();
    let decode_target_fps = target_fps.clone();
    let decoder_thread =
        thread::Builder::new()
            .name("video-decoder".into())
            .spawn(move || -> Result<()> {
                let _close_guard = DecodeQueueCloseGuard(decoder_queue.clone());
                #[cfg(target_os = "macos")]
                let mut decoder = Decoder::with_format(format);
                #[cfg(target_os = "windows")]
                let mut decoder = Decoder::with_format(device, format);
                #[cfg(target_os = "linux")]
                let mut decoder = Decoder::with_format(format);

                let stream_start = Instant::now();
                let last_attempted_codec = std::cell::Cell::new(None::<Codec>);
                let decoded_any_for_codec = std::cell::Cell::new(None::<Codec>);
                let active_format = std::cell::Cell::new(format);
                let publish_decoded = |codec: Codec,
                                       hdr: bool,
                                       decoded: VideoFrame,
                                       received_at: Instant,
                                       decode_queue_wait: Duration,
                                       host_latency_us: u32,
                                       encoded_bytes: usize,
                                       elapsed: Duration| {
                    decoded_any_for_codec.set(Some(codec));
                    let mut current_format = active_format.get();
                    if current_format.codec != codec || current_format.hdr != hdr {
                        current_format.codec = codec;
                        current_format.hdr = hdr;
                        active_format.set(current_format);
                        decode_telemetry.set_format(current_format);
                    }
                    decode_telemetry.record_decode(elapsed);
                    if let (Ok(w), Ok(h)) =
                        (u16::try_from(decoded.width), u16::try_from(decoded.height))
                    {
                        decode_telemetry.set_dimensions(w, h);
                    }
                    let now = Instant::now();
                    if let Some(ref sink) = direct_frame_sink {
                        let viewer_elapsed = now.saturating_duration_since(received_at);
                        let rtt = Duration::from_micros(decode_rtt_us.load(Ordering::Relaxed));
                        decode_telemetry.record_queue_wait(decode_queue_wait);
                        decode_telemetry.record_e2e(host_latency_us, rtt, viewer_elapsed);
                        decode_telemetry.record_present_interval(
                            now,
                            decode_target_fps.load(Ordering::Relaxed),
                        );
                        decode_telemetry.record_present();
                        decode_telemetry.record_present_queue_state(0, 1);
                        decode_stats.lock().unwrap().record_decode(elapsed, true);
                        let ts_us = now.saturating_duration_since(stream_start).as_micros() as u64;
                        sink(decoded, encoded_bytes, ts_us);
                        return;
                    }
                    let presented = PresentedFrame {
                        frame: decoded,
                        received_at,
                        decode_queue_wait,
                        decoded_at: now,
                        host_latency_us,
                        encoded_bytes,
                    };
                    let mode = FramePacingMode::from_u8(decode_pacing.load(Ordering::Acquire));
                    let (pacer_dropped, depth, target_frames) = {
                        let mut queue = decode_present_queue.lock().unwrap();
                        let (dropped, _) = queue.push(presented, mode, now);
                        (dropped, queue.len(), queue.target_frames(mode))
                    };
                    if pacer_dropped > 0 {
                        decode_telemetry.record_pacer_drop(pacer_dropped as u64);
                        decode_stats
                            .lock()
                            .unwrap()
                            .record_drop(pacer_dropped as u64);
                    }
                    decode_telemetry.record_present_queue_state(depth, target_frames);
                    decode_wake.notify_one();
                    decode_stats.lock().unwrap().record_decode(elapsed, true);
                };

                #[cfg(target_os = "macos")]
                const MACOS_MAX_ASYNC_IN_FLIGHT: usize = 4;

                #[cfg(target_os = "macos")]
                struct InFlightDecode {
                    codec: Codec,
                    hdr: bool,
                    received_at: Instant,
                    decode_queue_wait: Duration,
                    submitted_at: Instant,
                    host_latency_us: u32,
                    encoded_bytes: usize,
                }

                #[cfg(target_os = "macos")]
                let mut active_codec: Option<Codec> = None;

                #[cfg(target_os = "macos")]
                let mut in_flight: VecDeque<InFlightDecode> =
                    VecDeque::with_capacity(MACOS_MAX_ASYNC_IN_FLIGHT);

                #[cfg(target_os = "macos")]
                let flush_in_flight = |decoder: &mut Decoder,
                                       in_flight: &mut VecDeque<InFlightDecode>|
                 -> Result<()> {
                    let drained = decoder.flush()?;
                    let now = Instant::now();
                    if in_flight.len() > drained.len() {
                        let skipped = in_flight.len() - drained.len();
                        for meta in in_flight.drain(..skipped) {
                            let elapsed = now.saturating_duration_since(meta.submitted_at);
                            decode_telemetry.record_decode(elapsed);
                            decode_stats.lock().unwrap().record_decode(elapsed, false);
                        }
                    }
                    for decoded in drained {
                        let Some(meta) = in_flight.pop_front() else {
                            break;
                        };
                        let elapsed = now.saturating_duration_since(meta.submitted_at);
                        publish_decoded(
                            meta.codec,
                            meta.hdr,
                            decoded,
                            meta.received_at,
                            meta.decode_queue_wait,
                            meta.host_latency_us,
                            meta.encoded_bytes,
                            elapsed,
                        );
                    }
                    in_flight.clear();
                    Ok(())
                };

                let outcome: Result<()> = (|| {
                    while let Some(((frame, received_at), flushed)) =
                        decoder_queue.pop_blocking(&decode_pacing)
                    {
                        last_attempted_codec.set(Some(frame.codec));
                        if flushed > 0 {
                            decode_telemetry.record_decode_queue_drop(flushed as u64);
                            decode_stats.lock().unwrap().record_drop(flushed as u64);
                        }
                        #[cfg(target_os = "macos")]
                        if !in_flight.is_empty()
                            && (active_codec != Some(frame.codec)
                                || may_reset_vt_session(frame.codec, &frame.bytes))
                        {
                            flush_in_flight(&mut decoder, &mut in_flight)?;
                        }
                        let host_latency_us = frame.host_latency_us;
                        let encoded_bytes = frame.bytes.len();
                        let started = Instant::now();
                        let decode_queue_wait = started.saturating_duration_since(received_at);

                        #[cfg(target_os = "macos")]
                        {
                            if !has_picture_payload(frame.codec, &frame.bytes) {
                                let elapsed = started.elapsed();
                                decode_telemetry.record_decode(elapsed);
                                decode_stats.lock().unwrap().record_decode(elapsed, false);
                                if !in_flight.is_empty() && decoder_queue.is_empty() {
                                    flush_in_flight(&mut decoder, &mut in_flight)?;
                                }
                            } else if active_codec != Some(frame.codec)
                                || (in_flight.is_empty() && decoder_queue.is_empty())
                            {
                                let decoded = decoder.decode(&frame)?;
                                let elapsed = started.elapsed();
                                if let Some(decoded) = decoded {
                                    active_codec = Some(frame.codec);
                                    publish_decoded(
                                        frame.codec,
                                        frame.hdr,
                                        decoded,
                                        received_at,
                                        decode_queue_wait,
                                        host_latency_us,
                                        encoded_bytes,
                                        elapsed,
                                    );
                                } else {
                                    decode_telemetry.record_decode(elapsed);
                                    decode_stats.lock().unwrap().record_decode(elapsed, false);
                                }
                            } else {
                                decoder.submit_async(&frame)?;
                                in_flight.push_back(InFlightDecode {
                                    codec: frame.codec,
                                    hdr: frame.hdr,
                                    received_at,
                                    decode_queue_wait,
                                    submitted_at: started,
                                    host_latency_us,
                                    encoded_bytes,
                                });
                                if decoder_queue.is_empty() {
                                    flush_in_flight(&mut decoder, &mut in_flight)?;
                                } else {
                                    while let Some(decoded) = decoder.try_recv_decoded()? {
                                        let Some(meta) = in_flight.pop_front() else {
                                            break;
                                        };
                                        let elapsed = meta.submitted_at.elapsed();
                                        publish_decoded(
                                            meta.codec,
                                            meta.hdr,
                                            decoded,
                                            meta.received_at,
                                            meta.decode_queue_wait,
                                            meta.host_latency_us,
                                            meta.encoded_bytes,
                                            elapsed,
                                        );
                                    }
                                    if in_flight.len() >= MACOS_MAX_ASYNC_IN_FLIGHT {
                                        flush_in_flight(&mut decoder, &mut in_flight)?;
                                    }
                                }
                            }
                        }

                        #[cfg(not(target_os = "macos"))]
                        {
                            let decoded = decoder.decode(&frame)?;
                            let elapsed = started.elapsed();
                            if let Some(decoded) = decoded {
                                publish_decoded(
                                    frame.codec,
                                    frame.hdr,
                                    decoded,
                                    received_at,
                                    decode_queue_wait,
                                    host_latency_us,
                                    encoded_bytes,
                                    elapsed,
                                );
                            } else {
                                decode_telemetry.record_decode(elapsed);
                                decode_stats.lock().unwrap().record_decode(elapsed, false);
                            }
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if !in_flight.is_empty() {
                        let _ = flush_in_flight(&mut decoder, &mut in_flight);
                    }
                    Ok(())
                })();
                if let Err(ref err) = outcome
                    && let Some(failed_codec) = last_attempted_codec.get()
                    && should_disable_codec_on_decode_error(
                        codec_preference,
                        failed_codec,
                        decoded_any_for_codec.get() == Some(failed_codec),
                    )
                    && codec::mark_viewer_decode_codec_unsupported(failed_codec)
                {
                    eprintln!(
                        "Viewer {failed_codec:?} decoder failed before first frame ({err:#}); disabling {failed_codec:?} for future Auto negotiations"
                    );
                }
                outcome
            })?;

    let mut stats_tick = tokio::time::interval(Duration::from_millis(250));
    stats_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut replay_kf_tick = tokio::time::interval(Duration::from_secs(2));
    replay_kf_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_cursor: Option<CursorUpdate> = None;
    let mut mic_capture: Option<crate::audio::MicCapture> = None;
    let mut mic_generation: u64 = 0;
    let (mic_init_tx, mut mic_init_rx) = tokio::sync::mpsc::channel::<(
        u64,
        std::result::Result<crate::audio::MicCapture, MicStatusError>,
    )>(4);
    let loop_result: Result<()> = loop {
        let can_recv_video = decode_queue.has_space();
        tokio::select! {
            biased;
            mic_ready = mic_init_rx.recv() => {
                if let Some((generation, outcome)) = mic_ready {
                    match outcome {
                        Ok(capture) => {
                            if generation == mic_generation {
                                mic_capture = Some(capture);
                                let _ = events.send(Event::MicStatus {
                                    enabled: true,
                                    error: None,
                                });
                                wake.notify_one();
                            } else {
                                drop(capture);
                                let aux = aux_tx.clone();
                                tokio::spawn(async move {
                                    let _ = aux.send_mic_state(false).await;
                                });
                            }
                        }
                        Err(error) => {
                            if generation == mic_generation {
                                mic_capture = None;
                                let _ = events.send(Event::MicStatus {
                                    enabled: false,
                                    error: Some(error),
                                });
                                wake.notify_one();
                            }
                        }
                    }
                }
            }
            command = commands.recv() => {
                match command {
                    Some(Command::Input(input)) => {
                        if let Err(error) = session.input(input).await {
                            break Err(error);
                        }
                    }
                    Some(Command::SetBitrate(mbps)) => {
                        if let Err(error) = session.set_bitrate_mbps(mbps).await {
                            break Err(error);
                        }
                    }
                    Some(Command::RequestKeyframe) => {
                        let _ = session.request_keyframe().await;
                    }
                    Some(Command::SetHostCursorEmbedded(embedded)) => {
                        let aux = aux_tx.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_cursor_mode(embedded).await;
                        });
                    }
                    Some(Command::SwitchDisplay(display_id)) => {
                        let aux = aux_tx.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_switch_display(display_id).await;
                        });
                    }
                    Some(Command::SendKvm(message)) => {
                        let aux = aux_tx.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_kvm(&message).await;
                        });
                    }
                    Some(Command::SetMicEnabled(enabled)) => {
                        mic_generation = mic_generation.wrapping_add(1);
                        let generation = mic_generation;
                        if !enabled {
                            drop(mic_capture.take());
                            aux_tx.clear_mic_queue();
                            let aux = aux_tx.clone();
                            tokio::spawn(async move {
                                let _ = aux.send_mic_state(false).await;
                            });
                            let _ = events.send(Event::MicStatus {
                                enabled: false,
                                error: None,
                            });
                            wake.notify_one();
                        } else if !session.can_control() {
                            drop(mic_capture.take());
                            let _ = events.send(Event::MicStatus {
                                enabled: false,
                                error: Some(MicStatusError::ViewOnly),
                            });
                            wake.notify_one();
                        } else {
                            drop(mic_capture.take());
                            let aux = aux_tx.clone();
                            let tx = mic_init_tx.clone();
                            tokio::spawn(async move {
                                let send_aux = aux.clone();
                                let sink: crate::audio::MicFrameSink = Arc::new(move |frame| {
                                    let _ = send_aux.send_mic_audio(frame);
                                });
                                let started = tokio::task::spawn_blocking(move || {
                                    crate::audio::MicCapture::start(sink)
                                })
                                .await;
                                let outcome = match started {
                                    Ok(Ok(capture)) => match aux.send_mic_state(true).await {
                                        Ok(()) => Ok(capture),
                                        Err(_) => {
                                            drop(capture);
                                            aux.clear_mic_queue();
                                            Err(MicStatusError::Rejected)
                                        }
                                    },
                                    Ok(Err(crate::audio::MicError::PermissionDenied)) => {
                                        Err(MicStatusError::PermissionDenied)
                                    }
                                    Ok(Err(crate::audio::MicError::NoDevice)) => {
                                        Err(MicStatusError::NoDevice)
                                    }
                                    Ok(Err(crate::audio::MicError::Unavailable(detail))) => {
                                        Err(MicStatusError::Unavailable(detail))
                                    }
                                    Err(err) => Err(MicStatusError::Unavailable(format!(
                                        "Microphone initialization failed: {err}"
                                    ))),
                                };
                                let _ = tx.send((generation, outcome)).await;
                            });
                        }
                    }
                    Some(Command::Clipboard(data)) => {
                        let aux = aux_tx.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_clipboard(&data).await;
                        });
                    }
                    Some(Command::Coherence(cmd)) => {
                        let aux = aux_tx.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_coherence_command(&cmd).await;
                        });
                    }
                    Some(Command::SendClipboardFiles {
                        transfer_id,
                        files,
                        cancel_flag,
                        cancel_notify,
                    }) => {
                        let aux = aux_tx.clone();
                        let events = events.clone();
                        let wake = wake.clone();
                        tokio::spawn(async move {
                            run_file_batch_transfer(
                                aux,
                                transfer_id,
                                FileTransferPurpose::Clipboard,
                                files,
                                cancel_flag,
                                cancel_notify,
                                events,
                                wake,
                            )
                            .await;
                        });
                    }
                    Some(Command::SendFiles {
                        transfer_id,
                        files,
                        drop_point,
                        cancel_flag,
                        cancel_notify,
                    }) => {
                        let aux = aux_tx.clone();
                        let events = events.clone();
                        let wake = wake.clone();
                        tokio::spawn(async move {
                            run_file_batch_transfer(
                                aux,
                                transfer_id,
                                FileTransferPurpose::Drop { point: drop_point },
                                files,
                                cancel_flag,
                                cancel_notify,
                                events,
                                wake,
                            )
                            .await;
                        });
                    }
                    None => break Ok(()),
                }
            }
            aux = aux_rx.recv(), if aux_open => {
                match aux {
                    Some(SessionAuxiliary::Clipboard(data)) => {
                        let _ = events.send(Event::Clipboard(data));
                        wake.notify_one();
                    }
                    Some(SessionAuxiliary::FileBatchReceived(batch)) => {
                        if matches!(batch.purpose, FileTransferPurpose::Clipboard) {
                            let top_paths = batch.top_level_paths();
                            let count = batch.files.len().max(top_paths.len());
                            if !top_paths.is_empty() {
                                let _ = events.send(Event::ClipboardFiles(top_paths));
                                let _ = events.send(Event::Transfer {
                                    message: crate::i18n::fmt_synced_clipboard_files(count),
                                    error: false,
                                    active: false,
                                });
                                wake.notify_one();
                            }
                        }
                    }
                    Some(SessionAuxiliary::Cursor(update)) => {
                        if last_cursor.as_ref() != Some(&update) {
                            last_cursor = Some(update.clone());
                            let _ = events.send(Event::Cursor(update));
                            wake.notify_one();
                        }
                    }
                    Some(SessionAuxiliary::StaticFrame(batch)) => {
                        let _ = events.send(Event::StaticFrame(batch));
                        wake.notify_one();
                    }
                    Some(SessionAuxiliary::Control(Control::HostDisplays {
                        displays,
                        active_id,
                    })) => {
                        let _ = events.send(Event::HostDisplays {
                            displays,
                            active_id,
                        });
                        wake.notify_one();
                    }
                    Some(SessionAuxiliary::Control(
                        Control::SwitchDisplay { .. } | Control::ControlStatus { .. },
                    )) => {}
                    Some(SessionAuxiliary::CoherenceEvent(coherence_event)) => {
                        let _ = events.send(Event::Coherence(coherence_event));
                        wake.notify_one();
                    }
                    Some(SessionAuxiliary::Kvm(message)) => {
                        let _ = events.send(Event::Kvm(message));
                        wake.notify_one();
                    }
                    Some(
                        SessionAuxiliary::FileReceived(_)
                        | SessionAuxiliary::HostCursorEmbedded(_)
                        | SessionAuxiliary::MicState(_)
                        | SessionAuxiliary::CoherenceCommand(_),
                    ) => {}
                    None => aux_open = false,
                }
            }
            has_space = decode_queue.wait_space(), if !can_recv_video => {
                if !has_space {
                    break Ok(());
                }
            }
            _ = replay_kf_tick.tick(), if replay_dvr.preset().is_enabled() => {
                let _ = session.request_keyframe().await;
            }
            _ = stats_tick.tick() => {
                let transport = session.transport_stats();
                rtt_us.store(transport.rtt.as_micros() as u64, Ordering::Relaxed);
                telemetry.record_transport(transport);
                let snap = telemetry.snapshot();
                let kf_reasons = session.keyframe_request_breakdown();
                let pacing = FramePacingMode::from_u8(frame_pacing.load(Ordering::Acquire));
                crate::debug::update_viewer_stats(crate::debug::ViewerDebugStats {
                    active: true,
                    uptime_ms: 0,
                    peer_addr: Some(peer_address.to_string()),
                    format: Some(crate::debug::DebugFormat::from_format(format)),
                    pacing_mode: pacing.label(),
                    fps: snap.fps,
                    video_mbps: snap.video_bps / 1_000_000.0,
                    net_rx_mbps: (snap.net_rx_bytes_per_sec * 8.0) / 1_000_000.0,
                    rtt_ms: snap.rtt_ms,
                    rtt_p95_ms: snap.rtt_p95_ms,
                    min_rtt_ms: session.min_rtt().map_or(0.0, |d| d.as_secs_f64() * 1000.0),
                    encode_ms: snap.encode_ms,
                    decode_ms: snap.decode_ms,
                    decode_p95_ms: snap.decode_p95_ms,
                    queue_ms: snap.queue_ms,
                    queue_p95_ms: snap.queue_p95_ms,
                    e2e_ms: snap.e2e_ms,
                    e2e_p95_ms: snap.e2e_p95_ms,
                    jitter_ms: snap.jitter_ms,
                    lost_packets: snap.lost_packets,
                    congestion_events: session.congestion_events(),
                    dropped_decode_queue: snap.dropped_decode_queue,
                    dropped_pacer: snap.dropped_pacer,
                    dropped_slot_overwrite: snap.dropped_slot_overwrite,
                    present_interval_p95_ms: snap.present_interval_p95_ms,
                    present_interval_max_ms: snap.present_interval_max_ms,
                    present_stutters: snap.present_stutters,
                    present_queue_depth: snap.present_queue_depth,
                    jitter_buffer_target_frames: snap.jitter_buffer_target_frames,
                    fec_recovered_frames: session.fec_recovered_frames(),
                    fec_erased_frames: session.fec_erased_frames(),
                    keyframe_requests: crate::debug::DebugKeyframeReasons {
                        output_full: kf_reasons.output_full,
                        reorder_timeout: kf_reasons.reorder_timeout,
                        fec_expired: kf_reasons.fec_expired,
                        fec_evicted: kf_reasons.fec_evicted,
                        stream_error: kf_reasons.stream_error,
                    },
                });
            }
            frame = session.recv(), if can_recv_video => {
                match frame {
                    Ok(Some(frame)) => {
                        telemetry.record_video_frame(frame.bytes.len());
                        let random_access = is_random_access_frame(frame.codec, &frame.bytes);
                        replay_dvr.record_video(&frame, random_access, format.width, format.height);
                        let mode = FramePacingMode::from_u8(frame_pacing.load(Ordering::Acquire));
                        let flushed =
                            decode_queue.push((frame, Instant::now()), random_access, mode);
                        if flushed > 0 {
                            telemetry.record_decode_queue_drop(flushed as u64);
                            stats.lock().unwrap().record_drop(flushed as u64);
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error),
                }
            }
        }
    };
    drop(mic_capture.take());
    replay_dvr.set_preset(remoters_core::replay::ReplayDurationPreset::Off);
    decode_queue.close();
    if let Some(task) = audio_task {
        task.abort();
        let _ = task.await;
    }
    let decode_result = decoder_thread
        .join()
        .unwrap_or_else(|_| Err(anyhow::anyhow!("The video decoder panicked.")));
    loop_result.and(decode_result)
}

async fn wait_cancelled(flag: &AtomicBool, notify: &Notify) {
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if flag.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_file_batch_transfer(
    aux: AuxSender,
    transfer_id: u64,
    purpose: FileTransferPurpose,
    files: Vec<(String, PathBuf)>,
    cancel_flag: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    events: Sender<Event>,
    wake: Arc<Notify>,
) {
    let is_clipboard = matches!(purpose, FileTransferPurpose::Clipboard);
    let drop_point = match purpose {
        FileTransferPurpose::Drop { point } => point,
        FileTransferPurpose::Clipboard => None,
    };
    let total_files = files.len();
    let labels: Vec<String> = files
        .iter()
        .map(|(rel, _)| rel.rsplit('/').next().unwrap_or(rel).to_string())
        .collect();

    let paths_for_sizes: Vec<PathBuf> = files.iter().map(|(_, p)| p.clone()).collect();
    let file_sizes: Vec<u64> = tokio::task::spawn_blocking(move || {
        paths_for_sizes
            .into_iter()
            .map(|p| std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0))
            .collect()
    })
    .await
    .unwrap_or_else(|_| vec![0; total_files]);

    let mut prefix_bytes = Vec::with_capacity(total_files);
    let mut total_batch_bytes = 0u64;
    for &size in &file_sizes {
        prefix_bytes.push(total_batch_bytes);
        total_batch_bytes = total_batch_bytes.saturating_add(size);
    }

    if cancel_flag.load(Ordering::Acquire) {
        let _ = events.send(Event::TransferFinished {
            transfer_id,
            message: Some(crate::i18n::tr().transfer_cancelled.into()),
            error: false,
        });
        wake.notify_one();
        return;
    }

    let started_at = Instant::now();
    let mut last_update = Instant::now() - Duration::from_secs(1);
    let mut last_file_index: Option<usize> = None;
    let showed_progress = Arc::new(AtomicBool::new(
        !is_clipboard || total_batch_bytes >= CLIPBOARD_PROGRESS_PILL_MIN_BYTES,
    ));
    let showed_progress_cb = showed_progress.clone();
    let cancel_cb = cancel_flag.clone();

    if showed_progress.load(Ordering::Acquire) {
        let first_label = labels.first().cloned().unwrap_or_else(|| "file".to_owned());
        let _ = events.send(Event::TransferProgress(TransferProgress {
            transfer_id,
            file_name: first_label,
            file_index: 1,
            total_files: total_files.max(1),
            bytes_sent: 0,
            total_bytes: total_batch_bytes,
            speed_bytes_per_sec: 0.0,
            is_clipboard,
        }));
        wake.notify_one();
    }

    let outcome = tokio::select! {
        biased;
        _ = wait_cancelled(&cancel_flag, &cancel_notify) => {
            Err(anyhow!("Transfer cancelled"))
        }
        res = aux.send_file_batch(purpose, &files, |file_index, total_count, sent, total| {
            if cancel_cb.load(Ordering::Acquire) {
                return;
            }
            let elapsed = started_at.elapsed();
            if !showed_progress_cb.load(Ordering::Acquire)
                && (total_batch_bytes >= CLIPBOARD_PROGRESS_PILL_MIN_BYTES
                    || elapsed >= CLIPBOARD_PROGRESS_PILL_MIN_ELAPSED)
            {
                showed_progress_cb.store(true, Ordering::Release);
            }
            if !showed_progress_cb.load(Ordering::Acquire) {
                return;
            }
            let file_changed = last_file_index != Some(file_index);
            if file_changed || sent == total || last_update.elapsed() >= Duration::from_millis(100) {
                last_update = Instant::now();
                last_file_index = Some(file_index);
                let prior = prefix_bytes.get(file_index).copied().unwrap_or(0);
                let batch_sent = prior.saturating_add(sent).min(total_batch_bytes.max(prior.saturating_add(total)));
                let batch_total = total_batch_bytes.max(batch_sent);
                let secs = elapsed.as_secs_f64();
                let speed = if secs >= 0.05 {
                    batch_sent as f64 / secs
                } else {
                    0.0
                };
                let label = labels
                    .get(file_index)
                    .cloned()
                    .unwrap_or_else(|| "file".to_owned());
                let _ = events.send(Event::TransferProgress(TransferProgress {
                    transfer_id,
                    file_name: label,
                    file_index: file_index + 1,
                    total_files: total_count.max(1),
                    bytes_sent: batch_sent,
                    total_bytes: batch_total,
                    speed_bytes_per_sec: speed,
                    is_clipboard,
                }));
                wake.notify_one();
            }
        }) => res,
    };

    let was_cancelled = cancel_flag.load(Ordering::Acquire);
    let visible = showed_progress.load(Ordering::Acquire);
    let finished = if was_cancelled {
        Event::TransferFinished {
            transfer_id,
            message: Some(crate::i18n::tr().transfer_cancelled.into()),
            error: false,
        }
    } else {
        match outcome {
            Ok(_) => Event::TransferFinished {
                transfer_id,
                message: if is_clipboard {
                    visible.then(|| crate::i18n::fmt_synced_clipboard_files(total_files))
                } else if drop_point.is_some() {
                    Some(crate::i18n::fmt_delivered_files_to_window(total_files))
                } else {
                    Some(crate::i18n::fmt_saved_files_to_downloads(total_files))
                },
                error: false,
            },
            Err(error) => Event::TransferFinished {
                transfer_id,
                message: if is_clipboard && !visible {
                    None
                } else {
                    Some(crate::i18n::fmt_transfer_failed(&format!("{error:#}")))
                },
                error: true,
            },
        }
    };
    let _ = events.send(finished);
    wake.notify_one();
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::AtomicU8,
        time::{Duration, Instant},
    };

    use remoters_core::{Button, GamepadState, Input, Point, video::Codec};

    use super::{
        BALANCED_TRIM_HYSTERESIS_VSYNCS, Command, DecodeQueue, FramePacingMode, FramePayloadSize,
        PresentQueue, STEADY_SURPLUS_TRIM_VSYNCS, command_channel, is_random_access_frame,
    };

    impl FramePayloadSize for u32 {
        fn encoded_bytes(&self) -> usize {
            0
        }
    }

    fn pt(x: u16, y: u16) -> Point {
        Point { x, y }
    }

    #[test]
    fn move_coalescing_collapses_high_rate_moves_without_flooding() {
        let (tx, rx) = command_channel();
        for i in 0..1000u16 {
            assert!(tx.send(Command::Input(Input::Move(pt(i, i.wrapping_mul(2))))));
        }
        let first = rx.try_recv().expect("latest move should be present");
        match first {
            Command::Input(Input::Move(at)) => assert_eq!(at, pt(999, 1998)),
            other => panic!("expected coalesced Move, got {other:?}"),
        }
        assert!(rx.try_recv().is_none());
    }

    #[test]
    fn move_coalescing_preserves_exact_ordering_around_clicks_keys_and_scroll() {
        let (tx, rx) = command_channel();
        // High-frequency moves before left button down
        assert!(tx.send(Command::Input(Input::Move(pt(10, 10)))));
        assert!(tx.send(Command::Input(Input::Move(pt(20, 20)))));
        assert!(tx.send(Command::Input(Input::Move(pt(30, 30)))));
        assert!(tx.send(Command::Input(Input::Button {
            at: pt(30, 30),
            button: Button::Left,
            down: true,
        })));
        // Drag moves before button up
        assert!(tx.send(Command::Input(Input::Move(pt(40, 40)))));
        assert!(tx.send(Command::Input(Input::Move(pt(50, 50)))));
        assert!(tx.send(Command::Input(Input::Button {
            at: pt(50, 50),
            button: Button::Left,
            down: false,
        })));
        // Moves before key & scroll
        assert!(tx.send(Command::Input(Input::Move(pt(60, 60)))));
        assert!(tx.send(Command::Input(Input::Move(pt(70, 70)))));
        assert!(tx.send(Command::Input(Input::Key {
            code: 0x41,
            down: true,
        })));
        assert!(tx.send(Command::Input(Input::Move(pt(80, 80)))));
        assert!(tx.send(Command::Input(Input::Scroll {
            at: pt(80, 80),
            vertical: -120,
            horizontal: 0,
        })));
        // Trailing moves with no following click
        assert!(tx.send(Command::Input(Input::Move(pt(90, 90)))));
        assert!(tx.send(Command::Input(Input::Move(pt(100, 100)))));

        let mut received = Vec::new();
        while let Some(Command::Input(input)) = rx.try_recv() {
            received.push(input);
        }

        assert_eq!(
            received,
            vec![
                Input::Move(pt(30, 30)),
                Input::Button {
                    at: pt(30, 30),
                    button: Button::Left,
                    down: true,
                },
                Input::Move(pt(50, 50)),
                Input::Button {
                    at: pt(50, 50),
                    button: Button::Left,
                    down: false,
                },
                Input::Move(pt(70, 70)),
                Input::Key {
                    code: 0x41,
                    down: true,
                },
                Input::Move(pt(80, 80)),
                Input::Scroll {
                    at: pt(80, 80),
                    vertical: -120,
                    horizontal: 0,
                },
                Input::Move(pt(100, 100)),
            ]
        );
    }

    #[test]
    fn move_coalescing_never_drops_buttons_under_1000hz_mouse_and_gamepad_load() {
        let (tx, rx) = command_channel();
        for i in 0..500u16 {
            assert!(tx.send(Command::Input(Input::Move(pt(i, i)))));
        }
        assert!(tx.try_send_gamepad(GamepadState {
            slot: 0,
            connected: true,
            buttons: GamepadState::A,
            ..GamepadState::default()
        }));
        for i in 500..1000u16 {
            assert!(tx.send(Command::Input(Input::Move(pt(i, i)))));
        }
        assert!(tx.send(Command::Input(Input::Button {
            at: pt(999, 999),
            button: Button::Right,
            down: true,
        })));

        let mut received = Vec::new();
        while let Some(Command::Input(input)) = rx.try_recv() {
            received.push(input);
        }

        // Gamepad does not fragment mouse moves; final move precedes button press.
        assert_eq!(received.len(), 3);
        assert!(matches!(received[0], Input::Gamepad(_)));
        assert_eq!(received[1], Input::Move(pt(999, 999)));
        assert_eq!(
            received[2],
            Input::Button {
                at: pt(999, 999),
                button: Button::Right,
                down: true,
            }
        );
    }

    #[test]
    fn decode_queue_flushes_obsolete_frames_on_keyframe_in_lowest_latency() {
        let queue = DecodeQueue::new(2);
        let mode_atomic = AtomicU8::new(FramePacingMode::LowestLatency.as_u8());
        assert!(queue.is_empty());

        assert_eq!(queue.push(1u32, false, FramePacingMode::LowestLatency), 0);
        assert!(!queue.is_empty());
        assert_eq!(queue.push(2u32, false, FramePacingMode::LowestLatency), 0);
        assert!(!queue.has_space());

        // Keyframe arrival flushes both obsolete P-frames immediately.
        assert_eq!(queue.push(3u32, true, FramePacingMode::LowestLatency), 2);
        assert!(queue.has_space());
        assert_eq!(queue.pop_blocking(&mode_atomic), Some((3, 0)));
        assert!(queue.is_empty());

        // Switching from Balanced to LowestLatency before pop reports drained frames too.
        assert_eq!(queue.push(4u32, false, FramePacingMode::Balanced), 0);
        assert_eq!(queue.push(5u32, true, FramePacingMode::Balanced), 0);
        assert_eq!(queue.pop_blocking(&mode_atomic), Some((5, 1)));
    }

    #[test]
    fn present_queue_preserves_sub_3ms_cadence_for_high_refresh_streams() {
        let mut queue = PresentQueue::<u32>::new(160);
        assert_eq!(queue.cadence, Duration::from_nanos(6_250_000));

        queue.set_target_fps(240);
        assert_eq!(queue.cadence, Duration::from_nanos(4_166_666));

        queue.set_target_fps(320);
        assert_eq!(queue.cadence, Duration::from_nanos(3_125_000));

        queue.set_target_fps(360);
        assert_eq!(queue.cadence, Duration::from_nanos(2_777_777));

        // Values above MAX_FPS clamp cleanly to 360 Hz rather than truncating.
        queue.set_target_fps(480);
        assert_eq!(queue.cadence, Duration::from_nanos(2_777_777));
    }

    #[test]
    fn present_queue_vsync_drains_cleanly_in_lowest_latency_and_adapts_in_balanced() {
        let t0 = Instant::now();
        let mut queue = PresentQueue::new(120);

        // LowestLatency: strict drain-to-latest (capacity 1) — frame 2 supersedes queued frame 1 so
        // the next vsync immediately presents the freshest frame with zero +1 backlog.
        assert_eq!(
            queue.push(1u32, FramePacingMode::LowestLatency, t0),
            (0, true)
        );
        assert_eq!(
            queue.push(
                2u32,
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(4)
            ),
            (1, false)
        );
        assert_eq!(
            queue.pop_for_vsync(
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(8)
            ),
            (Some(2), 0, false)
        );
        assert_eq!(
            queue.pop_for_vsync(
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(16)
            ),
            (None, 0, false)
        );

        // Burst of 3 frames before one vsync drains to the single latest frame (zero sticky +1 backlog).
        assert_eq!(
            queue.push(
                3u32,
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(24)
            ),
            (0, true)
        );
        assert_eq!(
            queue.push(
                4u32,
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(25)
            ),
            (1, false)
        );
        assert_eq!(
            queue.push(
                5u32,
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(26)
            ),
            (1, false)
        );
        assert_eq!(
            queue.pop_for_vsync(
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(33)
            ),
            (Some(5), 0, false)
        );
        assert_eq!(
            queue.pop_for_vsync(
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(41)
            ),
            (None, 0, false)
        );

        // Balanced mode: clean LAN maintains target=1 frame; repeated ~25 ms arrival clumps expand target to 3-4.
        let mut clean = PresentQueue::new(120);
        let mut t = t0;
        for seq in 0..10u32 {
            t += Duration::from_micros(8_333);
            clean.push(seq, FramePacingMode::Balanced, t);
            let _ = clean.pop_for_vsync(FramePacingMode::Balanced, t);
        }
        assert_eq!(clean.target_frames(FramePacingMode::Balanced), 1);

        let mut jittered = PresentQueue::new(120);
        // Empty pop enters priming state.
        assert_eq!(
            jittered.pop_for_vsync(FramePacingMode::Balanced, t0),
            (None, 0, false)
        );
        // Simulate repeated 32 ms inter-clump gaps followed by 4-frame bursts so arrival jitter
        // exceeds 23 ms and expands Balanced adaptive target to 3-4 frames.
        let mut jt = t0;
        for clump in 0..4u32 {
            jt += Duration::from_millis(35);
            for offset in 0..4u32 {
                let (dropped, _) = jittered.push(
                    clump * 10 + offset,
                    FramePacingMode::Balanced,
                    jt + Duration::from_millis(offset.into()),
                );
                assert_eq!(dropped, 0);
            }
            for v in 0..4u32 {
                let _ = jittered.pop_for_vsync(
                    FramePacingMode::Balanced,
                    jt + Duration::from_millis(8 * (v + 1) as u64),
                );
            }
        }
        let target = jittered.target_frames(FramePacingMode::Balanced);
        assert!(
            (3..=4).contains(&target),
            "expected Balanced adaptive target in 3..=4 for 20ms Wi-Fi jitter, got {target}"
        );

        // Re-enter priming, push 1 frame -> held briefly while priming (<28 ms), released once depth reaches target or prime wait elapses.
        assert_eq!(
            jittered.pop_for_vsync(FramePacingMode::Balanced, jt + Duration::from_millis(50)),
            (None, 0, false)
        );
        let prime_t = jt + Duration::from_millis(60);
        assert_eq!(
            jittered.push(100, FramePacingMode::Balanced, prime_t),
            (0, true)
        );
        assert_eq!(
            jittered.pop_for_vsync(
                FramePacingMode::Balanced,
                prime_t + Duration::from_millis(4)
            ),
            (None, 0, true)
        );
        assert_eq!(
            jittered.push(
                101,
                FramePacingMode::Balanced,
                prime_t + Duration::from_millis(6)
            ),
            (0, false)
        );
        assert_eq!(
            jittered.push(
                102,
                FramePacingMode::Balanced,
                prime_t + Duration::from_millis(8)
            ),
            (0, false)
        );
        assert_eq!(
            jittered.push(
                103,
                FramePacingMode::Balanced,
                prime_t + Duration::from_millis(10)
            ),
            (0, false)
        );
        // Either reaches target and releases oldest (100) cleanly with 0 drops or releases at max prime wait.
        let (first, dropped, keep) = jittered.pop_for_vsync(
            FramePacingMode::Balanced,
            prime_t + Duration::from_millis(12),
        );
        assert_eq!(first, Some(100));
        assert_eq!(dropped, 0);
        assert!(keep);

        // Switching back to LowestLatency immediately drains straight to the single latest frame (103).
        assert_eq!(
            jittered.pop_for_vsync(
                FramePacingMode::LowestLatency,
                prime_t + Duration::from_millis(20)
            ),
            (Some(103), 2, false)
        );
        assert_eq!(
            jittered.pop_for_vsync(
                FramePacingMode::LowestLatency,
                prime_t + Duration::from_millis(28)
            ),
            (None, 0, false)
        );

        // Periodic ~25ms pauses separated by ~100 clean frames stay remembered in Balanced mode.
        let mut periodic = PresentQueue::new(120);
        let mut pt_time = t0;
        for cycle in 0..3u32 {
            pt_time += Duration::from_millis(25);
            periodic.push(cycle * 1000, FramePacingMode::Balanced, pt_time);
            let _ = periodic.pop_for_vsync(FramePacingMode::Balanced, pt_time);
            for f in 1..=100u32 {
                pt_time += Duration::from_micros(8_333);
                periodic.push(cycle * 1000 + f, FramePacingMode::Balanced, pt_time);
                let _ = periodic.pop_for_vsync(FramePacingMode::Balanced, pt_time);
            }
        }
        let periodic_target = periodic.target_frames(FramePacingMode::Balanced);
        assert!(
            (2..=4).contains(&periodic_target),
            "expected Balanced target in 2..=4 for periodic 25ms Wi-Fi pauses, got {periodic_target}"
        );

        // Transient arrival clump up to target + 2 drains cleanly without dropping (< 6 vsyncs),
        // while sustained backlog >= 6 consecutive vsyncs trims smoothly by 1 frame.
        let mut hyst = PresentQueue::new(120);
        let mut ht = t0;
        for clump in 0..3u32 {
            ht += Duration::from_millis(24);
            for offset in 0..3u32 {
                hyst.push(
                    clump * 10 + offset,
                    FramePacingMode::Balanced,
                    ht + Duration::from_millis(offset.into()),
                );
            }
            for v in 0..3u32 {
                let _ = hyst.pop_for_vsync(
                    FramePacingMode::Balanced,
                    ht + Duration::from_millis(8 * (v + 1) as u64),
                );
            }
        }
        let hyst_target = hyst.target_frames(FramePacingMode::Balanced);
        assert!((2..=4).contains(&hyst_target));
        let clump_start = ht + Duration::from_millis(20);
        for i in 0..(hyst_target + 2) {
            let (dropped, _) = hyst.push(
                500 + i as u32,
                FramePacingMode::Balanced,
                clump_start + Duration::from_millis(i as u64),
            );
            assert_eq!(dropped, 0);
        }
        for i in 0..3 {
            let (frame, dropped, _) = hyst.pop_for_vsync(
                FramePacingMode::Balanced,
                clump_start + Duration::from_millis(8 * (i + 1) as u64),
            );
            assert_eq!(frame, Some(500 + i as u32));
            assert_eq!(dropped, 0, "transient clump should not trim immediately");
        }
        while hyst.has_pending() {
            let _ = hyst.pop_for_vsync(
                FramePacingMode::Balanced,
                clump_start + Duration::from_secs(1),
            );
        }
        let sus_t = clump_start + Duration::from_secs(2);
        for i in 0..(hyst_target + 2) {
            hyst.push(600 + i as u32, FramePacingMode::Balanced, sus_t);
        }
        let mut total_sustained_drops = 0usize;
        for v in 0..6u64 {
            // Keep queue length pinned at target + 2 across consecutive vsyncs.
            if v > 0 {
                hyst.push(
                    610 + v as u32,
                    FramePacingMode::Balanced,
                    sus_t + Duration::from_millis(8 * v),
                );
            }
            let (_, dropped, _) = hyst.pop_for_vsync(
                FramePacingMode::Balanced,
                sus_t + Duration::from_millis(8 * v + 1),
            );
            total_sustained_drops += dropped;
        }
        assert_eq!(
            total_sustained_drops, 1,
            "sustained backlog >= 6 vsyncs should trim once"
        );
    }

    #[test]
    fn present_queue_sustained_clock_skew_trims_cleanly_after_hysteresis() {
        let t0 = Instant::now();
        let mut queue = PresentQueue::<u32>::new(120);

        // Host slightly faster than local display: 120.05 Hz vs 119.95 Hz (+0.10 Hz skew).
        // One extra frame accumulates roughly every ~1,200 vsyncs (~10 s).
        let host_period_ns: u64 = 8_329_863;
        let vsync_period_ns: u64 = 8_336_807;

        let mut next_host_ns: u64 = 4_000_000;
        let mut next_frame_id: u32 = 1;
        let mut last_presented: u32 = 0;
        let mut drops_at_1500 = 0usize;
        let mut total_drops = 0usize;
        let mut max_queue_len = 0usize;

        for v in 1..=3_000u64 {
            let vsync_ns = v * vsync_period_ns;
            while next_host_ns <= vsync_ns {
                let (push_drops, _) = queue.push_with_size(
                    next_frame_id,
                    40_000,
                    FramePacingMode::Balanced,
                    t0 + Duration::from_nanos(next_host_ns),
                );
                assert_eq!(push_drops, 0);
                next_frame_id += 1;
                next_host_ns += host_period_ns;
            }
            max_queue_len = max_queue_len.max(queue.len());
            let (frame, dropped, _) = queue.pop_for_vsync(
                FramePacingMode::Balanced,
                t0 + Duration::from_nanos(vsync_ns),
            );
            let id = frame.expect("sustained positive skew should never underrun");
            assert!(
                id > last_presented,
                "presented frames must remain strictly chronological: {id} <= {last_presented}"
            );
            last_presented = id;
            total_drops += dropped;
            if v == 1_500 {
                drops_at_1500 = total_drops;
                assert!(
                    queue.len() <= 1,
                    "queue depth should settle back to <= 1 after drift trim, got {}",
                    queue.len()
                );
            }
        }

        assert_eq!(queue.target_frames(FramePacingMode::Balanced), 1);
        assert_eq!(
            drops_at_1500, 1,
            "first ~10s clock-skew wrap should trim cleanly by exactly 1 frame after hysteresis"
        );
        assert_eq!(
            total_drops, 2,
            "two ~10s clock-skew wraps over 25s should trim cleanly by 2 frames total"
        );
        assert!(
            max_queue_len <= 2,
            "clock-drift estimator should trim before backlog grows past target + 1 (max len {max_queue_len})"
        );

        // Matched clocks (120.00 Hz vs 120.00 Hz) with transient Wi-Fi arrival clumps must NOT
        // falsely trigger clock-drift trims once the jitter target adapts.
        let mut wifi = PresentQueue::<u32>::new(120);
        let step = Duration::from_micros(8_333);
        let mut t = t0;
        let mut seq = 1u32;
        // Teach jitter estimator ~24ms Wi-Fi clumps so target expands to >= 2.
        for _ in 0..3 {
            t += Duration::from_millis(24);
            for offset in 0..3u64 {
                wifi.push_with_size(
                    seq,
                    40_000,
                    FramePacingMode::Balanced,
                    t + Duration::from_millis(offset),
                );
                seq += 1;
            }
            for v in 0..3u64 {
                let _ = wifi.pop_for_vsync(
                    FramePacingMode::Balanced,
                    t + Duration::from_millis(8 * (v + 1)),
                );
            }
        }
        let wifi_target = wifi.target_frames(FramePacingMode::Balanced);
        assert!((2..=4).contains(&wifi_target));
        // Empty queue enters priming, fills to target, and pops once to exit priming cleanly
        // (steady-state pre-pop depth == wifi_target).
        assert_eq!(
            wifi.pop_for_vsync(FramePacingMode::Balanced, t + Duration::from_millis(40)),
            (None, 0, false)
        );
        t += Duration::from_millis(50);
        for _ in 0..wifi_target {
            wifi.push_with_size(seq, 40_000, FramePacingMode::Balanced, t);
            seq += 1;
            t += Duration::from_millis(1);
        }
        let (primed_frame, primed_drops, _) = wifi.pop_for_vsync(FramePacingMode::Balanced, t);
        assert!(primed_frame.is_some());
        assert_eq!(primed_drops, 0);

        let mut wifi_drops = 0usize;
        // Alternate normal 1:1 ticks with transient clumps (pushing queue depth briefly to
        // target + 1 / target + 2) balanced by matching stalls (zero net clock drift).
        for _ in 0..10 {
            for _ in 0..12 {
                t += step;
                wifi.push_with_size(seq, 40_000, FramePacingMode::Balanced, t);
                seq += 1;
                let (_, dropped, _) = wifi.pop_for_vsync(FramePacingMode::Balanced, t);
                wifi_drops += dropped;
            }
            // Transient arrival clump: 2 frames arrive on one vsync (depth -> target + 1)
            // for 2 vsyncs, then a 1-vsync stall restores depth to target.
            t += step;
            wifi.push_with_size(seq, 40_000, FramePacingMode::Balanced, t);
            seq += 1;
            wifi.push_with_size(
                seq,
                40_000,
                FramePacingMode::Balanced,
                t + Duration::from_micros(500),
            );
            seq += 1;
            let (_, d1, _) =
                wifi.pop_for_vsync(FramePacingMode::Balanced, t + Duration::from_millis(1));
            wifi_drops += d1;

            t += step;
            wifi.push_with_size(seq, 40_000, FramePacingMode::Balanced, t);
            seq += 1;
            let (_, d2, _) = wifi.pop_for_vsync(FramePacingMode::Balanced, t);
            wifi_drops += d2;

            // Matching 1-vsync stall drains the clump back to target (zero net drift).
            t += step;
            let (_, d3, _) = wifi.pop_for_vsync(FramePacingMode::Balanced, t);
            wifi_drops += d3;
        }
        assert_eq!(
            wifi_drops, 0,
            "transient zero-drift Wi-Fi clumps should not trigger clock-drift trims"
        );
    }

    #[test]
    fn present_queue_low_motion_trim_prefers_small_frame_and_preserves_order() {
        let t0 = Instant::now();
        let step = Duration::from_micros(8_333);

        // Helper: warm up a clean Balanced queue (target=1) with 50 KiB high-motion frames.
        let make_warmed_queue = |base_t: Instant| {
            let mut q = PresentQueue::<u32>::new(120);
            let mut t = base_t;
            for i in 1..=20u32 {
                t += step;
                assert_eq!(
                    q.push_with_size(i, 50_000, FramePacingMode::Balanced, t),
                    (0, true)
                );
                let (frame, dropped, _) = q.pop_for_vsync(FramePacingMode::Balanced, t);
                assert_eq!(frame, Some(i));
                assert_eq!(dropped, 0);
            }
            assert_eq!(q.target_frames(FramePacingMode::Balanced), 1);
            assert!(
                (q.avg_frame_bytes() - 50_000.0).abs() < 1.0,
                "expected avg_frame_bytes ~50000, got {}",
                q.avg_frame_bytes()
            );
            (q, t)
        };

        // 1. Backlog trim (queue.len() == target + 2 for BALANCED_TRIM_HYSTERESIS_VSYNCS)
        //    evicts the small/static middle frame instead of the oldest high-motion frame,
        //    while preserving strict chronological order of remaining frames.
        let (mut q, mut t) = make_warmed_queue(t0);
        t += step;
        q.push_with_size(100, 50_000, FramePacingMode::Balanced, t);
        q.push_with_size(
            101,
            50_000,
            FramePacingMode::Balanced,
            t + Duration::from_micros(100),
        );
        q.push_with_size(
            102,
            50_000,
            FramePacingMode::Balanced,
            t + Duration::from_micros(200),
        );

        // Feed frames through the hysteresis window so right before the 6th vsync the queue
        // holds [105 (50 KiB), 106 (8 KiB low-motion), 107 (52 KiB latest)].
        let scheduled = [
            (103u32, 50_000usize),
            (104, 50_000),
            (105, 50_000),
            (106, 8_000),
            (107, 52_000),
        ];
        let mut presented = Vec::new();
        let mut trim_drops = 0usize;
        for v in 0..usize::from(BALANCED_TRIM_HYSTERESIS_VSYNCS) {
            if v > 0 {
                t += step;
                let (id, bytes) = scheduled[v - 1];
                q.push_with_size(id, bytes, FramePacingMode::Balanced, t);
            }
            let (frame, dropped, _) =
                q.pop_for_vsync(FramePacingMode::Balanced, t + Duration::from_micros(500));
            presented.push(frame.unwrap());
            trim_drops += dropped;
        }
        assert_eq!(trim_drops, 1, "should trim once on hysteresis vsync");
        // Drain remaining frame(s) and verify 106 (small/low-motion) was evicted, not 105!
        while q.has_pending() {
            t += step;
            let (frame, dropped, _) = q.pop_for_vsync(FramePacingMode::Balanced, t);
            assert_eq!(dropped, 0);
            presented.push(frame.unwrap());
        }
        assert_eq!(
            presented,
            vec![100, 101, 102, 103, 104, 105, 107],
            "low-motion frame 106 should be evicted while preserving chronological order of high-motion frames"
        );

        // 2. When multiple non-latest low-motion frames exist, evict the smallest one
        //    while preserving chronological order.
        let mut multi = PresentQueue::<u32>::new(120);
        let mut mt = t0;
        // Establish target = 2 via 24ms clumps, warming avg_frame_bytes to 50 KiB.
        for clump in 0..3u32 {
            mt += Duration::from_millis(24);
            for offset in 0..3u32 {
                multi.push_with_size(
                    clump * 10 + offset,
                    50_000,
                    FramePacingMode::Balanced,
                    mt + Duration::from_millis(u64::from(offset)),
                );
            }
            for v in 0..3u32 {
                let _ = multi.pop_for_vsync(
                    FramePacingMode::Balanced,
                    mt + Duration::from_millis(8 * u64::from(v + 1)),
                );
            }
        }
        let multi_target = multi.target_frames(FramePacingMode::Balanced);
        assert!(
            (2..=4).contains(&multi_target),
            "expected multi_target in 2..=4, got {multi_target}"
        );
        // Prime backlog of multi_target + 2 frames, then sustain for 6 vsyncs so that at
        // the trim vsync the queue contains two low-motion non-latest frames (18 KiB and 6 KiB).
        mt += Duration::from_millis(40);
        let init_count = multi_target + 2;
        for i in 0..init_count {
            multi.push_with_size(
                200 + i as u32,
                50_000,
                FramePacingMode::Balanced,
                mt + Duration::from_micros(100 * i as u64),
            );
        }
        let mut next_id = 200 + init_count as u32;
        let mut small_a = 0u32;
        let mut small_b = 0u32;
        let mut multi_drops = 0usize;
        let mut multi_presented = Vec::new();
        for v in 0..usize::from(BALANCED_TRIM_HYSTERESIS_VSYNCS) {
            if v > 0 {
                mt += step;
                let bytes = if v == usize::from(BALANCED_TRIM_HYSTERESIS_VSYNCS) - 3 {
                    small_a = next_id;
                    18_000
                } else if v == usize::from(BALANCED_TRIM_HYSTERESIS_VSYNCS) - 2 {
                    small_b = next_id;
                    6_000
                } else {
                    50_000
                };
                multi.push_with_size(next_id, bytes, FramePacingMode::Balanced, mt);
                next_id += 1;
            }
            let (frame, dropped, _) =
                multi.pop_for_vsync(FramePacingMode::Balanced, mt + Duration::from_micros(500));
            multi_presented.push(frame.unwrap());
            multi_drops += dropped;
        }
        assert_eq!(multi_drops, 1);
        while multi.has_pending() {
            mt += step;
            let (frame, dropped, _) = multi.pop_for_vsync(FramePacingMode::Balanced, mt);
            assert_eq!(dropped, 0);
            multi_presented.push(frame.unwrap());
        }
        assert!(
            multi_presented.contains(&small_a),
            "larger low-motion frame {small_a} should be kept when smaller {small_b} is available"
        );
        assert!(
            !multi_presented.contains(&small_b),
            "smallest low-motion frame {small_b} should be evicted"
        );
        assert!(
            multi_presented.windows(2).all(|w| w[0] < w[1]),
            "remaining frames must stay in strict chronological order: {multi_presented:?}"
        );

        // 3. If only the LATEST frame is low-motion, never evict the latest frame; fall back to oldest.
        let (mut q_latest, mut tl) = make_warmed_queue(t0);
        tl += step;
        q_latest.push_with_size(300, 50_000, FramePacingMode::Balanced, tl);
        q_latest.push_with_size(
            301,
            50_000,
            FramePacingMode::Balanced,
            tl + Duration::from_micros(100),
        );
        q_latest.push_with_size(
            302,
            50_000,
            FramePacingMode::Balanced,
            tl + Duration::from_micros(200),
        );
        let mut latest_presented = Vec::new();
        let mut latest_drops = 0usize;
        for v in 0..usize::from(BALANCED_TRIM_HYSTERESIS_VSYNCS) {
            if v > 0 {
                tl += step;
                let id = 302 + v as u32;
                let bytes = if v == usize::from(BALANCED_TRIM_HYSTERESIS_VSYNCS) - 1 {
                    5_000 // latest frame at the trim vsync
                } else {
                    50_000
                };
                q_latest.push_with_size(id, bytes, FramePacingMode::Balanced, tl);
            }
            let (frame, dropped, _) =
                q_latest.pop_for_vsync(FramePacingMode::Balanced, tl + Duration::from_micros(500));
            latest_presented.push(frame.unwrap());
            latest_drops += dropped;
        }
        assert_eq!(latest_drops, 1);
        while q_latest.has_pending() {
            tl += step;
            let (frame, _, _) = q_latest.pop_for_vsync(FramePacingMode::Balanced, tl);
            latest_presented.push(frame.unwrap());
        }
        // At v=5 queue held [305(50k), 306(50k), 307(5k)]. Oldest 305 evicted; 306 and latest 307 kept.
        assert_eq!(latest_presented, vec![300, 301, 302, 303, 304, 306, 307]);

        // 4. Hard cap (queue.len() > target + 2) always falls back to oldest (pop_front),
        //    even when a small low-motion frame is present in the queue.
        let (mut q_hard, mut th) = make_warmed_queue(t0);
        th += step;
        q_hard.push_with_size(400, 50_000, FramePacingMode::Balanced, th);
        q_hard.push_with_size(
            401,
            5_000,
            FramePacingMode::Balanced,
            th + Duration::from_micros(100),
        );
        q_hard.push_with_size(
            402,
            50_000,
            FramePacingMode::Balanced,
            th + Duration::from_micros(200),
        );
        q_hard.push_with_size(
            403,
            50_000,
            FramePacingMode::Balanced,
            th + Duration::from_micros(300),
        );
        let (first, dropped, keep) =
            q_hard.pop_for_vsync(FramePacingMode::Balanced, th + Duration::from_micros(500));
        assert_eq!(
            dropped, 1,
            "hard cap (> target + 2) should drop immediately"
        );
        assert_eq!(
            first,
            Some(401),
            "hard cap should evict oldest (400) and present 401"
        );
        assert!(keep);
        let (second, d2, _) = q_hard.pop_for_vsync(FramePacingMode::Balanced, th + step);
        let (third, d3, _) = q_hard.pop_for_vsync(FramePacingMode::Balanced, th + step * 2);
        assert_eq!((second, d2, third, d3), (Some(402), 0, Some(403), 0));
    }

    #[test]
    fn present_queue_small_queue_eviction_and_lowest_latency_untouched() {
        let t0 = Instant::now();
        let mut q = PresentQueue::<u32>::new(120);

        // Small-queue eviction guards must never panic or evict the sole/latest frame.
        assert!(!q.evict_low_motion_or_oldest());
        assert_eq!(
            q.push_with_size(1, 5_000, FramePacingMode::Balanced, t0),
            (0, true)
        );
        assert!(!q.evict_low_motion_or_oldest());
        assert_eq!(q.len(), 1);
        assert_eq!(
            q.push_with_size(
                2,
                50_000,
                FramePacingMode::Balanced,
                t0 + Duration::from_millis(8)
            ),
            (0, false)
        );
        assert!(q.evict_low_motion_or_oldest());
        assert_eq!(
            q.pop_for_vsync(FramePacingMode::Balanced, t0 + Duration::from_millis(16)),
            (Some(2), 0, false)
        );

        // LowestLatency must remain strictly oldest-drop / drain-to-latest regardless of encoded_bytes.
        let mut ll = PresentQueue::<u32>::new(120);
        assert_eq!(
            ll.push_with_size(10, 50_000, FramePacingMode::LowestLatency, t0),
            (0, true)
        );
        assert_eq!(
            ll.push_with_size(
                11,
                4_000,
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(1)
            ),
            (1, false)
        );
        assert_eq!(
            ll.push_with_size(
                12,
                50_000,
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(2)
            ),
            (1, false)
        );
        assert_eq!(
            ll.pop_for_vsync(
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(8)
            ),
            (Some(12), 0, false)
        );
        assert_eq!(
            ll.pop_for_vsync(
                FramePacingMode::LowestLatency,
                t0 + Duration::from_millis(16)
            ),
            (None, 0, false)
        );
    }

    #[test]
    fn present_queue_balanced_adaptive_push_cap_bounds_depth_to_target_plus_two() {
        let t0 = Instant::now();
        let step = Duration::from_micros(8_333);

        // 1. Target = 2 (moderate jitter): cap = (2 + 2).clamp(4, 8) = 4, never balloons to 8.
        let mut q2 = PresentQueue::<u32>::new(120);
        let mut t = t0;
        // Teach ~18 ms jitter gaps (excess ~9.7 ms -> buffered ~11.7 ms -> target = 2) with 50 KiB avg.
        for clump in 0..4u32 {
            t += Duration::from_millis(18);
            for offset in 0..2u32 {
                q2.push_with_size(
                    clump * 10 + offset,
                    50_000,
                    FramePacingMode::Balanced,
                    t + Duration::from_millis(u64::from(offset)),
                );
            }
            for v in 0..2u32 {
                let _ = q2.pop_for_vsync(
                    FramePacingMode::Balanced,
                    t + Duration::from_millis(8 * u64::from(v + 1)),
                );
            }
        }
        let target2 = q2.target_frames(FramePacingMode::Balanced);
        assert_eq!(target2, 2, "expected Balanced target = 2, got {target2}");

        // Push a heavy 8-frame burst without popping, including one low-motion non-latest frame.
        let burst_t = t + Duration::from_millis(20);
        let burst_sizes = [
            (100u32, 50_000usize),
            (101, 6_000), // low-motion non-latest candidate
            (102, 50_000),
            (103, 50_000),
            (104, 50_000),
            (105, 50_000),
            (106, 50_000),
            (107, 50_000),
        ];
        let mut total_push_drops = 0usize;
        for (idx, (id, bytes)) in burst_sizes.iter().enumerate() {
            let (dropped, _) = q2.push_with_size(
                *id,
                *bytes,
                FramePacingMode::Balanced,
                burst_t + Duration::from_micros(200 * idx as u64),
            );
            total_push_drops += dropped;
            let expected_cap = (q2.target_frames(FramePacingMode::Balanced) + 2).clamp(4, 8);
            assert!(
                q2.len() <= expected_cap,
                "Balanced push must cap queue depth at target + 2 ({expected_cap}), got {}",
                q2.len()
            );
        }
        assert_eq!(q2.len(), 4);
        assert_eq!(total_push_drops, 4);
        let mut drained = Vec::new();
        let mut pop_t = burst_t + step;
        while q2.has_pending() {
            let (frame, _, _) = q2.pop_for_vsync(FramePacingMode::Balanced, pop_t);
            if let Some(id) = frame {
                drained.push(id);
            }
            pop_t += step;
        }
        assert!(
            !drained.contains(&101),
            "low-motion frame 101 should have been evicted during burst cap overflow"
        );
        assert!(
            drained.contains(&107),
            "latest frame 107 must never be evicted on push overflow"
        );
        assert!(
            drained.windows(2).all(|w| w[0] < w[1]),
            "remaining frames must stay strictly chronological: {drained:?}"
        );

        // 2. Heavy Wi-Fi burst (target = 4): cap = 4 + 2 = 6, never reaches PRESENT_QUEUE_CAPACITY (8).
        let mut q4 = PresentQueue::<u32>::new(120);
        let mut t4 = t0;
        for clump in 0..4u32 {
            t4 += Duration::from_millis(38);
            for offset in 0..4u32 {
                q4.push_with_size(
                    clump * 10 + offset,
                    50_000,
                    FramePacingMode::Balanced,
                    t4 + Duration::from_millis(u64::from(offset)),
                );
            }
            for v in 0..4u32 {
                let _ = q4.pop_for_vsync(
                    FramePacingMode::Balanced,
                    t4 + Duration::from_millis(8 * u64::from(v + 1)),
                );
            }
        }
        let target4 = q4.target_frames(FramePacingMode::Balanced);
        assert_eq!(target4, 4, "expected Balanced target = 4, got {target4}");

        let burst4_t = t4 + Duration::from_millis(40);
        let mut drops4 = 0usize;
        for i in 0..10u32 {
            let (dropped, _) = q4.push_with_size(
                200 + i,
                50_000,
                FramePacingMode::Balanced,
                burst4_t + Duration::from_micros(200 * u64::from(i)),
            );
            drops4 += dropped;
            assert!(
                q4.len() <= target4 + 2,
                "Balanced depth under target=4 burst must never exceed target + 2 (6), got {}",
                q4.len()
            );
        }
        assert_eq!(q4.len(), 6);
        assert_eq!(drops4, 4);
    }

    #[test]
    fn present_queue_sustained_one_frame_surplus_trims_to_target_preferring_low_motion() {
        let t0 = Instant::now();
        let step = Duration::from_micros(8_333);
        let mut q = PresentQueue::<u32>::new(120);
        let mut t = t0;
        let mut seq = 1u32;

        // Warm up Balanced queue to target = 2 with ~50 KiB average frame size.
        for _ in 0..4 {
            t += Duration::from_millis(18);
            for offset in 0..2u64 {
                q.push_with_size(
                    seq,
                    50_000,
                    FramePacingMode::Balanced,
                    t + Duration::from_millis(offset),
                );
                seq += 1;
            }
            for v in 0..2u64 {
                let _ = q.pop_for_vsync(
                    FramePacingMode::Balanced,
                    t + Duration::from_millis(8 * (v + 1)),
                );
            }
        }
        let target = q.target_frames(FramePacingMode::Balanced);
        assert_eq!(target, 2, "expected Balanced target = 2, got {target}");

        // Prime cleanly to target so steady-state pre-pop depth == target (post-pop == target - 1).
        assert_eq!(
            q.pop_for_vsync(FramePacingMode::Balanced, t + Duration::from_millis(30)),
            (None, 0, false)
        );
        t += Duration::from_millis(40);
        for _ in 0..target {
            q.push_with_size(seq, 50_000, FramePacingMode::Balanced, t);
            seq += 1;
            t += Duration::from_millis(1);
        }
        let (primed, primed_drops, _) = q.pop_for_vsync(FramePacingMode::Balanced, t);
        assert!(primed.is_some());
        assert_eq!(primed_drops, 0);
        assert_eq!(q.len(), target - 1);

        // Part A: Brief 5-vsync clump at len == target + 1 followed by a stall must NOT drop.
        t += step;
        q.push_with_size(seq, 50_000, FramePacingMode::Balanced, t);
        seq += 1;
        q.push_with_size(
            seq,
            6_000,
            FramePacingMode::Balanced,
            t + Duration::from_micros(200),
        );
        seq += 1;
        let (_, d0, _) = q.pop_for_vsync(FramePacingMode::Balanced, t + Duration::from_micros(500));
        assert_eq!(d0, 0);
        for _ in 0..4 {
            t += step;
            q.push_with_size(seq, 50_000, FramePacingMode::Balanced, t);
            seq += 1;
            let (_, d, _) = q.pop_for_vsync(FramePacingMode::Balanced, t);
            assert_eq!(d, 0, "brief 3-5 vsync clump at target + 1 must not drop");
        }
        // Stall 1 vsync to drain back to target (also nudging smoothed_imbalance slightly negative).
        t += step;
        let (_, stall_drop, _) = q.pop_for_vsync(FramePacingMode::Balanced, t);
        assert_eq!(stall_drop, 0);
        assert_eq!(q.len(), target - 1);

        // Part B: Introduce a persistent 1-frame surplus (pre-pop len == target + 1 == 3)
        // with exact 1:1 arrival/vsync rate (zero clock skew) and slightly negative smoothed
        // imbalance from an earlier stall. After STEADY_SURPLUS_TRIM_VSYNCS vsyncs, it must
        // trim 1 frame (preferring a low-motion small frame) and settle right at target.
        let mut small_id = 0u32;
        let mut presented = Vec::new();
        let mut surplus_drops = 0usize;
        // Inject 1 extra frame on tick 1 so pre-pop depth stays at target + 1 = 3.
        t += step;
        q.push_with_size(seq, 50_000, FramePacingMode::Balanced, t);
        seq += 1;
        q.push_with_size(
            seq,
            50_000,
            FramePacingMode::Balanced,
            t + Duration::from_micros(200),
        );
        seq += 1;
        let (f, d, _) = q.pop_for_vsync(FramePacingMode::Balanced, t + Duration::from_micros(500));
        presented.push(f.unwrap());
        surplus_drops += d;
        assert_eq!(
            q.len(),
            target,
            "post-pop depth should be stuck at target (pre-pop target + 1)"
        );

        let trim_tick = usize::from(STEADY_SURPLUS_TRIM_VSYNCS);
        for tick in 2..=30usize {
            t += step;
            // Place a low-motion small frame 1 tick before the trim vsync so at trim_tick
            // it is a non-latest candidate in the queue.
            let bytes = if tick == trim_tick - 1 {
                small_id = seq;
                6_000
            } else {
                50_000
            };
            q.push_with_size(seq, bytes, FramePacingMode::Balanced, t);
            seq += 1;
            let (frame, dropped, _) = q.pop_for_vsync(FramePacingMode::Balanced, t);
            presented.push(frame.unwrap());
            surplus_drops += dropped;
        }
        assert_eq!(
            surplus_drops, 1,
            "sustained 1-frame surplus should trim exactly once within 30 vsyncs"
        );
        assert_eq!(
            q.len(),
            target - 1,
            "post-pop depth must settle back to target - 1 (pre-pop == target)"
        );
        // Continue 30 more steady 1:1 vsyncs: depth stays right at target with 0 further drops.
        for _ in 0..30 {
            t += step;
            q.push_with_size(seq, 50_000, FramePacingMode::Balanced, t);
            seq += 1;
            assert_eq!(
                q.len(),
                target,
                "steady-state pre-pop depth must sit right at target"
            );
            let (frame, dropped, _) = q.pop_for_vsync(FramePacingMode::Balanced, t);
            assert_eq!(dropped, 0);
            presented.push(frame.unwrap());
        }
        assert!(
            small_id > 0 && !presented.contains(&small_id),
            "sustained surplus trim should evict low-motion frame {small_id}"
        );
        assert!(
            presented.windows(2).all(|w| w[0] < w[1]),
            "presented frames must remain strictly chronological"
        );
    }

    #[test]
    fn random_access_detection_identifies_h264_and_hevc_keyframes() {
        let h264_idr = [
            0, 0, 0, 1, 0x67, 0x64, // SPS
            0, 0, 0, 1, 0x68, 0xee, // PPS
            0, 0, 0, 1, 0x65, 0x88, // IDR
        ];
        let h264_p = [0, 0, 0, 1, 0x41, 0x9a];
        assert!(is_random_access_frame(Codec::H264, &h264_idr));
        assert!(!is_random_access_frame(Codec::H264, &h264_p));

        let hevc_idr = [
            0,
            0,
            0,
            1,
            32 << 1,
            1, // VPS
            0,
            0,
            0,
            1,
            33 << 1,
            1, // SPS
            0,
            0,
            0,
            1,
            34 << 1,
            1, // PPS
            0,
            0,
            0,
            1,
            19 << 1,
            1, // IDR_W_RADL
        ];
        let hevc_p = [0, 0, 0, 1, 1 << 1, 1];
        assert!(is_random_access_frame(Codec::Hevc, &hevc_idr));
        assert!(!is_random_access_frame(Codec::Hevc, &hevc_p));

        #[cfg(target_os = "macos")]
        {
            assert!(super::has_picture_payload(Codec::H264, &h264_idr));
            assert!(super::has_picture_payload(Codec::H264, &h264_p));
            assert!(!super::has_picture_payload(Codec::H264, &[]));
            assert!(!super::has_picture_payload(
                Codec::H264,
                &[0, 0, 0, 1, 0x06, 0x05]
            ));
            assert!(super::has_picture_payload(Codec::Hevc, &hevc_idr));
            assert!(super::has_picture_payload(Codec::Hevc, &hevc_p));
            assert!(!super::has_picture_payload(
                Codec::Hevc,
                &[0, 0, 0, 1, 39 << 1, 1]
            ));
            assert!(super::may_reset_vt_session(Codec::Hevc, &hevc_idr));
            assert!(!super::may_reset_vt_session(Codec::Hevc, &hevc_p));
        }
    }

    #[test]
    fn build_iroh_connect_config_handles_ticket_fallbacks_and_deduplicates_addrs() {
        use remoters_core::account::RelayTicketResponse;

        let ticket = RelayTicketResponse {
            session_id: "sess-1".to_owned(),
            device_id: "dev-1".to_owned(),
            iroh_endpoint_id: Some("endpoint-from-ticket".to_owned()),
            iroh_relay_url: Some(" https://relay.example.com ".to_owned()),
            direct_addrs: vec!["192.0.2.10:44359".to_owned(), "invalid-addr".to_owned()],
            host_candidates: vec!["192.0.2.10:47821".to_owned(), "192.0.2.11:47821".to_owned()],
            ..Default::default()
        };
        let cfg = super::build_iroh_connect_config(
            &ticket,
            Some("fallback-ep"),
            Some("https://fallback.example.com"),
            &["192.0.2.10:44359".to_owned(), "192.0.2.12:44360".to_owned()],
        )
        .expect("valid config");
        assert_eq!(cfg.endpoint_id, "endpoint-from-ticket");
        assert_eq!(cfg.relay_url.as_deref(), Some("https://relay.example.com"));
        assert!(!cfg.use_n0_defaults);
        assert_eq!(
            cfg.direct_addrs,
            vec![
                "192.0.2.10:44359".parse::<std::net::SocketAddr>().unwrap(),
                "192.0.2.12:44360".parse::<std::net::SocketAddr>().unwrap(),
            ]
        );

        // Fallback to n0 defaults when no relay URL is configured anywhere.
        let n0_ticket = RelayTicketResponse {
            session_id: "sess-2".to_owned(),
            device_id: "dev-2".to_owned(),
            ..Default::default()
        };
        let n0_cfg = super::build_iroh_connect_config(&n0_ticket, Some("fallback-ep"), None, &[])
            .expect("n0 fallback config");
        assert_eq!(n0_cfg.endpoint_id, "fallback-ep");
        assert!(n0_cfg.relay_url.is_none());
        assert!(n0_cfg.use_n0_defaults);

        // Missing endpoint_id everywhere returns an error.
        let missing = super::build_iroh_connect_config(&n0_ticket, None, None, &[]);
        assert!(missing.is_err());
    }

    #[test]
    fn transfer_progress_percent_and_cancellation_signal_work_reliably() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use tokio::sync::Notify;

        let empty = super::TransferProgress {
            transfer_id: 1,
            file_name: "empty.txt".into(),
            file_index: 1,
            total_files: 1,
            bytes_sent: 0,
            total_bytes: 0,
            speed_bytes_per_sec: 0.0,
            is_clipboard: false,
        };
        assert_eq!(empty.percent(), 100);

        let mid = super::TransferProgress {
            bytes_sent: 64 * 1024 * 1024,
            total_bytes: 100 * 1024 * 1024,
            ..empty.clone()
        };
        assert_eq!(mid.percent(), 64);

        let over = super::TransferProgress {
            bytes_sent: 120,
            total_bytes: 100,
            ..empty
        };
        assert_eq!(over.percent(), 100);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // Pre-cancelled flag resolves immediately without hanging.
            let flag = Arc::new(AtomicBool::new(true));
            let notify = Arc::new(Notify::new());
            tokio::time::timeout(
                Duration::from_millis(200),
                super::wait_cancelled(&flag, &notify),
            )
            .await
            .expect("pre-set cancel flag should resolve immediately");

            // Concurrent cancellation wakes waiter immediately.
            let flag2 = Arc::new(AtomicBool::new(false));
            let notify2 = Arc::new(Notify::new());
            let flag2_bg = flag2.clone();
            let notify2_bg = notify2.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(15)).await;
                flag2_bg.store(true, Ordering::Release);
                notify2_bg.notify_waiters();
            });
            tokio::time::timeout(
                Duration::from_millis(500),
                super::wait_cancelled(&flag2, &notify2),
            )
            .await
            .expect("concurrent cancel flag should wake waiter");
        });
    }

    #[test]
    fn clipboard_and_paste_enqueues_text_followed_by_paste_shortcut() {
        let (tx, rx) = command_channel();
        assert!(tx.send(Command::Clipboard(
            remoters_core::session::ClipboardData::Text("你好".to_owned())
        )));
        super::enqueue_paste_shortcut(&tx, 0xA2);

        let mut drained = Vec::new();
        while let Some(cmd) = rx.try_recv() {
            drained.push(cmd);
        }
        assert_eq!(drained.len(), 5);
        assert!(matches!(
            &drained[0],
            Command::Clipboard(remoters_core::session::ClipboardData::Text(t)) if t == "你好"
        ));
        assert!(matches!(
            &drained[1],
            Command::Input(Input::Key {
                code: 0xA2,
                down: true
            })
        ));
        assert!(matches!(
            &drained[2],
            Command::Input(Input::Key {
                code: 0x56,
                down: true
            })
        ));
        assert!(matches!(
            &drained[3],
            Command::Input(Input::Key {
                code: 0x56,
                down: false
            })
        ));
        assert!(matches!(
            &drained[4],
            Command::Input(Input::Key {
                code: 0xA2,
                down: false
            })
        ));
    }

    #[test]
    fn should_disable_codec_only_for_auto_non_h264_before_first_frame() {
        use remoters_core::session::CodecPreference;

        assert!(super::should_disable_codec_on_decode_error(
            CodecPreference::Auto,
            Codec::Av1,
            false
        ));
        assert!(super::should_disable_codec_on_decode_error(
            CodecPreference::Auto,
            Codec::Hevc,
            false
        ));
        assert!(!super::should_disable_codec_on_decode_error(
            CodecPreference::Auto,
            Codec::H264,
            false
        ));
        assert!(!super::should_disable_codec_on_decode_error(
            CodecPreference::Auto,
            Codec::Av1,
            true
        ));
        assert!(!super::should_disable_codec_on_decode_error(
            CodecPreference::Av1,
            Codec::Av1,
            false
        ));
        assert!(!super::should_disable_codec_on_decode_error(
            CodecPreference::Hevc,
            Codec::Hevc,
            false
        ));
    }
}
