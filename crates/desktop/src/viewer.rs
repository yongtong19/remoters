use std::{
    collections::VecDeque,
    net::SocketAddrV4,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use remoters_core::{
    GamepadState, Input, Point,
    network::Pairing,
    session::{
        ClipboardData, CursorUpdate, DisplayPreference, SessionAuxiliary, StreamPreference,
        ViewerSession,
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
const LOWEST_LATENCY_QUEUE_CAPACITY: usize = 2;
const BALANCED_MIN_TARGET_FRAMES: usize = 1;
const BALANCED_MAX_TARGET_FRAMES: usize = 4;
const BALANCED_MAX_PRIME_WAIT: Duration = Duration::from_millis(36);
const BALANCED_TRIM_HYSTERESIS_VSYNCS: u8 = 6;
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

pub enum Event {
    Ready(bool),
    Cursor(CursorUpdate),
    Clipboard(ClipboardData),
    Transfer {
        message: String,
        error: bool,
        active: bool,
    },
    Closed(Result<()>),
}

#[derive(Debug)]
enum Command {
    Input(Input),
    SetBitrate(Option<u16>),
    SetHostCursorEmbedded(bool),
    Clipboard(ClipboardData),
    SendFiles(Vec<(String, PathBuf)>),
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

struct PresentQueue<T> {
    queue: VecDeque<T>,
    cadence: Duration,
    jitter: ArrivalJitterEstimator,
    priming: bool,
    prime_started: Option<Instant>,
    excess_vsyncs: u8,
}

impl<T> PresentQueue<T> {
    fn new(target_fps: u16) -> Self {
        let fps = u64::from(target_fps.clamp(1, 120));
        Self {
            queue: VecDeque::with_capacity(PRESENT_QUEUE_CAPACITY),
            cadence: Duration::from_nanos(1_000_000_000 / fps),
            jitter: ArrivalJitterEstimator::new(),
            priming: false,
            prime_started: None,
            excess_vsyncs: 0,
        }
    }

    fn set_target_fps(&mut self, target_fps: u16) {
        let fps = u64::from(target_fps.clamp(1, 120));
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

    fn push(&mut self, frame: T, mode: FramePacingMode, now: Instant) -> (usize, bool) {
        self.jitter.observe(now, self.cadence);
        let cap = match mode {
            FramePacingMode::LowestLatency => LOWEST_LATENCY_QUEUE_CAPACITY,
            FramePacingMode::Balanced => PRESENT_QUEUE_CAPACITY,
        };
        let mut dropped = 0;
        while self.queue.len() >= cap {
            self.queue.pop_front();
            dropped += 1;
        }
        let became_non_empty = self.queue.is_empty();
        self.queue.push_back(frame);
        (dropped, became_non_empty)
    }

    fn pop_for_vsync(
        &mut self,
        mode: FramePacingMode,
        now: Instant,
    ) -> (Option<T>, usize, bool) {
        if self.queue.is_empty() {
            self.priming = true;
            self.prime_started = None;
            self.excess_vsyncs = 0;
            return (None, 0, false);
        }
        match mode {
            FramePacingMode::LowestLatency => {
                self.priming = false;
                self.prime_started = None;
                self.excess_vsyncs = 0;
                let mut dropped = 0;
                while self.queue.len() > LOWEST_LATENCY_QUEUE_CAPACITY {
                    self.queue.pop_front();
                    dropped += 1;
                }
                let frame = self.queue.pop_front();
                (frame, dropped, !self.queue.is_empty())
            }
            FramePacingMode::Balanced => {
                let target = self.target_frames(mode);
                if self.priming {
                    let started = *self.prime_started.get_or_insert(now);
                    if self.queue.len() < target
                        && now.saturating_duration_since(started) < BALANCED_MAX_PRIME_WAIT
                    {
                        self.excess_vsyncs = 0;
                        return (None, 0, true);
                    }
                    self.priming = false;
                    self.prime_started = None;
                }
                let mut dropped = 0;
                if self.queue.len() > target + 2 {
                    self.queue.pop_front();
                    dropped = 1;
                    self.excess_vsyncs = 0;
                } else if self.queue.len() > target + 1 {
                    self.excess_vsyncs = self.excess_vsyncs.saturating_add(1);
                    if self.excess_vsyncs >= BALANCED_TRIM_HYSTERESIS_VSYNCS {
                        self.queue.pop_front();
                        dropped = 1;
                        self.excess_vsyncs = 0;
                    }
                } else {
                    self.excess_vsyncs = 0;
                }
                let frame = self.queue.pop_front();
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

struct PresentedFrame {
    frame: VideoFrame,
    received_at: Instant,
    decode_queue_wait: Duration,
    decoded_at: Instant,
    host_latency_us: u32,
}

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
    _stop: oneshot::Sender<()>,
}

impl Connection {
    #[allow(dead_code)]
    pub fn start(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: Option<DisplayPreference>,
        wake: Arc<Notify>,
        window: &gpui::Window,
    ) -> Result<Self> {
        Self::start_with_stream_preference(
            address,
            pairing,
            StreamPreference {
                display: preference,
                ..StreamPreference::default()
            },
            wake,
            window,
        )
    }

    pub fn start_with_stream_preference(
        address: SocketAddrV4,
        pairing: Pairing,
        mut stream_preference: StreamPreference,
        wake: Arc<Notify>,
        _window: &gpui::Window,
    ) -> Result<Self> {
        stream_preference.supported_codecs = codec::viewer_supported_codec_mask();
        stream_preference.hdr = stream_preference.hdr && codec::supports_hdr_decode();
        #[cfg(target_os = "windows")]
        let device = _window
            .d3d11_device()
            .ok_or_else(|| anyhow::anyhow!("The window has no Direct3D video device."))?;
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
                                session = ViewerSession::connect_with_stream_preference(
                                    address,
                                    pairing,
                                    stream_preference,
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
                            let _viewer_debug_http = crate::webrtc_http::start_viewer_debug_server();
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
            _stop: stop,
        })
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
        (Some(presented.frame), keep_armed)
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

    pub fn send_files(&self, files: Vec<(String, PathBuf)>) {
        let _ = self.sink.send(Command::SendFiles(files));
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
}

struct ViewerDebugClearGuard;

impl Drop for ViewerDebugClearGuard {
    fn drop(&mut self) {
        crate::debug::clear_viewer_session();
    }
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
    #[cfg(target_os = "windows")] device: gpui::ID3D11Device,
) -> Result<()> {
    let format = session.format();
    telemetry.set_format(format);
    target_fps.store(format.frames_per_second, Ordering::Relaxed);
    present_queue
        .lock()
        .unwrap()
        .set_target_fps(format.frames_per_second);
    let initial_transport = session.transport_stats();
    rtt_us.store(initial_transport.rtt.as_micros() as u64, Ordering::Relaxed);
    telemetry.record_transport(initial_transport);
    let audio_task = session.take_audio_receiver().map(|mut audio_rx| {
        let player = Arc::new(crate::audio::AudioPlayer::new(audio_muted));
        tokio::spawn(async move {
            while let Some(frame) = audio_rx.recv().await {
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
                while let Some(((frame, received_at), flushed)) =
                    decoder_queue.pop_blocking(&decode_pacing)
                {
                    if flushed > 0 {
                        decode_telemetry.record_decode_queue_drop(flushed as u64);
                        decode_stats.lock().unwrap().record_drop(flushed as u64);
                    }
                    let host_latency_us = frame.host_latency_us;
                    let started = Instant::now();
                    let decode_queue_wait = started.saturating_duration_since(received_at);
                    let decoded = decoder.decode(&frame)?;
                    let elapsed = started.elapsed();
                    decode_telemetry.record_decode(elapsed);
                    if let Some(frame) = decoded {
                        let now = Instant::now();
                        let presented = PresentedFrame {
                            frame,
                            received_at,
                            decode_queue_wait,
                            decoded_at: now,
                            host_latency_us,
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
                    } else {
                        decode_stats.lock().unwrap().record_decode(elapsed, false);
                    }
                }
                Ok(())
            })?;

    let mut stats_tick = tokio::time::interval(Duration::from_millis(250));
    stats_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_cursor: Option<CursorUpdate> = None;
    let loop_result: Result<()> = loop {
        let can_recv_video = decode_queue.has_space();
        tokio::select! {
            biased;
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
                    Some(Command::SetHostCursorEmbedded(embedded)) => {
                        let aux = aux_tx.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_cursor_mode(embedded).await;
                        });
                    }
                    Some(Command::Clipboard(data)) => {
                        let aux = aux_tx.clone();
                        tokio::spawn(async move {
                            let _ = aux.send_clipboard(&data).await;
                        });
                    }
                    Some(Command::SendFiles(files)) => {
                        let aux = aux_tx.clone();
                        let events = events.clone();
                        let wake = wake.clone();
                        tokio::spawn(async move {
                            let total_files = files.len();
                            let outcome: Result<()> = async {
                                for (index, (rel, src)) in files.into_iter().enumerate() {
                                    let label = rel
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or(&rel)
                                        .to_string();
                                    let mut last_update = Instant::now() - Duration::from_secs(1);
                                    aux.send_file(&rel, &src, |sent, total| {
                                        if sent == total
                                            || last_update.elapsed() >= Duration::from_millis(120)
                                        {
                                            last_update = Instant::now();
                                            let pct = if total == 0 {
                                                100
                                            } else {
                                                ((sent * 100) / total).min(100)
                                            };
                                            let _ = events.send(Event::Transfer {
                                                message: format!(
                                                    "Sending {label} ({}/{}, {pct}%)…",
                                                    index + 1,
                                                    total_files
                                                ),
                                                error: false,
                                                active: true,
                                            });
                                            wake.notify_one();
                                        }
                                    })
                                    .await?;
                                }
                                Ok(())
                            }
                            .await;
                            let notice = match outcome {
                                Ok(()) => Event::Transfer {
                                    message: if total_files == 1 {
                                        "Sent 1 file to remote Downloads.".into()
                                    } else {
                                        format!("Sent {total_files} files to remote Downloads.")
                                    },
                                    error: false,
                                    active: false,
                                },
                                Err(error) => Event::Transfer {
                                    message: format!("Transfer failed: {error:#}"),
                                    error: true,
                                    active: false,
                                },
                            };
                            let _ = events.send(notice);
                            wake.notify_one();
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
                    Some(SessionAuxiliary::Cursor(update)) => {
                        if last_cursor.as_ref() != Some(&update) {
                            last_cursor = Some(update.clone());
                            let _ = events.send(Event::Cursor(update));
                            wake.notify_one();
                        }
                    }
                    Some(SessionAuxiliary::FileReceived(_) | SessionAuxiliary::HostCursorEmbedded(_)) => {}
                    None => aux_open = false,
                }
            }
            has_space = decode_queue.wait_space(), if !can_recv_video => {
                if !has_space {
                    break Ok(());
                }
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

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::AtomicU8,
        time::{Duration, Instant},
    };

    use remoters_core::{Button, GamepadState, Input, Point, video::Codec};

    use super::{
        Command, DecodeQueue, FramePacingMode, PresentQueue, command_channel,
        is_random_access_frame,
    };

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

        assert_eq!(queue.push(1u32, false, FramePacingMode::LowestLatency), 0);
        assert_eq!(queue.push(2u32, false, FramePacingMode::LowestLatency), 0);
        assert!(!queue.has_space());

        // Keyframe arrival flushes both obsolete P-frames immediately.
        assert_eq!(queue.push(3u32, true, FramePacingMode::LowestLatency), 2);
        assert!(queue.has_space());
        assert_eq!(queue.pop_blocking(&mode_atomic), Some((3, 0)));

        // Switching from Balanced to LowestLatency before pop reports drained frames too.
        assert_eq!(queue.push(4u32, false, FramePacingMode::Balanced), 0);
        assert_eq!(queue.push(5u32, true, FramePacingMode::Balanced), 0);
        assert_eq!(queue.pop_blocking(&mode_atomic), Some((5, 1)));
    }

    #[test]
    fn present_queue_vsync_drains_cleanly_in_lowest_latency_and_adapts_in_balanced() {
        let t0 = Instant::now();
        let mut queue = PresentQueue::new(120);

        // LowestLatency: 2 frames arriving before a vsync drain cleanly across 2 vsyncs with 0 drops.
        assert_eq!(queue.push(1u32, FramePacingMode::LowestLatency, t0), (0, true));
        assert_eq!(
            queue.push(2u32, FramePacingMode::LowestLatency, t0 + Duration::from_millis(4)),
            (0, false)
        );
        assert_eq!(
            queue.pop_for_vsync(FramePacingMode::LowestLatency, t0 + Duration::from_millis(8)),
            (Some(1), 0, true)
        );
        assert_eq!(
            queue.pop_for_vsync(FramePacingMode::LowestLatency, t0 + Duration::from_millis(16)),
            (Some(2), 0, false)
        );

        // Burst of 3 frames before one vsync evicts only the oldest frame (1 drop).
        assert_eq!(
            queue.push(3u32, FramePacingMode::LowestLatency, t0 + Duration::from_millis(24)),
            (0, true)
        );
        assert_eq!(
            queue.push(4u32, FramePacingMode::LowestLatency, t0 + Duration::from_millis(25)),
            (0, false)
        );
        assert_eq!(
            queue.push(5u32, FramePacingMode::LowestLatency, t0 + Duration::from_millis(26)),
            (1, false)
        );
        assert_eq!(
            queue.pop_for_vsync(FramePacingMode::LowestLatency, t0 + Duration::from_millis(33)),
            (Some(4), 0, true)
        );
        assert_eq!(
            queue.pop_for_vsync(FramePacingMode::LowestLatency, t0 + Duration::from_millis(41)),
            (Some(5), 0, false)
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
        assert_eq!(jittered.pop_for_vsync(FramePacingMode::Balanced, t0), (None, 0, false));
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
        assert_eq!(jittered.push(100, FramePacingMode::Balanced, prime_t), (0, true));
        assert_eq!(
            jittered.pop_for_vsync(FramePacingMode::Balanced, prime_t + Duration::from_millis(4)),
            (None, 0, true)
        );
        assert_eq!(
            jittered.push(101, FramePacingMode::Balanced, prime_t + Duration::from_millis(6)),
            (0, false)
        );
        assert_eq!(
            jittered.push(102, FramePacingMode::Balanced, prime_t + Duration::from_millis(8)),
            (0, false)
        );
        assert_eq!(
            jittered.push(103, FramePacingMode::Balanced, prime_t + Duration::from_millis(10)),
            (0, false)
        );
        // Either reaches target and releases oldest (100) cleanly with 0 drops or releases at max prime wait.
        let (first, dropped, keep) =
            jittered.pop_for_vsync(FramePacingMode::Balanced, prime_t + Duration::from_millis(12));
        assert_eq!(first, Some(100));
        assert_eq!(dropped, 0);
        assert!(keep);

        // Switching back to LowestLatency trims down to latest 2 frames (102, 103).
        assert_eq!(
            jittered.pop_for_vsync(
                FramePacingMode::LowestLatency,
                prime_t + Duration::from_millis(20)
            ),
            (Some(102), 1, true)
        );
        assert_eq!(
            jittered.pop_for_vsync(
                FramePacingMode::LowestLatency,
                prime_t + Duration::from_millis(28)
            ),
            (Some(103), 0, false)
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
            let _ = hyst.pop_for_vsync(FramePacingMode::Balanced, clump_start + Duration::from_secs(1));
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
    }
}
