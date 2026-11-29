//! Desktop viewer Instant Replay & in-session Instant Rewind (DVR) controller.
//!
//! Feeds incoming compressed video access units and audio packets into a bounded
//! [`ReplayRingBuffer`] on the hot path (single lock, zero transcoding), exports fast-start
//! `.mp4` replay clips atomically on a background worker, and drives interactive in-session
//! rewind/scrubbing using the platform hardware decoder without interrupting the live session.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use remoters_core::{
    replay::{
        MAX_REPLAY_BYTES, RecordedAudioPacket, RecordedVideoPacket, ReplayDurationPreset,
        ReplayRingBuffer, ReplaySnapshot, mux_snapshot_to_mp4,
    },
    session::AudioFrame,
    video::{Format, ReceivedFrame},
};
use tokio::sync::Notify;

use crate::{codec::Decoder, platform::VideoFrame};

/// Snapshot of the replay ring buffer's current fill and configuration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReplayBufferStatus {
    pub preset: ReplayDurationPreset,
    pub buffered_ms: u64,
    pub gop_count: usize,
    pub frame_count: usize,
    pub total_bytes: usize,
}

impl ReplayBufferStatus {
    pub fn has_frames(self) -> bool {
        self.frame_count > 0
    }
}

/// Metadata returned when an instant replay `.mp4` clip is written to disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedReplayClip {
    pub path: PathBuf,
    pub duration_secs: u32,
    pub size_bytes: u64,
    pub video_frames: usize,
    pub audio_packets: usize,
}

/// UI toast state displayed after saving a replay clip.
#[derive(Clone, Debug)]
pub struct SavedClipToast {
    pub path: PathBuf,
    pub duration_secs: u32,
    pub size_bytes: u64,
    pub created_at: Instant,
    pub persist_for_fixture: bool,
}

/// Background replay clip save job tracked on `Viewer`.
pub struct ReplaySaveJob {
    pub rx: Receiver<std::result::Result<SavedReplayClip, String>>,
}

struct ReplayClock {
    origin: Option<Instant>,
    last_rtp: Option<u64>,
    last_video_pts_us: u64,
}

impl ReplayClock {
    fn new() -> Self {
        Self {
            origin: None,
            last_rtp: None,
            last_video_pts_us: 0,
        }
    }

    fn reset(&mut self) {
        self.origin = None;
        self.last_rtp = None;
        self.last_video_pts_us = 0;
    }

    fn video_pts_us(&mut self, rtp_timestamp: u64, now: Instant) -> u64 {
        let origin = *self.origin.get_or_insert(now);
        let wall_us = now.saturating_duration_since(origin).as_micros() as u64;
        if let Some(prev_rtp) = self.last_rtp {
            let delta_rtp = rtp_timestamp.wrapping_sub(prev_rtp);
            // Accept sensible forward RTP deltas (up to 5 seconds @ 90 kHz); otherwise
            // resync cleanly to monotonic wall clock.
            if delta_rtp > 0 && delta_rtp <= 90_000 * 5 {
                let delta_us = ((u128::from(delta_rtp) * 1_000_000) + 45_000) / 90_000;
                self.last_video_pts_us = self.last_video_pts_us.saturating_add(delta_us as u64);
                self.last_rtp = Some(rtp_timestamp);
                return self.last_video_pts_us;
            }
        }
        self.last_rtp = Some(rtp_timestamp);
        self.last_video_pts_us = wall_us.max(self.last_video_pts_us);
        self.last_video_pts_us
    }

    fn audio_pts_us(&mut self, now: Instant) -> u64 {
        let origin = *self.origin.get_or_insert(now);
        now.saturating_duration_since(origin).as_micros() as u64
    }
}

/// Thread-safe instant replay controller owned by a viewer session.
///
/// When the preset is [`ReplayDurationPreset::Off`] (the default), the underlying
/// [`ReplayRingBuffer`] is `None` (zero heap allocation) and hot-path video/audio hooks return
/// immediately after a single relaxed atomic check without locking or cloning packets.
pub struct ReplayDvr {
    enabled: AtomicBool,
    preset_secs: AtomicU32,
    buffer: Mutex<Option<ReplayRingBuffer>>,
    clock: Mutex<ReplayClock>,
    format: Mutex<Option<Format>>,
}

impl ReplayDvr {
    pub fn new(preset: ReplayDurationPreset) -> Self {
        let buffer = preset
            .is_enabled()
            .then(|| ReplayRingBuffer::new(preset.duration(), MAX_REPLAY_BYTES));
        Self {
            enabled: AtomicBool::new(preset.is_enabled()),
            preset_secs: AtomicU32::new(preset.as_secs()),
            buffer: Mutex::new(buffer),
            clock: Mutex::new(ReplayClock::new()),
            format: Mutex::new(None),
        }
    }

