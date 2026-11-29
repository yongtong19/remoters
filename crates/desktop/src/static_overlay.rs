//! Static Full-Color RGB Overlay (4:2:0 dynamic video + lossless 4:4:4 QOI RGB overlay).
//!
//! - **Host side**: [`StaticFrameDetector`] tracks settled frames using 64×64 tile FNV-1a hashes,
//!   stays completely silent during active motion (zero hot-path GPU->CPU readbacks), and emits at
//!   most one lossless QOI RGB24 [`StaticFrameBatch`] once the screen settles for
//!   [`STATIC_SETTLE_MS`] ms. [`HostStaticOverlayWatcher`] runs on a background thread that parks
//!   indefinitely (0 wakeups/sec, 0 idle CPU, 0 retained frame buffers) when no QUIC peer is
//!   connected, when streaming HDR, or after sending the single settled patch.
//! - **Viewer side**: [`StaticOverlayState`] lazily allocates [`StaticOverlayBuffer`] only when a
//!   static patch arrives and immediately drops/frees the entire buffer (`Option<StaticOverlayBuffer>
//!   = None`, 0 bytes resident) as soon as motion resumes, toggling off, or closing the session.

use std::{
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle, Thread},
    time::{Duration, Instant},
};

use anyhow::Result;
use image::{RgbaImage, imageops::FilterType};
use remoters_core::{
    static_frame::{
        MAX_STATIC_DIMENSION, PixelOrder, STATIC_TILE_SIZE, StaticFrameBatch,
        build_dirty_static_batch, compute_tile_hashes, decode_qoi_into_rect,
    },
    video::Format,
};

/// Settling delay (in milliseconds) before the host sends a lossless 4:4:4 RGB overlay.
pub const STATIC_SETTLE_MS: u64 = 150;
/// Environment variable toggling host-side static full-color RGB overlay capture (default on).
pub const STATIC_RGB_ENV: &str = "REMOTERS_STATIC_RGB";

/// Minimum inter-frame gap before a tiny P-frame can be treated as a static keepalive.
/// All host encoders emit static-screen keepalives at 200 ms intervals.
const MOTION_KEEPALIVE_MIN_GAP: Duration = Duration::from_millis(160);
/// Encoded byte threshold above which a video frame is always treated as motion/keyframe.
const MOTION_KEEPALIVE_MAX_BYTES: usize = 6 * 1024;
/// Host-side encoded byte threshold above which a video frame resets the motion timer.
const HOST_MOTION_MIN_BYTES: usize = 8 * 1024;
/// Window after local keyboard/mouse/scroll input during which any incoming video frame
/// immediately clears the static overlay so single-character typing has zero ghosting.
const LOCAL_INPUT_MOTION_GRACE: Duration = Duration::from_millis(500);
/// Background polling slice while waiting for a settled frame to confirm pixel stability.
const HOST_STATIC_POLL_QUIET: Duration = Duration::from_millis(75);
/// Backoff wait if platform capture temporarily fails (e.g. locked screen).
const HOST_STATIC_RETRY_BACKOFF: Duration = Duration::from_millis(300);

