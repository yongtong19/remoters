use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use serde::Serialize;

pub const MAX_EVENT_QUEUE_CAPACITY: usize = 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum EngineEventKind {
    None = 0,

    // Account & Control Tower (100..199)
    AccountAuthBusy = 100,
    AccountSignedIn = 101,
    AccountSignedOut = 102,
    AccountTotpRequired = 103,
    AccountAuthError = 104,
    AccountDevicesUpdated = 105,
    AccountDevicesSyncFailed = 106,
    AccountDeviceRemoved = 107,
    AccountRelayInfoUpdated = 108,
    AccountActionError = 109,
    AccountWolResult = 110,
    AccountDeviceCmdResult = 111,

    // LAN Discovery (200..249)
    DiscoveryHostsUpdated = 200,

    // Host Sharing & Background Daemon/Service IPC (250..299)
    HostStateChanged = 250,
    HostPeersChanged = 251,
    HostApprovalsChanged = 252,
    HostFileReceived = 253,
    HostError = 254,
    ServiceSnapshotUpdated = 260,
    ServiceActionFinished = 261,

    // Viewer Session & Media (300..399)
    SessionStateChanged = 300,
    SessionVideoFrameReady = 301,
    SessionStaticOverlay = 302,
    SessionCursorUpdated = 303,
    SessionHostDisplays = 304,
    SessionClipboardReceived = 305,
    SessionClipboardFiles = 306,
    SessionMicStatusChanged = 307,
    SessionPrivacyChanged = 308,
    SessionTransferProgress = 309,
    SessionTransferFinished = 310,
    SessionTelemetryUpdated = 311,

    // Instant Replay & In-Session Rewind (400..449)
    ReplayStatusUpdated = 400,
    ReplayRewindFrameReady = 401,
    ReplayClipSaved = 402,
    ReplayClipSaveFailed = 403,

    // Coherence Mode (450..499)
    CoherenceModeChanged = 450,
    CoherenceWindowsUpdated = 451,
    CoherenceAppsListUpdated = 452,

    // Soft KVM & Sidecar (500..549)
    KvmStateChanged = 500,
    SidecarStateChanged = 501,

    // App Auto-Updater (550..599)
    UpdateStateChanged = 550,

    // herdr-core Multi-Machine Coding Agent Console (600..649)
    AgentMachinesUpdated = 600,
    AgentTerminalsUpdated = 601,
    AgentNotification = 602,
    AgentAttachState = 603,
    AgentFilePutResult = 604,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineEvent {
    pub seq: u64,
    pub kind: EngineEventKind,
    pub session_id: u64,
    pub payload_json: Option<String>,
}

pub type WakeCallbackFn = unsafe extern "C" fn(*mut c_void);
pub type VideoWakeCallbackFn = unsafe extern "C" fn(u64, u32, *mut c_void);
pub type AgentOutputCallbackFn = unsafe extern "C" fn(u64, *const u8, usize, *mut c_void);
pub type RustWakeFn = Arc<dyn Fn() + Send + Sync>;
pub type RustVideoWakeFn = Arc<dyn Fn(u64, u32) + Send + Sync>;

struct WakeSlot {
    callback: Option<WakeCallbackFn>,
    user_data: usize,
    rust_callback: Option<RustWakeFn>,
}

struct VideoWakeSlot {
    callback: Option<VideoWakeCallbackFn>,
    user_data: usize,
    rust_callback: Option<RustVideoWakeFn>,
}

/// Thread-safe event queue + coalesced non-blocking UI wake gate + lock-isolated
/// high-frequency video wake callback.
///
/// Guarantees:
/// - Pushing events from any Tokio thread fires `wake_callback` at most once until the UI
///   thread drains the queue.
/// - `notify_video_frame(session_id, frame_source)` invokes `video_wake_callback` directly
///   WITHOUT locking `queue` or allocating JSON/heap memory (supporting 120/144/360 Hz
///   zero-drop presentation during macOS `NSEventTrackingRunLoopMode` and Win32 modal drags).
/// - `silence_wake()` synchronously acquires both wake mutexes and clears both callbacks,
///   ensuring no in-flight or future callback invocation can race with UI teardown.
pub struct EventBus {
    next_seq: AtomicU64,
    wake_pending: AtomicBool,
    wake_silenced: AtomicBool,
    wake_slot: Mutex<WakeSlot>,
    video_wake_slot: Mutex<VideoWakeSlot>,
    queue: Mutex<VecDeque<EngineEvent>>,
}

impl EventBus {
    pub fn new(
        callback: Option<WakeCallbackFn>,
        user_data: *mut c_void,
        video_callback: Option<VideoWakeCallbackFn>,
        video_user_data: *mut c_void,
    ) -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            wake_pending: AtomicBool::new(false),
            wake_silenced: AtomicBool::new(false),
            wake_slot: Mutex::new(WakeSlot {
                callback,
                user_data: user_data as usize,
                rust_callback: None,
            }),
            video_wake_slot: Mutex::new(VideoWakeSlot {
                callback: video_callback,
                user_data: video_user_data as usize,
                rust_callback: None,
            }),
            queue: Mutex::new(VecDeque::with_capacity(64)),
        }
    }

    /// Pure-Rust API for native Rust shells (e.g., `crates/windows-shell`): registers a safe
    /// closure invoked when UI/state events are queued. Synchronously cleared on `silence_wake()`.
    pub fn set_rust_wake(&self, callback: Option<RustWakeFn>) {
        let mut guard = self.wake_slot.lock().unwrap_or_else(|p| p.into_inner());
        guard.rust_callback = callback;
    }

    /// Pure-Rust API for native Rust shells (e.g., `crates/windows-shell`): registers a safe
    /// lock-isolated high-frequency video/rewind wake closure (0 heap/JSON allocations).
    pub fn set_rust_video_wake(&self, callback: Option<RustVideoWakeFn>) {
        let mut guard = self
            .video_wake_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.rust_callback = callback;
    }

    pub fn emit_raw(&self, kind: EngineEventKind, session_id: u64, payload_json: Option<String>) {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        {
            let mut queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
            // Coalesce back-to-back frame-ready notifications for the same session so 120/144Hz
            // decode bursts never bloat the event queue.
            if matches!(
                kind,
                EngineEventKind::SessionVideoFrameReady | EngineEventKind::ReplayRewindFrameReady
            ) && queue
                .back()
                .is_some_and(|e| e.kind == kind && e.session_id == session_id)
            {
                if let Some(last) = queue.back_mut() {
                    last.seq = seq;
                    last.payload_json = payload_json;
                }
            } else {
                if queue.len() >= MAX_EVENT_QUEUE_CAPACITY {
                    let _ = queue.pop_front();
                }
                queue.push_back(EngineEvent {
                    seq,
                    kind,
                    session_id,
                    payload_json,
                });
            }
        }
        self.notify_wake();
    }

    pub fn emit_json<T: Serialize>(&self, kind: EngineEventKind, session_id: u64, payload: &T) {
        let json = serde_json::to_string(payload).ok();
        self.emit_raw(kind, session_id, json);
    }

    /// Triggers the coalesced wake callback without pushing an event (e.g., direct video mailbox).
    pub fn notify_wake(&self) {
        if self.wake_silenced.load(Ordering::Acquire) {
            return;
        }
        if self
            .wake_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard = self.wake_slot.lock().unwrap_or_else(|p| p.into_inner());
        if self.wake_silenced.load(Ordering::Acquire) {
            return;
        }
        if let Some(cb) = guard.callback {
            // SAFETY: Caller guarantees `cb(user_data)` is thread-safe, non-blocking, and valid
            // until `silence_wake()` returns (called by `remoters_engine_shutdown`).
            unsafe { cb(guard.user_data as *mut c_void) };
        }
        if let Some(cb) = guard.rust_callback.as_ref() {
            cb();
        }
    }

    /// High-frequency video/rewind frame notification. Invokes `video_wake_callback` /
    /// `rust_video_wake` directly without touching the EventQueue mutex or allocating memory;
    /// falls back to `notify_wake()` if no dedicated video wake was registered.
    pub fn notify_video_frame(&self, session_id: u64, frame_source: u32) {
        if self.wake_silenced.load(Ordering::Acquire) {
            return;
        }
        let guard = self
            .video_wake_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if self.wake_silenced.load(Ordering::Acquire) {
            return;
        }
        let mut handled = false;
        if let Some(cb) = guard.callback {
            // SAFETY: Caller guarantees `cb` is thread-safe, non-blocking, and valid until
            // `silence_wake()` returns.
            unsafe { cb(session_id, frame_source, guard.user_data as *mut c_void) };
            handled = true;
        }
        if let Some(cb) = guard.rust_callback.as_ref() {
            cb(session_id, frame_source);
            handled = true;
        }
        if handled {
            return;
        }
        drop(guard);
        let kind = if frame_source == 1 {
            EngineEventKind::ReplayRewindFrameReady
        } else {
            EngineEventKind::SessionVideoFrameReady
        };
        self.emit_raw(kind, session_id, None);
    }

    pub fn poll(&self) -> Option<EngineEvent> {
        let mut queue = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        let event = queue.pop_front();
        if queue.is_empty() {
            self.wake_pending.store(false, Ordering::Release);
        }
        event
    }

    pub fn len(&self) -> usize {
        self.queue.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Synchronously disables all C-ABI and Rust wake callbacks and waits for in-flight calls.
    pub fn silence_wake(&self) {
        self.wake_silenced.store(true, Ordering::Release);
        {
            let mut guard = self.wake_slot.lock().unwrap_or_else(|p| p.into_inner());
            guard.callback = None;
            guard.user_data = 0;
            guard.rust_callback = None;
        }
        {
            let mut vguard = self
                .video_wake_slot
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            vguard.callback = None;
            vguard.user_data = 0;
            vguard.rust_callback = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };

    use super::{EngineEventKind, EventBus};

    #[test]
    fn rust_wake_and_video_wake_fire_and_silence_cleanly() {
        let bus = EventBus::new(None, std::ptr::null_mut(), None, std::ptr::null_mut());
        let ui_wakes = Arc::new(AtomicUsize::new(0));
        let vid_wakes = Arc::new(AtomicUsize::new(0));
        let last_sid = Arc::new(AtomicU64::new(0));

        let ui_c = Arc::clone(&ui_wakes);
        bus.set_rust_wake(Some(Arc::new(move || {
            ui_c.fetch_add(1, Ordering::Relaxed);
        })));
        let vid_c = Arc::clone(&vid_wakes);
        let sid_c = Arc::clone(&last_sid);
        bus.set_rust_video_wake(Some(Arc::new(move |sid, _src| {
            vid_c.fetch_add(1, Ordering::Relaxed);
            sid_c.store(sid, Ordering::Relaxed);
        })));

        bus.emit_raw(EngineEventKind::HostStateChanged, 0, None);
        bus.emit_raw(EngineEventKind::HostPeersChanged, 0, None);
        // Coalesced UI wake fires once until drained.
        assert_eq!(ui_wakes.load(Ordering::Relaxed), 1);
        assert!(bus.poll().is_some());
        assert!(bus.poll().is_some());
        assert!(bus.poll().is_none());

        // Direct video wake bypasses EventQueue (0 events pushed).
        bus.notify_video_frame(77, 0);
        assert_eq!(vid_wakes.load(Ordering::Relaxed), 1);
        assert_eq!(last_sid.load(Ordering::Relaxed), 77);
        assert!(bus.is_empty());

        bus.silence_wake();
        bus.emit_raw(EngineEventKind::HostStateChanged, 0, None);
        bus.notify_video_frame(88, 1);
        assert_eq!(ui_wakes.load(Ordering::Relaxed), 1);
        assert_eq!(vid_wakes.load(Ordering::Relaxed), 1);
    }
}