    pub fn set_format(&self, format: Format) {
        *self
            .format
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(format);
    }

    pub fn format(&self) -> Option<Format> {
        *self
            .format
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn preset(&self) -> ReplayDurationPreset {
        ReplayDurationPreset::from_secs(self.preset_secs.load(Ordering::Acquire))
    }

    pub fn set_preset(&self, preset: ReplayDurationPreset) {
        if !preset.is_enabled() {
            // Disable hot-path recording first, then immediately drop the ring buffer so all
            // buffered packets and VecDeque capacities are freed with zero lingering RAM.
            self.enabled.store(false, Ordering::Release);
            self.preset_secs.store(0, Ordering::Release);
            *self
                .buffer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            self.clock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .reset();
            return;
        }
        {
            let mut slot = self
                .buffer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match slot.as_mut() {
                Some(buf) => buf.set_max_duration(preset.duration()),
                None => *slot = Some(ReplayRingBuffer::new(preset.duration(), MAX_REPLAY_BYTES)),
            }
        }
        self.preset_secs.store(preset.as_secs(), Ordering::Release);
        self.enabled.store(true, Ordering::Release);
    }

    /// Hot-path compressed video recorder. Single atomic check (zero alloc, zero clone) when `Off`.
    pub fn record_video(&self, frame: &ReceivedFrame, is_keyframe: bool, width: u16, height: u16) {
        if !self.enabled.load(Ordering::Relaxed) || frame.bytes.is_empty() {
            return;
        }
        let pts_us = self
            .clock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .video_pts_us(frame.rtp_timestamp, Instant::now());
        let packet = RecordedVideoPacket::from_slice(
            pts_us,
            is_keyframe,
            frame.codec,
            width,
            height,
            &frame.bytes,
        );
        if let Some(buf) = self
            .buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            buf.push_video(packet);
        }
    }

    /// Hot-path PCM audio recorder matching the viewer's incoming `AudioFrame` stream.
    /// Zero alloc / zero clone when `Off`.
    pub fn record_audio_pcm(&self, frame: &AudioFrame) {
        if !self.enabled.load(Ordering::Relaxed) || frame.pcm.is_empty() {
            return;
        }
        let pts_us = self
            .clock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .audio_pts_us(Instant::now());
        let packet =
            RecordedAudioPacket::pcm_i16(pts_us, frame.sample_rate, frame.channels, &frame.pcm);
        if let Some(buf) = self
            .buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            buf.push_audio(packet);
        }
    }

    /// Records a compressed Opus audio packet when Opus audio transport is active.
    #[allow(dead_code)]
    pub fn record_audio_opus(&self, sample_rate: u32, channels: u8, opus_data: Vec<u8>) {
        if !self.enabled.load(Ordering::Relaxed) || opus_data.is_empty() {
            return;
        }
        let pts_us = self
            .clock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .audio_pts_us(Instant::now());
        let packet = RecordedAudioPacket::opus(pts_us, sample_rate, channels, opus_data);
        if let Some(buf) = self
            .buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            buf.push_audio(packet);
        }
    }

    pub fn status(&self) -> ReplayBufferStatus {
        let preset = self.preset();
        let slot = self
            .buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match slot.as_ref() {
            Some(buf) => ReplayBufferStatus {
                preset,
                buffered_ms: buf.buffered_duration().as_millis() as u64,
                gop_count: buf.gop_count(),
                frame_count: buf.video_frame_count(),
                total_bytes: buf.total_bytes(),
            },
            None => ReplayBufferStatus {
                preset,
                buffered_ms: 0,
                gop_count: 0,
                frame_count: 0,
                total_bytes: 0,
            },
        }
    }

    pub fn snapshot_all(&self) -> ReplaySnapshot {
        self.buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(ReplayRingBuffer::snapshot_all)
            .unwrap_or_default()
    }

    pub fn snapshot_last(&self, secs: u32) -> ReplaySnapshot {
        self.buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|buf| buf.snapshot_last(Duration::from_secs(u64::from(secs))))
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn has_allocated_buffer(&self) -> bool {
        self.buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Snapshots the trailing `secs` seconds (aligned to the preceding IDR keyframe), remuxes
    /// into a fast-start `.mp4` with zero re-encoding, and writes atomically via `.part` -> rename.
    pub fn save_last_seconds(&self, secs: u32, output_dir: &Path) -> Result<SavedReplayClip> {
        let snapshot = self.snapshot_last(secs.max(1));
        Self::save_snapshot(&snapshot, output_dir)
    }

    /// Remuxes an existing [`ReplaySnapshot`] into an atomic `.mp4` file in `output_dir`.
    pub fn save_snapshot(snapshot: &ReplaySnapshot, output_dir: &Path) -> Result<SavedReplayClip> {
        ensure!(
            !snapshot.is_empty(),
            "No buffered replay frames available yet."
        );
        let mp4_bytes = mux_snapshot_to_mp4(snapshot)?;
        fs::create_dir_all(output_dir).with_context(|| {
            format!("Failed to create replay directory {}", output_dir.display())
        })?;
        let final_path = unique_replay_path(output_dir, SystemTime::now());
        write_atomic(&final_path, &mp4_bytes)?;
        let duration_secs = ((snapshot.duration_us() + 500_000) / 1_000_000).max(1) as u32;
        Ok(SavedReplayClip {
            path: final_path,
            duration_secs,
            size_bytes: mp4_bytes.len() as u64,
            video_frames: snapshot.video.len(),
            audio_packets: snapshot.audio.len(),
        })
    }

    /// Spawns a non-blocking background clip save job and wakes the UI when complete.
    pub fn spawn_save_last(
        self: &Arc<Self>,
        secs: u32,
        output_dir: PathBuf,
        wake: Arc<Notify>,
    ) -> ReplaySaveJob {
        let dvr = self.clone();
        let (tx, rx) = channel();
        let _ = thread::Builder::new()
            .name("replay-save".into())
            .spawn(move || {
                let res = dvr
                    .save_last_seconds(secs, &output_dir)
                    .map_err(|err| format!("{err:#}"));
                let _ = tx.send(res);
                wake.notify_one();
            });
        ReplaySaveJob { rx }
    }

    /// Spawns a non-blocking background save of an already captured rewind snapshot.
    pub fn spawn_save_snapshot(
        snapshot: Arc<ReplaySnapshot>,
        output_dir: PathBuf,
        wake: Arc<Notify>,
    ) -> ReplaySaveJob {
        let (tx, rx) = channel();
        let _ = thread::Builder::new()
            .name("replay-save".into())
            .spawn(move || {
                let res =
                    Self::save_snapshot(&snapshot, &output_dir).map_err(|err| format!("{err:#}"));
                let _ = tx.send(res);
                wake.notify_one();
            });
        ReplaySaveJob { rx }
    }
}