/// Parses `REMOTERS_STATIC_RGB` (defaults to `true`; `"0"`, `"false"`, `"no"`, `"off"` disable).
pub fn parse_env_enabled(raw: Option<&str>) -> bool {
    let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return true;
    };
    !matches!(
        value.to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Returns whether static full-color RGB overlay capture is enabled via environment configuration.
pub fn env_enabled() -> bool {
    parse_env_enabled(std::env::var(STATIC_RGB_ENV).ok().as_deref())
}

/// Deterministic host-side settling detector and 64×64 dirty-tile QOI RGB24 encoder.
/// Retains only compact 64-bit tile hashes (0 pixel framebuffers kept in memory).
pub struct StaticFrameDetector {
    settle_duration: Duration,
    tile_size: u16,
    frame_width: u16,
    frame_height: u16,
    current_frame_hash: u64,
    current_tile_hashes: Vec<u64>,
    stable_since: Option<Instant>,
    sent_frame_hash: Option<u64>,
    sent_tile_hashes: Vec<u64>,
    generation: u64,
}

impl Default for StaticFrameDetector {
    fn default() -> Self {
        Self::new(Duration::from_millis(STATIC_SETTLE_MS))
    }
}

impl StaticFrameDetector {
    pub fn new(settle_duration: Duration) -> Self {
        Self {
            settle_duration,
            tile_size: STATIC_TILE_SIZE,
            frame_width: 0,
            frame_height: 0,
            current_frame_hash: 0,
            current_tile_hashes: Vec::new(),
            stable_since: None,
            sent_frame_hash: None,
            sent_tile_hashes: Vec::new(),
            generation: 0,
        }
    }

    /// Marks active motion so any in-progress settle timer restarts cleanly and the next
    /// post-motion settle sends a complete full-frame refresh (matching viewers that free
    /// their [`StaticOverlayBuffer`] during motion).
    pub fn note_motion(&mut self) {
        self.stable_since = None;
        self.sent_frame_hash = None;
        self.sent_tile_hashes.clear();
    }

    /// Forces the next settled frame to send a full-frame refresh (e.g. when a new peer joins).
    pub fn invalidate_sent(&mut self) {
        self.sent_frame_hash = None;
        self.sent_tile_hashes.clear();
    }

    /// Resets frame hashes and settle state (e.g. on display switch or resolution change)
    /// while preserving monotonically increasing `generation` numbers.
    pub fn reset(&mut self) {
        self.frame_width = 0;
        self.frame_height = 0;
        self.current_frame_hash = 0;
        self.current_tile_hashes.clear();
        self.stable_since = None;
        self.sent_frame_hash = None;
        self.sent_tile_hashes.clear();
    }

    /// Returns `true` when the latest observed frame has already been transmitted.
    pub fn is_settled_sent(&self) -> bool {
        self.stable_since.is_some() && self.sent_frame_hash == Some(self.current_frame_hash)
    }

    /// Observes a packed 32-bit RGBA frame and emits a QOI RGB24 [`StaticFrameBatch`] once
    /// pixels remain unchanged for `settle_duration` and differ from the last sent static frame.
    pub fn observe_rgba(
        &mut self,
        width: u16,
        height: u16,
        rgba: &[u8],
        now: Instant,
    ) -> Option<StaticFrameBatch> {
        self.observe_frame(width, height, rgba, PixelOrder::Rgba, now)
    }

    /// Observes a packed 32-bit BGRA frame and emits a QOI RGB24 [`StaticFrameBatch`] once
    /// pixels remain unchanged for `settle_duration` and differ from the last sent static frame.
    #[allow(dead_code)]
    pub fn observe_bgra(
        &mut self,
        width: u16,
        height: u16,
        bgra: &[u8],
        now: Instant,
    ) -> Option<StaticFrameBatch> {
        self.observe_frame(width, height, bgra, PixelOrder::Bgra, now)
    }

    pub fn observe_frame(
        &mut self,
        width: u16,
        height: u16,
        pixels: &[u8],
        order: PixelOrder,
        now: Instant,
    ) -> Option<StaticFrameBatch> {
        if width == 0
            || height == 0
            || width > MAX_STATIC_DIMENSION
            || height > MAX_STATIC_DIMENSION
        {
            return None;
        }
        let Ok((tile_hashes, frame_hash)) =
            compute_tile_hashes(pixels, width, height, order, self.tile_size)
        else {
            return None;
        };

        if width != self.frame_width || height != self.frame_height {
            self.reset();
            self.frame_width = width;
            self.frame_height = height;
        }

        if self.stable_since.is_none() || frame_hash != self.current_frame_hash {
            self.current_frame_hash = frame_hash;
            self.current_tile_hashes = tile_hashes;
            self.stable_since = Some(now);
            return None;
        }

        let stable_since = self.stable_since?;
        if now.saturating_duration_since(stable_since) < self.settle_duration {
            return None;
        }
        if self.sent_frame_hash == Some(frame_hash) {
            return None;
        }

        let next_gen = self.generation.saturating_add(1).max(1);
        let batch = build_dirty_static_batch(
            next_gen,
            pixels,
            width,
            height,
            order,
            self.tile_size,
            &self.sent_tile_hashes,
            &tile_hashes,
        )
        .ok()
        .flatten()?;

        self.generation = next_gen;
        self.sent_frame_hash = Some(frame_hash);
        self.sent_tile_hashes = tile_hashes;
        Some(batch)
    }
}

/// Lock-free atomic motion signal shared between `ActiveBroadcast::fanout_video` and
/// [`HostStaticOverlayWatcher`].
pub struct StaticMotionSignal {
    origin: Instant,
    last_motion_ms: AtomicU64,
    motion_seq: AtomicU64,
    last_video_ms: AtomicU64,
    reset_epoch: AtomicU64,
    worker_parked: AtomicBool,
}

impl StaticMotionSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            origin: Instant::now(),
            last_motion_ms: AtomicU64::new(0),
            motion_seq: AtomicU64::new(0),
            last_video_ms: AtomicU64::new(0),
            reset_epoch: AtomicU64::new(0),
            worker_parked: AtomicBool::new(false),
        })
    }

    /// Records an encoded video frame on the host hot path using only atomic loads/stores.
    /// Returns `true` only on the single transition waking a parked idle worker.
    pub fn note_video_frame(&self, encoded_bytes: usize, is_keyframe: bool, now: Instant) -> bool {
        let now_ms = (now.saturating_duration_since(self.origin).as_millis() as u64).max(1);
        let prev_video_ms = self.last_video_ms.swap(now_ms, Ordering::Relaxed);
        let dt_ms = now_ms.saturating_sub(prev_video_ms);
        if is_keyframe
            || prev_video_ms == 0
            || dt_ms < MOTION_KEEPALIVE_MIN_GAP.as_millis() as u64
            || encoded_bytes > HOST_MOTION_MIN_BYTES
        {
            self.last_motion_ms.store(now_ms, Ordering::SeqCst);
            self.motion_seq.fetch_add(1, Ordering::SeqCst);
            return self.worker_parked.swap(false, Ordering::SeqCst);
        }
        false
    }

    /// Requests a fresh static RGB broadcast (e.g. when a new viewer connects or display switches).
    pub fn request_refresh(&self) {
        self.reset_epoch.fetch_add(1, Ordering::SeqCst);
        self.worker_parked.store(false, Ordering::SeqCst);
    }

    fn ms_since_motion(&self, now: Instant) -> u64 {
        let last = self.last_motion_ms.load(Ordering::SeqCst);
        if last == 0 {
            return u64::MAX;
        }
        let now_ms = (now.saturating_duration_since(self.origin).as_millis() as u64).max(1);
        now_ms.saturating_sub(last)
    }

    fn motion_seq(&self) -> u64 {
        self.motion_seq.load(Ordering::SeqCst)
    }

    fn reset_epoch(&self) -> u64 {
        self.reset_epoch.load(Ordering::SeqCst)
    }

    fn park_until_event(&self, stop: &AtomicBool, seen_motion: u64, seen_epoch: u64) {
        self.worker_parked.store(true, Ordering::SeqCst);
        if !stop.load(Ordering::SeqCst)
            && self.motion_seq() == seen_motion
            && self.reset_epoch() == seen_epoch
        {
            thread::park();
        }
        self.worker_parked.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StaticCaptureTarget {
    display_id: Option<u32>,
    width: u16,
    height: u16,
    hdr: bool,
}

type CaptureRgbaFn = Arc<dyn Fn(Option<u32>, u16, u16) -> Option<Vec<u8>> + Send + Sync>;

/// Low-priority background worker that captures 4:4:4 RGBA snapshots only after the host screen
/// has settled and transmits lossless QOI RGB24 batches off the capture/encode hot thread.
///
/// Parks indefinitely (zero wakeups, zero idle CPU, zero retained framebuffers) when idle after
/// sending the settled frame, when no QUIC viewer is connected, or while streaming HDR.
pub struct HostStaticOverlayWatcher {
    stop: Arc<AtomicBool>,
    target: Arc<StdMutex<StaticCaptureTarget>>,
    motion: Arc<StaticMotionSignal>,
    worker_thread: Option<Thread>,
    worker: Option<JoinHandle<()>>,
}

impl HostStaticOverlayWatcher {
    pub fn start(
        display_id: Option<u32>,
        format: Format,
        has_peers: Arc<dyn Fn() -> bool + Send + Sync>,
        send_batch: Arc<dyn Fn(StaticFrameBatch) + Send + Sync>,
    ) -> Self {
        Self::start_with_capture(
            display_id,
            format,
            Duration::from_millis(STATIC_SETTLE_MS),
            env_enabled(),
            has_peers,
            send_batch,
            Arc::new(capture_monitor_rgba),
        )
    }

    fn start_with_capture(
        display_id: Option<u32>,
        format: Format,
        settle_delay: Duration,
        enabled: bool,
        has_peers: Arc<dyn Fn() -> bool + Send + Sync>,
        send_batch: Arc<dyn Fn(StaticFrameBatch) + Send + Sync>,
        capture_rgba: CaptureRgbaFn,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let motion = StaticMotionSignal::new();
        let target = Arc::new(StdMutex::new(StaticCaptureTarget {
            display_id,
            width: format.width,
            height: format.height,
            hdr: format.hdr,
        }));

        if !enabled {
            return Self {
                stop,
                target,
                motion,
                worker_thread: None,
                worker: None,
            };
        }

        let worker_stop = stop.clone();
        let worker_target = target.clone();
        let worker_motion = motion.clone();
        let worker = thread::Builder::new()
            .name("host-static-rgb".into())
            .spawn(move || {
                // Sample 1 fires after half the settle delay (~75 ms quiet) and sample 2 confirms
                // pixel stability >= 75 ms later, yielding an end-to-end ~150 ms settle window.
                let half_settle_ms = (settle_delay.as_millis() as u64 / 2).max(10);
                let poll_quiet = Duration::from_millis(
                    half_settle_ms.min(HOST_STATIC_POLL_QUIET.as_millis() as u64),
                );
                let mut detector = StaticFrameDetector::new(Duration::from_millis(half_settle_ms));
                let mut seen_epoch = 0u64;
                let mut seen_motion = 0u64;
                let mut last_target: Option<StaticCaptureTarget> = None;

                while !worker_stop.load(Ordering::SeqCst) {
                    let current_target = *worker_target
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if last_target != Some(current_target) {
                        detector.reset();
                        last_target = Some(current_target);
                    }
                    let epoch = worker_motion.reset_epoch();
                    if epoch != seen_epoch {
                        seen_epoch = epoch;
                        detector.invalidate_sent();
                    }
                    let motion_seq = worker_motion.motion_seq();
                    if motion_seq != seen_motion {
                        seen_motion = motion_seq;
                        detector.note_motion();
                    }

                    // Park indefinitely (0 CPU) when streaming HDR or when no QUIC peers exist.
                    if current_target.hdr || !has_peers() {
                        detector.note_motion();
                        worker_motion.park_until_event(&worker_stop, seen_motion, seen_epoch);
                        continue;
                    }

                    let now = Instant::now();
                    let quiet_ms = worker_motion.ms_since_motion(now);
                    if quiet_ms < half_settle_ms {
                        detector.note_motion();
                        let wait_ms = half_settle_ms
                            .saturating_sub(quiet_ms)
                            .clamp(10, half_settle_ms);
                        thread::park_timeout(Duration::from_millis(wait_ms));
                        continue;
                    }

                    // Already sent the single static burst for this settled period: park with
                    // zero wakeups until new motion, peer join, display switch, or shutdown.
                    if detector.is_settled_sent() {
                        worker_motion.park_until_event(&worker_stop, seen_motion, seen_epoch);
                        continue;
                    }

                    let Some(rgba) = capture_rgba(
                        current_target.display_id,
                        current_target.width,
                        current_target.height,
                    ) else {
                        thread::park_timeout(HOST_STATIC_RETRY_BACKOFF);
                        continue;
                    };

                    // Abort silently if new motion or refresh arrived while capturing/encoding.
                    if worker_stop.load(Ordering::SeqCst)
                        || worker_motion.motion_seq() != seen_motion
                        || worker_motion.reset_epoch() != seen_epoch
                    {
                        detector.note_motion();
                        continue;
                    }

                    let maybe_batch = detector.observe_rgba(
                        current_target.width,
                        current_target.height,
                        &rgba,
                        Instant::now(),
                    );
                    // Drop the temporary RGBA capture buffer immediately before sending or parking.
                    drop(rgba);

                    if let Some(batch) = maybe_batch
                        && worker_motion.motion_seq() == seen_motion
                        && worker_motion.reset_epoch() == seen_epoch
                    {
                        send_batch(batch);
                    }

                    if detector.is_settled_sent() {
                        worker_motion.park_until_event(&worker_stop, seen_motion, seen_epoch);
                    } else {
                        thread::park_timeout(poll_quiet);
                    }
                }
            })
            .ok();
        let worker_thread = worker.as_ref().map(|handle| handle.thread().clone());

        Self {
            stop,
            target,
            motion,
            worker_thread,
            worker,
        }
    }

    pub fn note_video_frame(&self, encoded_bytes: usize, is_keyframe: bool) {
        if self
            .motion
            .note_video_frame(encoded_bytes, is_keyframe, Instant::now())
            && let Some(thread) = self.worker_thread.as_ref()
        {
            thread.unpark();
        }
    }

    pub fn on_peer_joined(&self) {
        self.motion.request_refresh();
        if let Some(thread) = self.worker_thread.as_ref() {
            thread.unpark();
        }
    }

    pub fn update_target(&self, display_id: Option<u32>, format: Format) {
        *self
            .target
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = StaticCaptureTarget {
            display_id,
            width: format.width,
            height: format.height,
            hdr: format.hdr,
        };
        self.motion.request_refresh();
        if let Some(thread) = self.worker_thread.as_ref() {
            thread.unpark();
        }
    }
}

impl Drop for HostStaticOverlayWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.motion.request_refresh();
        if let Some(thread) = self.worker_thread.take() {
            thread.unpark();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn capture_monitor_rgba(display_id: Option<u32>, target_w: u16, target_h: u16) -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    if crate::platform::macos_power::is_screen_locked() {
        return None;
    }

    let monitors = xcap::Monitor::all().ok()?;
    let monitor = match display_id {
        Some(id) => monitors
            .iter()
            .find(|m| m.id().ok() == Some(id))
            .or_else(|| monitors.iter().find(|m| m.is_primary().ok() == Some(true)))
            .or_else(|| monitors.first()),
        None => monitors
            .iter()
            .find(|m| m.is_primary().ok() == Some(true))
            .or_else(|| monitors.first()),
    }?;

    let captured = monitor.capture_image().ok()?;
    let dst_w = u32::from(target_w);
    let dst_h = u32::from(target_h);
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn remoters_macos_convert_rgba_to_srgb(
                display_id: u32,
                src_rgba: *const u8,
                src_w: u32,
                src_h: u32,
                target_w: u32,
                target_h: u32,
                out_rgba: *mut u8,
            ) -> bool;
        }
        let resolved_display_id = monitor.id().ok().or(display_id).unwrap_or(0);
        let src_w = captured.width();
        let src_h = captured.height();
        let raw = captured.into_raw();
        if let Some(byte_len) = dst_w.checked_mul(dst_h).and_then(|px| px.checked_mul(4))
            && byte_len > 0
        {
            let mut out = vec![0u8; byte_len as usize];
            let ok = unsafe {
                remoters_macos_convert_rgba_to_srgb(
                    resolved_display_id,
                    raw.as_ptr(),
                    src_w,
                    src_h,
                    dst_w,
                    dst_h,
                    out.as_mut_ptr(),
                )
            };
            if ok {
                for px in out.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                return Some(out);
            }
        }
        if src_w == dst_w && src_h == dst_h {
            return Some(raw);
        }
        let img = RgbaImage::from_raw(src_w, src_h, raw)?;
        let resized = image::imageops::resize(&img, dst_w, dst_h, FilterType::Triangle);
        return Some(resized.into_raw());
    }
    #[cfg(not(target_os = "macos"))]
    {
        if captured.width() == dst_w && captured.height() == dst_h {
            Some(captured.into_raw())
        } else {
            let resized = image::imageops::resize(&captured, dst_w, dst_h, FilterType::Triangle);
            Some(resized.into_raw())
        }
    }
}