/// Default per-platform directory where saved Instant Replay clips are stored.
pub fn default_replay_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Movies").join("Remote.rs Replays");
    }
    #[cfg(target_os = "windows")]
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(profile)
            .join("Videos")
            .join("Remote.rs Replays");
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(videos) = std::env::var_os("XDG_VIDEOS_DIR") {
            let p = PathBuf::from(videos);
            if p.is_absolute() {
                return p.join("Remote.rs Replays");
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Videos").join("Remote.rs Replays");
        }
    }
    std::env::temp_dir().join("Remote.rs Replays")
}

/// Reveals a saved replay `.mp4` clip in the system file manager.
pub fn reveal_clip_in_folder(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .with_context(|| format!("Failed to reveal {}", path.display()))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        let arg = format!("/select,{}", path.display());
        Command::new("explorer")
            .arg(arg)
            .spawn()
            .with_context(|| format!("Failed to reveal {}", path.display()))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let target = path.parent().unwrap_or(path);
        Command::new("xdg-open")
            .arg(target)
            .spawn()
            .with_context(|| format!("Failed to reveal {}", path.display()))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = path;
        anyhow::bail!("Reveal in folder is not supported on this platform.")
    }
}

fn format_replay_filename(now: SystemTime, suffix: Option<u32>) -> String {
    let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (year, month, day, hour, minute, second) = unix_secs_to_utc_ymdhms(secs);
    match suffix {
        Some(n) => {
            format!(
                "Remote.rs-Replay-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}-{n}.mp4"
            )
        }
        None => {
            format!(
                "Remote.rs-Replay-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}.mp4"
            )
        }
    }
}

fn unique_replay_path(output_dir: &Path, now: SystemTime) -> PathBuf {
    let base = output_dir.join(format_replay_filename(now, None));
    if !base.exists() {
        return base;
    }
    for n in 1..1000u32 {
        let candidate = output_dir.join(format_replay_filename(now, Some(n)));
        if !candidate.exists() {
            return candidate;
        }
    }
    output_dir.join(format_replay_filename(now, Some(1000)))
}

fn write_atomic(final_path: &Path, bytes: &[u8]) -> Result<()> {
    let file_name = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("Invalid replay output filename.")?;
    let parent = final_path.parent().context("Replay path has no parent.")?;
    let part_path = parent.join(format!(".{file_name}.part"));
    let write_res = (|| -> Result<()> {
        let mut file = fs::File::create(&part_path)
            .with_context(|| format!("Failed to create {}", part_path.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("Failed to write {}", part_path.display()))?;
        file.sync_all()
            .with_context(|| format!("Failed to flush {}", part_path.display()))?;
        drop(file);
        fs::rename(&part_path, final_path).with_context(|| {
            format!(
                "Failed to rename {} to {}",
                part_path.display(),
                final_path.display()
            )
        })?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&part_path);
    }
    write_res
}

/// Howard Hinnant's civil-from-days algorithm: zero-dependency UTC `YYYY-MM-DD HH:MM:SS`.
fn unix_secs_to_utc_ymdhms(unix_secs: u64) -> (i32, u32, u32, u32, u32, u32) {
    let days = (unix_secs / 86_400) as i64;
    let rem = (unix_secs % 86_400) as u32;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m as u32, d as u32, hour, minute, second)
}

// ---------------------------------------------------------------------------
// In-Session Instant Rewind & Scrubbing Controller
// ---------------------------------------------------------------------------

struct RewindCommandState {
    target_us: u64,
    seek_seq: u64,
    playing: bool,
    stopped: bool,
}

struct RewindOutputState {
    latest_frame: Option<VideoFrame>,
    position_us: u64,
    position_seq: u64,
    /// Set to the active `seek_seq` only when playback naturally reaches the end of the snapshot.
    reached_end_seq: Option<u64>,
}

struct RewindWorker {
    cmd: Arc<(Mutex<RewindCommandState>, Condvar)>,
    output: Arc<Mutex<RewindOutputState>>,
    join: Option<JoinHandle<()>>,
}