/// Returns `true` if an incoming decoded video frame represents real visual motion (or user-driven
/// update) rather than a 200 ms static-screen encoder keepalive skip-P-frame.
pub fn is_motion_video_frame(
    prev_frame_at: Option<Instant>,
    last_local_input_at: Option<Instant>,
    encoded_bytes: usize,
    now: Instant,
) -> bool {
    if last_local_input_at
        .is_some_and(|t| now.saturating_duration_since(t) <= LOCAL_INPUT_MOTION_GRACE)
    {
        return true;
    }
    if encoded_bytes > MOTION_KEEPALIVE_MAX_BYTES {
        return true;
    }
    if prev_frame_at.is_some_and(|t| now.saturating_duration_since(t) < MOTION_KEEPALIVE_MIN_GAP) {
        return true;
    }
    false
}

/// Lazily allocated full-color BGRA overlay buffer + GPUI `RenderImage`.
/// Dropped immediately on motion so 0 bytes remain resident during active video playback.
pub struct StaticOverlayBuffer {
    width: u16,
    height: u16,
    bgra: Vec<u8>,
    image: Arc<gpui::RenderImage>,
}

/// Viewer-side full-color RGB overlay lifecycle manager.
/// Holds `buffer: Option<StaticOverlayBuffer>` (`None` during motion -> 0 bytes allocated).
#[derive(Default)]
pub struct StaticOverlayState {
    buffer: Option<StaticOverlayBuffer>,
    generation: u64,
    applied_at_video_seq: u64,
    last_video_frame_at: Option<Instant>,
    last_local_input_at: Option<Instant>,
}