impl Drop for RewindWorker {
    fn drop(&mut self) {
        {
            let mut state = self.cmd.0.lock().unwrap_or_else(|p| p.into_inner());
            state.stopped = true;
            self.cmd.1.notify_all();
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

/// Active in-session Instant Rewind state held by a `Viewer`.
pub struct RewindController {
    snapshot: Option<Arc<ReplaySnapshot>>,
    pub duration_us: u64,
    pub position_us: u64,
    pub playing: bool,
    pub keyframe_fractions: Vec<f32>,
    pub saved_audio_muted: bool,
    pub current_frame: Option<VideoFrame>,
    pub frame_seq: u64,
    pub scrub_dragging: bool,
    seek_seq: u64,
    worker: Option<RewindWorker>,
}

impl RewindController {
    /// Enters in-session rewind from a live ring buffer snapshot, spawning a dedicated background
    /// hardware decode worker that scrubs cleanly from the nearest preceding keyframe.
    pub fn enter(
        snapshot: ReplaySnapshot,
        format: Format,
        saved_audio_muted: bool,
        wake: Arc<Notify>,
        _window: &gpui::Window,
    ) -> Result<Self> {
        ensure!(
            !snapshot.is_empty(),
            "No buffered replay frames available to rewind."
        );
        let duration_us = snapshot.duration_us();
        // Start slightly rewound (-5s if available, else start of buffer) so entering rewind
        // immediately shows a useful replay moment rather than sitting at 0.0s.
        let initial_pos_us = duration_us.saturating_sub(5_000_000);
        let keyframe_fractions = compute_keyframe_fractions(&snapshot);
        let snapshot = Arc::new(snapshot);

        #[cfg(target_os = "windows")]
        let device = _window
            .d3d11_device()
            .context("Window has no Direct3D device for rewind decoder.")?;
        #[cfg(target_os = "linux")]
        let linux_gpu = _window.linux_gpu_device();

        let cmd = Arc::new((
            Mutex::new(RewindCommandState {
                target_us: initial_pos_us,
                seek_seq: 1,
                playing: false,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let output = Arc::new(Mutex::new(RewindOutputState {
            latest_frame: None,
            position_us: initial_pos_us,
            position_seq: 1,
            reached_end_seq: None,
        }));

        let worker_cmd = cmd.clone();
        let worker_out = output.clone();
        let worker_snap = snapshot.clone();
        let join = thread::Builder::new()
            .name("replay-rewind-decoder".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                let decoder = Decoder::with_format(format);
                #[cfg(target_os = "windows")]
                let decoder = Decoder::with_format(device, format);
                #[cfg(target_os = "linux")]
                let decoder = Decoder::with_gpu_and_format(linux_gpu, format);

                run_rewind_decode_loop(decoder, worker_snap, worker_cmd, worker_out, wake);
            })
            .context("Failed to spawn rewind decoder thread.")?;

        Ok(Self {
            snapshot: Some(snapshot),
            duration_us,
            position_us: initial_pos_us,
            playing: false,
            keyframe_fractions,
            saved_audio_muted,
            current_frame: None,
            frame_seq: 1,
            scrub_dragging: false,
            seek_seq: 1,
            worker: Some(RewindWorker {
                cmd,
                output,
                join: Some(join),
            }),
        })
    }

    /// Creates a UI-only fixture rewind state (no background decoder thread) for `--ui-fixture`.
    pub fn fixture(duration_secs: u32, behind_live_ms: u64, playing: bool) -> Self {
        let duration_us = u64::from(duration_secs) * 1_000_000;
        let behind_us = behind_live_ms.saturating_mul(1_000).min(duration_us);
        let position_us = duration_us.saturating_sub(behind_us);
        // Synthetic 2s GOP ticks across the 60s window.
        let gop_count = (duration_secs / 2).max(1);
        let keyframe_fractions = (0..gop_count)
            .map(|i| (i as f32) / (gop_count as f32))
            .collect();
        Self {
            snapshot: None,
            duration_us,
            position_us,
            playing,
            keyframe_fractions,
            saved_audio_muted: false,
            current_frame: None,
            frame_seq: 1,
            scrub_dragging: false,
            seek_seq: 1,
            worker: None,
        }
    }

    pub fn snapshot(&self) -> Option<Arc<ReplaySnapshot>> {
        self.snapshot.clone()
    }

    /// Fraction `0.0..=1.0` along the buffered window (`1.0` = live edge).
    pub fn progress_fraction(&self) -> f32 {
        if self.duration_us == 0 {
            1.0
        } else {
            (self.position_us as f32 / self.duration_us as f32).clamp(0.0, 1.0)
        }
    }

    /// Seconds behind the live edge (`0.0` at the end of the snapshot, `14.2` for `-14.2s`).
    pub fn behind_live_secs(&self) -> f64 {
        self.duration_us.saturating_sub(self.position_us) as f64 / 1_000_000.0
    }

    pub fn seek_to_fraction(&mut self, fraction: f32) {
        let clamped = fraction.clamp(0.0, 1.0);
        let target_us = (f64::from(clamped) * self.duration_us as f64).round() as u64;
        self.seek_to_us(target_us);
    }

    pub fn seek_to_us(&mut self, target_us: u64) {
        let clamped = target_us.min(self.duration_us);
        self.position_us = clamped;
        self.seek_seq = self.seek_seq.wrapping_add(1).max(1);
        if let Some(worker) = &self.worker {
            {
                let mut out = worker.output.lock().unwrap_or_else(|p| p.into_inner());
                out.reached_end_seq = None;
            }
            let mut state = worker.cmd.0.lock().unwrap_or_else(|p| p.into_inner());
            state.target_us = clamped;
            state.seek_seq = self.seek_seq;
            worker.cmd.1.notify_one();
        }
    }

    pub fn step_seconds(&mut self, delta_secs: i64) {
        let delta_us = delta_secs.saturating_mul(1_000_000);
        let next = if delta_us >= 0 {
            self.position_us.saturating_add(delta_us as u64)
        } else {
            self.position_us.saturating_sub(delta_us.unsigned_abs())
        };
        self.seek_to_us(next);
    }

    pub fn toggle_playing(&mut self) {
        // If at the live edge and user hits Play, jump back 5s so playback visibly moves.
        if !self.playing && self.position_us >= self.duration_us.saturating_sub(100_000) {
            self.position_us = self.duration_us.saturating_sub(5_000_000);
        }
        self.playing = !self.playing;
        self.seek_seq = self.seek_seq.wrapping_add(1).max(1);
        if let Some(worker) = &self.worker {
            {
                let mut out = worker.output.lock().unwrap_or_else(|p| p.into_inner());
                out.reached_end_seq = None;
            }
            let mut state = worker.cmd.0.lock().unwrap_or_else(|p| p.into_inner());
            state.playing = self.playing;
            state.target_us = self.position_us;
            state.seek_seq = self.seek_seq;
            worker.cmd.1.notify_one();
        }
    }

    /// Pulls any newly decoded rewind frame and updated playback position from the worker.
    /// Returns `true` if a new frame or position/playing change occurred.
    pub fn poll_output(&mut self) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        let mut out = worker.output.lock().unwrap_or_else(|p| p.into_inner());
        let mut changed = false;
        if let Some(frame) = out.latest_frame.take() {
            self.current_frame = Some(frame);
            self.frame_seq = self.frame_seq.wrapping_add(1).max(1);
            changed = true;
        }
        if self.playing
            && !self.scrub_dragging
            && out.position_seq == self.seek_seq
            && self.position_us != out.position_us
        {
            self.position_us = out.position_us;
            changed = true;
        }
        if out.reached_end_seq == Some(self.seek_seq) {
            out.reached_end_seq = None;
            if self.playing {
                self.playing = false;
                changed = true;
            }
            if self.position_us != self.duration_us {
                self.position_us = self.duration_us;
                changed = true;
            }
        }
        changed
    }
}

fn compute_keyframe_fractions(snapshot: &ReplaySnapshot) -> Vec<f32> {
    let dur = snapshot.duration_us();
    if dur == 0 {
        return vec![0.0];
    }
    snapshot
        .keyframe_offsets_us
        .iter()
        .map(|&off| (off as f32 / dur as f32).clamp(0.0, 1.0))
        .collect()
}

fn run_rewind_decode_loop(
    mut decoder: Decoder,
    snapshot: Arc<ReplaySnapshot>,
    cmd: Arc<(Mutex<RewindCommandState>, Condvar)>,
    output: Arc<Mutex<RewindOutputState>>,
    wake: Arc<Notify>,
) {
    let mut handled_seek_seq: u64 = 0;
    let mut last_decoded_idx: Option<usize> = None;

    loop {
        let (target_us, seek_seq, playing) = {
            let mut state = cmd.0.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if state.stopped {
                    return;
                }
                if state.seek_seq != handled_seek_seq || state.playing {
                    break (state.target_us, state.seek_seq, state.playing);
                }
                state = cmd.1.wait(state).unwrap_or_else(|p| p.into_inner());
            }
        };

        // 1. Handle explicit seek (coalesced to latest seek_seq).
        if seek_seq != handled_seek_seq {
            handled_seek_seq = seek_seq;
            let Some(target_idx) = snapshot.frame_index_at_offset(target_us) else {
                continue;
            };
            let Some(kf_idx) = snapshot.preceding_keyframe_index(target_idx) else {
                continue;
            };
            let start_idx = match last_decoded_idx {
                Some(prev) if target_idx > prev && kf_idx <= prev => prev + 1,
                Some(prev) if target_idx == prev => {
                    // Already sitting on this exact frame.
                    continue;
                }
                _ => kf_idx,
            };

            let mut last_frame: Option<VideoFrame> = None;
            let mut aborted = false;
            for idx in start_idx..=target_idx {
                {
                    let state = cmd.0.lock().unwrap_or_else(|p| p.into_inner());
                    if state.stopped {
                        return;
                    }
                    if state.seek_seq != seek_seq {
                        aborted = true;
                        break;
                    }
                }
                let pkt = &snapshot.video[idx];
                let rf = ReceivedFrame {
                    codec: pkt.codec,
                    rtp_timestamp: pkt.pts_us.saturating_mul(9) / 100,
                    host_latency_us: 0,
                    rfi_recovery: false,
                    bytes: Arc::from(pkt.data.as_ref()),
                };
                if let Ok(Some(frame)) = decoder.decode(&rf) {
                    last_frame = Some(frame);
                }
                last_decoded_idx = Some(idx);
            }
            if aborted {
                continue;
            }
            if let Some(frame) = last_frame {
                let actual_pos = snapshot.video[target_idx]
                    .pts_us
                    .saturating_sub(snapshot.start_pts_us);
                let mut out = output.lock().unwrap_or_else(|p| p.into_inner());
                out.latest_frame = Some(frame);
                out.position_us = actual_pos;
                out.position_seq = seek_seq;
                drop(out);
                wake.notify_one();
            }
            continue;
        }

        // 2. Real-time playback advancing frame by frame through the snapshot.
        if playing {
            let next_idx = match last_decoded_idx {
                Some(prev) => prev + 1,
                None => snapshot.frame_index_at_offset(target_us).unwrap_or(0),
            };
            if next_idx >= snapshot.video.len() {
                // Reached end of buffered snapshot; pause cleanly at 0.0s unless a newer command
                // already superseded `handled_seek_seq`.
                let still_current = {
                    let mut state = cmd.0.lock().unwrap_or_else(|p| p.into_inner());
                    if state.seek_seq == handled_seek_seq {
                        state.playing = false;
                        true
                    } else {
                        false
                    }
                };
                if still_current {
                    let mut out = output.lock().unwrap_or_else(|p| p.into_inner());
                    out.position_us = snapshot.duration_us();
                    out.position_seq = handled_seek_seq;
                    out.reached_end_seq = Some(handled_seek_seq);
                    drop(out);
                    wake.notify_one();
                }
                continue;
            }

            let wait_us = if let Some(prev) = last_decoded_idx {
                snapshot.video[next_idx]
                    .pts_us
                    .saturating_sub(snapshot.video[prev].pts_us)
                    .clamp(4_000, 100_000)
            } else {
                16_667
            };

            let step_start = Instant::now();
            let pkt = &snapshot.video[next_idx];
            let rf = ReceivedFrame {
                codec: pkt.codec,
                rtp_timestamp: pkt.pts_us.saturating_mul(9) / 100,
                host_latency_us: 0,
                rfi_recovery: false,
                bytes: Arc::from(pkt.data.as_ref()),
            };
            if let Ok(Some(frame)) = decoder.decode(&rf) {
                let actual_pos = pkt.pts_us.saturating_sub(snapshot.start_pts_us);
                let mut out = output.lock().unwrap_or_else(|p| p.into_inner());
                out.latest_frame = Some(frame);
                out.position_us = actual_pos;
                out.position_seq = handled_seek_seq;
                drop(out);
                wake.notify_one();
            }
            last_decoded_idx = Some(next_idx);

            let budget = Duration::from_micros(wait_us);
            let elapsed = step_start.elapsed();
            if let Some(remaining) = budget.checked_sub(elapsed) {
                let state = cmd.0.lock().unwrap_or_else(|p| p.into_inner());
                if !state.stopped && state.seek_seq == handled_seek_seq && state.playing {
                    let _ = cmd.1.wait_timeout(state, remaining);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remoters_core::video::Codec;

    #[test]
    fn utc_filename_formatter_produces_expected_timestamps() {
        // 2026-01-15 08:30:45 UTC = 1768465845
        let ts = UNIX_EPOCH + Duration::from_secs(1_768_465_845);
        assert_eq!(
            format_replay_filename(ts, None),
            "Remote.rs-Replay-20260115-083045.mp4"
        );
        assert_eq!(
            format_replay_filename(ts, Some(2)),
            "Remote.rs-Replay-20260115-083045-2.mp4"
        );
    }

    #[test]
    fn replay_dvr_saves_atomic_mp4_clip_and_cleans_no_part_files() {
        let dvr = ReplayDvr::new(ReplayDurationPreset::Secs60);
        let sps: &[u8] = &[0x67, 0x42, 0xc0, 0x1e, 0xd9, 0x00, 0x50, 0x05, 0xbb, 0x01];
        let pps: &[u8] = &[0x68, 0xce, 0x38, 0x80];
        let idr: &[u8] = &[0x65, 0x88, 0x84, 0x21, 0xa0];
        let pframe: &[u8] = &[0x41, 0x9a, 0x24, 0x6c, 0x40];

        let mut kf_bytes = Vec::new();
        for nal in [sps, pps, idr] {
            kf_bytes.extend_from_slice(&[0, 0, 0, 1]);
            kf_bytes.extend_from_slice(nal);
        }
        let mut pf_bytes = vec![0, 0, 0, 1];
        pf_bytes.extend_from_slice(pframe);

        let kf = ReceivedFrame {
            codec: Codec::H264,
            rtp_timestamp: 90_000,
            host_latency_us: 0,
            rfi_recovery: false,
            bytes: Arc::from(kf_bytes.as_slice()),
        };
        let pf = ReceivedFrame {
            codec: Codec::H264,
            rtp_timestamp: 91_500,
            host_latency_us: 0,
            rfi_recovery: false,
            bytes: Arc::from(pf_bytes.as_slice()),
        };

        dvr.record_video(&kf, true, 1920, 1080);
        dvr.record_video(&pf, false, 1920, 1080);
        assert_eq!(dvr.status().frame_count, 2);

        let out_dir =
            std::env::temp_dir().join(format!("remoters-dvr-save-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&out_dir);
        let saved = dvr.save_last_seconds(60, &out_dir).expect("save clip");
        assert!(saved.path.exists());
        assert!(saved.size_bytes > 100);
        assert_eq!(saved.video_frames, 2);

        // No leftover .part files.
        let entries: Vec<_> = fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path(), saved.path);

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn replay_dvr_defaults_off_with_zero_alloc_and_frees_on_disable() {
        let dvr = ReplayDvr::new(ReplayDurationPreset::default());
        assert_eq!(dvr.preset(), ReplayDurationPreset::Off);
        assert!(!dvr.has_allocated_buffer());
        assert_eq!(dvr.status().total_bytes, 0);

        let kf = ReceivedFrame {
            codec: Codec::H264,
            rtp_timestamp: 90_000,
            host_latency_us: 0,
            rfi_recovery: false,
            bytes: Arc::from(
                &[
                    0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65,
                    0x88,
                ][..],
            ),
        };
        let audio = AudioFrame::new(48_000, 2, vec![0i16; 960 * 2]).unwrap();
        // Recording while Off must not allocate or retain anything.
        dvr.record_video(&kf, true, 1920, 1080);
        dvr.record_audio_pcm(&audio);
        assert!(!dvr.has_allocated_buffer());
        assert_eq!(dvr.status().frame_count, 0);
        assert_eq!(dvr.status().total_bytes, 0);

        // Enabling allocates lazily and captures packets.
        dvr.set_preset(ReplayDurationPreset::Secs60);
        assert!(dvr.has_allocated_buffer());
        dvr.record_video(&kf, true, 1920, 1080);
        dvr.record_audio_pcm(&audio);
        assert_eq!(dvr.status().frame_count, 1);
        assert!(dvr.status().total_bytes > 0);

        // Switching back to Off immediately drops the ring buffer (zero lingering RAM).
        dvr.set_preset(ReplayDurationPreset::Off);
        assert!(!dvr.has_allocated_buffer());
        assert_eq!(dvr.status().frame_count, 0);
        assert_eq!(dvr.status().total_bytes, 0);
    }

    #[test]
    fn fixture_rewind_controller_steps_and_scrubs_cleanly() {
        let mut ctrl = RewindController::fixture(60, 14_200, false);
        assert!((ctrl.behind_live_secs() - 14.2).abs() < 0.05);
        ctrl.step_seconds(-5);
        assert!((ctrl.behind_live_secs() - 19.2).abs() < 0.05);
        ctrl.step_seconds(5);
        assert!((ctrl.behind_live_secs() - 14.2).abs() < 0.05);
        ctrl.seek_to_fraction(0.0);
        assert!((ctrl.behind_live_secs() - 60.0).abs() < 0.05);
        ctrl.seek_to_fraction(1.0);
        assert!(ctrl.behind_live_secs() < 0.05);
    }

    #[test]
    fn play_pause_toggle_does_not_race_with_poll_output_and_pauses_at_clip_end() {
        let duration_us = 10_000_000u64;
        let cmd = Arc::new((
            Mutex::new(RewindCommandState {
                target_us: 5_000_000,
                seek_seq: 1,
                playing: false,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let output = Arc::new(Mutex::new(RewindOutputState {
            latest_frame: None,
            position_us: 5_000_000,
            position_seq: 1,
            reached_end_seq: None,
        }));
        let mut ctrl = RewindController {
            snapshot: None,
            duration_us,
            position_us: 5_000_000,
            playing: false,
            keyframe_fractions: vec![0.0, 0.5],
            saved_audio_muted: false,
            current_frame: None,
            frame_seq: 1,
            scrub_dragging: false,
            seek_seq: 1,
            worker: Some(RewindWorker {
                cmd: cmd.clone(),
                output: output.clone(),
                join: None,
            }),
        };

        // Clicking Play followed immediately by poll_output() before worker responds must NOT
        // revert self.playing back to false.
        ctrl.toggle_playing();
        assert!(ctrl.playing);
        let play_seq = ctrl.seek_seq;
        assert!(!ctrl.poll_output());
        assert!(ctrl.playing);

        // Worker advances position on current seek_seq.
        {
            let mut out = output.lock().unwrap();
            out.position_us = 7_500_000;
            out.position_seq = play_seq;
        }
        assert!(ctrl.poll_output());
        assert_eq!(ctrl.position_us, 7_500_000);
        assert!(ctrl.playing);

        // Clicking Pause while playing must stick even if poll_output() runs immediately and
        // worker had no new frame to emit.
        ctrl.toggle_playing();
        assert!(!ctrl.playing);
        assert!(!ctrl.poll_output());
        assert!(!ctrl.playing);

        // Stale end-of-clip notification from an older seek_seq must be ignored after resuming.
        ctrl.toggle_playing();
        assert!(ctrl.playing);
        let resume_seq = ctrl.seek_seq;
        {
            let mut out = output.lock().unwrap();
            out.reached_end_seq = Some(play_seq);
        }
        assert!(!ctrl.poll_output());
        assert!(ctrl.playing);

        // Current end-of-clip notification cleanly pauses at duration_us.
        {
            let mut out = output.lock().unwrap();
            out.reached_end_seq = Some(resume_seq);
        }
        assert!(ctrl.poll_output());
        assert!(!ctrl.playing);
        assert_eq!(ctrl.position_us, duration_us);
    }
}