impl StaticOverlayState {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_active(&self) -> bool {
        self.buffer.is_some()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn allocated_bytes(&self) -> usize {
        self.buffer.as_ref().map_or(0, |buf| buf.bgra.capacity())
    }

    pub fn active_image(&self) -> Option<Arc<gpui::RenderImage>> {
        self.buffer.as_ref().map(|buf| buf.image.clone())
    }

    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub fn bgra_bytes(&self) -> Option<&[u8]> {
        self.buffer.as_ref().map(|buf| buf.bgra.as_slice())
    }

    /// Records local viewer input (clicks, keys, scrolls) so the next arriving video frame
    /// clears and frees the static overlay immediately with zero ghosting.
    pub fn note_local_input(&mut self, now: Instant) {
        self.last_local_input_at = Some(now);
    }

    /// Lazily allocates (or reuses at matching dimensions) [`StaticOverlayBuffer`], decodes
    /// QOI RGB patches into BGRA pixels, and builds a fresh `gpui::RenderImage` for 1:1
    /// presentation over the 4:2:0 video surface.
    ///
    /// Returns `(applied, replaced_old_image)` where `replaced_old_image` should be passed to
    /// `window.drop_image(...)` to release GPU texture memory cleanly.
    pub fn apply_batch(
        &mut self,
        batch: &StaticFrameBatch,
        current_video_seq: u64,
    ) -> Result<(bool, Option<Arc<gpui::RenderImage>>)> {
        batch.validate()?;
        if batch.generation < self.generation {
            return Ok((false, None));
        }

        let needed = usize::from(batch.frame_width) * usize::from(batch.frame_height) * 4;
        let (mut bgra, replaced) = match self.buffer.take() {
            Some(buf)
                if buf.width == batch.frame_width
                    && buf.height == batch.frame_height
                    && buf.bgra.len() == needed =>
            {
                (buf.bgra, Some(buf.image))
            }
            Some(buf) => (vec![0u8; needed], Some(buf.image)),
            None => (vec![0u8; needed], None),
        };

        for patch in &batch.patches {
            decode_qoi_into_rect(
                &patch.qoi_rgb,
                &mut bgra,
                batch.frame_width,
                batch.frame_height,
                PixelOrder::Bgra,
                patch.x,
                patch.y,
                patch.width,
                patch.height,
            )?;
        }

        let img = RgbaImage::from_raw(
            u32::from(batch.frame_width),
            u32::from(batch.frame_height),
            bgra.clone(),
        )
        .ok_or_else(|| anyhow::anyhow!("Failed to build BGRA RenderImage buffer."))?;
        let render_image = Arc::new(gpui::RenderImage::new(smallvec::smallvec![
            image::Frame::new(img)
        ]));

        self.buffer = Some(StaticOverlayBuffer {
            width: batch.frame_width,
            height: batch.frame_height,
            bgra,
            image: render_image,
        });
        self.generation = batch.generation;
        self.applied_at_video_seq = current_video_seq;
        Ok((true, replaced))
    }

    /// Called on every presented decoded video frame. Immediately drops and frees the entire
    /// [`StaticOverlayBuffer`] (`self.buffer = None`, 0 bytes resident) as soon as a motion
    /// video frame or resolution change arrives so scrolling and dragging have zero ghosting
    /// and zero idle RAM overhead.
    pub fn on_video_frame(
        &mut self,
        new_video_seq: u64,
        frame_width: u32,
        frame_height: u32,
        encoded_bytes: usize,
        now: Instant,
    ) -> Option<Arc<gpui::RenderImage>> {
        let resolution_changed = self.buffer.as_ref().is_some_and(|buf| {
            u32::from(buf.width) != frame_width || u32::from(buf.height) != frame_height
        });
        let motion = resolution_changed
            || is_motion_video_frame(
                self.last_video_frame_at,
                self.last_local_input_at,
                encoded_bytes,
                now,
            );
        self.last_video_frame_at = Some(now);
        if self.buffer.is_some()
            && (resolution_changed || (motion && new_video_seq > self.applied_at_video_seq))
        {
            self.buffer.take().map(|buf| buf.image)
        } else {
            None
        }
    }

    /// Immediately drops and frees [`StaticOverlayBuffer`] (0 bytes resident) and returns its
    /// `gpui::RenderImage` for `window.drop_image(...)`.
    pub fn clear_active(&mut self) -> Option<Arc<gpui::RenderImage>> {
        self.buffer.take().map(|buf| buf.image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_rgba(w: u16, h: u16, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
        for _ in 0..(usize::from(w) * usize::from(h)) {
            out.extend_from_slice(&[r, g, b, 255]);
        }
        out
    }

    #[test]
    fn host_detector_stays_silent_during_motion_and_emits_once_after_settle() {
        let mut detector = StaticFrameDetector::default();
        let t0 = Instant::now();

        // Active motion every 16 ms -> never emits.
        for step in 0..20u64 {
            let frame = make_solid_rgba(128, 64, (step * 10) as u8, 40, 80);
            assert!(
                detector
                    .observe_rgba(128, 64, &frame, t0 + Duration::from_millis(step * 16))
                    .is_none()
            );
        }

        // Screen stops changing at t_stop.
        let t_stop = t0 + Duration::from_millis(400);
        let settled_frame = make_solid_rgba(128, 64, 240, 242, 245);
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop)
                .is_none()
        );
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop + Duration::from_millis(149))
                .is_none()
        );

        // At >= STATIC_SETTLE_MS (150ms), emits full-frame batch generation 1.
        let batch1 = detector
            .observe_rgba(
                128,
                64,
                &settled_frame,
                t_stop + Duration::from_millis(STATIC_SETTLE_MS),
            )
            .expect("settled frame should emit static batch");
        assert_eq!(batch1.generation, 1);
        assert_eq!(batch1.patches.len(), 1);
        assert_eq!(
            (batch1.patches[0].width, batch1.patches[0].height),
            (128, 64)
        );
        assert!(detector.is_settled_sent());

        // Capped at <= 1 burst per settled period: repeated observations emit None.
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop + Duration::from_millis(500))
                .is_none()
        );
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop + Duration::from_secs(5))
                .is_none()
        );

        // Localized edit in the right 64x64 tile (no intermediate motion) -> emits only dirty tile.
        let mut edited = settled_frame.clone();
        for y in 8..24usize {
            for x in 70..120usize {
                let off = (y * 128 + x) * 4;
                edited[off..off + 4].copy_from_slice(&[12, 34, 200, 255]);
            }
        }
        let t_edit = t_stop + Duration::from_secs(6);
        assert!(detector.observe_rgba(128, 64, &edited, t_edit).is_none());
        let batch2 = detector
            .observe_rgba(
                128,
                64,
                &edited,
                t_edit + Duration::from_millis(STATIC_SETTLE_MS),
            )
            .expect("re-settled edited frame should emit dirty patch");
        assert_eq!(batch2.generation, 2);
        assert_eq!(batch2.patches.len(), 1);
        assert_eq!(
            (
                batch2.patches[0].x,
                batch2.patches[0].y,
                batch2.patches[0].width,
                batch2.patches[0].height
            ),
            (64, 0, 64, 64)
        );

        // Explicit motion invalidates sent tiles so next settle sends a full-frame refresh
        // (matching viewer freeing its StaticOverlayBuffer on motion).
        detector.note_motion();
        let t_after_motion = t_edit + Duration::from_secs(1);
        assert!(
            detector
                .observe_rgba(128, 64, &edited, t_after_motion)
                .is_none()
        );
        let batch3 = detector
            .observe_rgba(
                128,
                64,
                &edited,
                t_after_motion + Duration::from_millis(STATIC_SETTLE_MS),
            )
            .expect("post-motion settle emits full frame");
        assert_eq!(batch3.generation, 3);
        assert_eq!(batch3.patches.len(), 1);
        assert_eq!(
            (
                batch3.patches[0].x,
                batch3.patches[0].y,
                batch3.patches[0].width,
                batch3.patches[0].height
            ),
            (0, 0, 128, 64)
        );
    }

    #[test]
    fn viewer_overlay_frees_buffer_on_motion_and_reallocates_lazily() {
        let mut detector = StaticFrameDetector::new(Duration::from_millis(150));
        let mut overlay = StaticOverlayState::new();
        let t0 = Instant::now();

        // Starts with 0 bytes allocated.
        assert!(!overlay.is_active());
        assert_eq!(overlay.allocated_bytes(), 0);

        let frame1 = make_solid_rgba(128, 64, 10, 120, 230);
        detector.observe_rgba(128, 64, &frame1, t0);
        let batch1 = detector
            .observe_rgba(128, 64, &frame1, t0 + Duration::from_millis(150))
            .unwrap();

        let (applied, old) = overlay.apply_batch(&batch1, 10).unwrap();
        assert!(applied);
        assert!(old.is_none());
        assert!(overlay.is_active());
        assert_eq!(overlay.generation(), 1);
        assert!(overlay.allocated_bytes() >= 128 * 64 * 4);
        // Check BGRA pixel ordering (R=10, G=120, B=230 -> BGRA [230, 120, 10, 255]).
        assert_eq!(&overlay.bgra_bytes().unwrap()[0..4], &[230, 120, 10, 255]);

        // Static keepalive (tiny P-frame after 200 ms, no local input) preserves overlay.
        let t_ka1 = t0 + Duration::from_millis(400);
        assert!(overlay.on_video_frame(11, 128, 64, 1200, t_ka1).is_none());
        assert!(overlay.is_active());
        let t_ka2 = t_ka1 + Duration::from_millis(200);
        assert!(overlay.on_video_frame(12, 128, 64, 1500, t_ka2).is_none());
        assert!(overlay.is_active());

        // Incremental dirty-rect update while still settled updates only changed tile.
        let mut frame2 = frame1.clone();
        let off = (10 * 128 + 70) * 4;
        frame2[off..off + 4].copy_from_slice(&[255, 50, 5, 255]);
        let t_edit = t_ka2 + Duration::from_millis(50);
        detector.observe_rgba(128, 64, &frame2, t_edit);
        let batch2 = detector
            .observe_rgba(128, 64, &frame2, t_edit + Duration::from_millis(150))
            .unwrap();
        let (applied2, replaced2) = overlay.apply_batch(&batch2, 12).unwrap();
        assert!(applied2);
        assert!(replaced2.is_some());
        assert_eq!(overlay.generation(), 2);
        assert_eq!(&overlay.bgra_bytes().unwrap()[0..4], &[230, 120, 10, 255]);
        assert_eq!(
            &overlay.bgra_bytes().unwrap()[off..off + 4],
            &[5, 50, 255, 255]
        );

        // Real motion video frame immediately drops/frees the entire StaticOverlayBuffer (0 bytes!).
        let t_motion = t_edit + Duration::from_millis(166);
        let cleared = overlay.on_video_frame(13, 128, 64, 24_000, t_motion);
        assert!(cleared.is_some());
        assert!(!overlay.is_active());
        assert_eq!(overlay.allocated_bytes(), 0);
        assert!(overlay.bgra_bytes().is_none());

        // Stale older generation is rejected without allocating.
        let mut stale = batch1.clone();
        stale.generation = 1;
        let (stale_applied, _) = overlay.apply_batch(&stale, 13).unwrap();
        assert!(!stale_applied);
        assert_eq!(overlay.allocated_bytes(), 0);

        // Post-motion settle lazily re-allocates and restores full-color overlay.
        detector.note_motion();
        let t_resettled = t_motion + Duration::from_millis(200);
        detector.observe_rgba(128, 64, &frame2, t_resettled);
        let batch3 = detector
            .observe_rgba(128, 64, &frame2, t_resettled + Duration::from_millis(150))
            .unwrap();
        let (applied3, _) = overlay.apply_batch(&batch3, 13).unwrap();
        assert!(applied3);
        assert!(overlay.is_active());
        assert_eq!(
            &overlay.bgra_bytes().unwrap()[off..off + 4],
            &[5, 50, 255, 255]
        );

        // Local input (e.g. typing a single character) causes even a tiny next video frame to free buffer.
        let t_key = t_resettled + Duration::from_millis(400);
        overlay.note_local_input(t_key);
        assert!(
            overlay
                .on_video_frame(14, 128, 64, 900, t_key + Duration::from_millis(210))
                .is_some()
        );
        assert!(!overlay.is_active());
        assert_eq!(overlay.allocated_bytes(), 0);
    }

    #[test]
    fn watcher_emits_new_settled_frame_after_motion_even_with_delayed_wakeup() {
        use std::sync::mpsc;

        let frame = Arc::new(StdMutex::new(make_solid_rgba(128, 64, 20, 40, 80)));
        let capture_frame = frame.clone();
        let (tx, rx) = mpsc::channel();
        let format = Format {
            codec: remoters_core::video::Codec::H264,
            width: 128,
            height: 64,
            frames_per_second: 60,
            hdr: false,
        };

        let watcher = HostStaticOverlayWatcher::start_with_capture(
            None,
            format,
            Duration::from_millis(40),
            true,
            Arc::new(|| true),
            Arc::new(move |batch| {
                let _ = tx.send(batch);
            }),
            Arc::new(move |_, _, _| Some(capture_frame.lock().unwrap().clone())),
        );

        let batch1 = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("initial settled static batch should be emitted");
        assert_eq!(batch1.generation, 1);

        // Wait until the worker enters its indefinite idle park.
        let park_deadline = Instant::now() + Duration::from_secs(2);
        while !watcher.motion.worker_parked.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < park_deadline,
                "watcher should park after sending settled batch"
            );
            thread::sleep(Duration::from_millis(5));
        }

        // Sleep past half_settle_ms (20 ms) from origin, update the frame, and record a motion
        // event whose timestamp is already >= half_settle_ms in the past (simulating scheduling
        // delay where quiet_ms >= half_settle_ms by the time the worker wakes up).
        thread::sleep(Duration::from_millis(40));
        *frame.lock().unwrap() = make_solid_rgba(128, 64, 200, 100, 30);
        let delayed_motion_time = Instant::now() - Duration::from_millis(30);
        let should_unpark = watcher
            .motion
            .note_video_frame(24_000, false, delayed_motion_time);
        assert!(should_unpark, "motion must wake the parked worker");
        watcher.worker_thread.as_ref().unwrap().unpark();

        let batch2 = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("post-motion settled batch must not be dropped after delayed wakeup");
        assert_eq!(batch2.generation, 2);

        // Verify the new frame pixels were actually encoded in batch2.
        let mut overlay = StaticOverlayState::new();
        let (applied, _) = overlay.apply_batch(&batch2, 1).unwrap();
        assert!(applied);
        assert_eq!(&overlay.bgra_bytes().unwrap()[0..4], &[30, 100, 200, 255]);
    }

    #[test]
    fn static_motion_signal_first_ms_and_dekker_park_never_lose_wakeup() {
        let signal = StaticMotionSignal::new();
        signal.worker_parked.store(true, Ordering::SeqCst);

        // Motion in the first 1 ms (elapsed == 0 ms) must still advance motion_seq and store >= 1.
        assert!(signal.note_video_frame(20_000, false, signal.origin));
        assert_eq!(signal.motion_seq(), 1);
        assert_eq!(signal.last_motion_ms.load(Ordering::SeqCst), 1);

        // Stress-test Dekker park/unpark handoff across two threads for zero lost wakeups.
        let stop = Arc::new(AtomicBool::new(false));
        let wakes = Arc::new(AtomicU64::new(0));
        let mut seen = signal.motion_seq();
        let w_signal = signal.clone();
        let w_stop = stop.clone();
        let w_wakes = wakes.clone();

        let worker = thread::spawn(move || {
            while !w_stop.load(Ordering::SeqCst) {
                w_signal.park_until_event(&w_stop, seen, 0);
                let cur = w_signal.motion_seq();
                if cur != seen {
                    seen = cur;
                    w_wakes.fetch_add(1, Ordering::SeqCst);
                }
            }
        });

        let target_cycles = 500u64;
        for i in 1..=target_cycles {
            let before = wakes.load(Ordering::SeqCst);
            let now = signal.origin + Duration::from_millis(i * 10);
            if signal.note_video_frame(24_000, false, now) {
                worker.thread().unpark();
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while wakes.load(Ordering::SeqCst) == before {
                assert!(
                    Instant::now() < deadline,
                    "lost wakeup detected at cycle {i}"
                );
                thread::yield_now();
            }
        }

        stop.store(true, Ordering::SeqCst);
        worker.thread().unpark();
        worker.join().unwrap();
    }

    #[test]
    fn parses_static_rgb_env_toggle() {
        assert!(parse_env_enabled(None));
        assert!(parse_env_enabled(Some("")));
        assert!(parse_env_enabled(Some("1")));
        assert!(parse_env_enabled(Some("true")));
        assert!(!parse_env_enabled(Some("0")));
        assert!(!parse_env_enabled(Some("false")));
        assert!(!parse_env_enabled(Some("OFF")));
        assert!(!parse_env_enabled(Some("no")));
    }
}
