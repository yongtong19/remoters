use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use remoters_core::{
    replay::{
        MAX_REPLAY_BYTES, RecordedAudioPacket, RecordedVideoPacket, ReplayDurationPreset,
        ReplayRingBuffer, ReplaySnapshot, mux_snapshot_to_mp4,
    },
    video::Format,
};
use serde::Serialize;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ReplayStatusDto {
    pub enabled: bool,
    pub preset_secs: u32,
    pub buffered_ms: u64,
    pub gop_count: usize,
    pub frame_count: usize,
    pub total_bytes: usize,
    pub rewind_active: bool,
    pub rewind_playing: bool,
    pub rewind_position_us: u64,
    pub rewind_duration_us: u64,
    #[serde(default)]
    pub keyframe_fractions: Vec<f32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SavedReplayClipDto {
    pub path: String,
    pub duration_secs: u32,
    pub size_bytes: u64,
    pub video_frames: usize,
    pub audio_packets: usize,
}

struct RewindState {
    snapshot: ReplaySnapshot,
    position_us: u64,
    duration_us: u64,
    playing: bool,
}

/// Zero-idle-overhead Instant Replay & in-session Rewind controller.
///
/// When `preset == Off` (default), `buffer` is `None` (0 heap bytes) and hot-path pushes
/// short-circuit on a single relaxed atomic load.
pub struct ReplayController {
    enabled: AtomicBool,
    preset_secs: AtomicU32,
    rewind_active: AtomicBool,
    rewind_position_us: AtomicU64,
    buffer: Mutex<Option<ReplayRingBuffer>>,
    format: Mutex<Option<Format>>,
    rewind: Mutex<Option<RewindState>>,
}

impl Default for ReplayController {
    fn default() -> Self {
        Self::new(ReplayDurationPreset::Off)
    }
}

impl ReplayController {
    pub fn new(preset: ReplayDurationPreset) -> Self {
        let buffer = preset
            .is_enabled()
            .then(|| ReplayRingBuffer::new(preset.duration(), MAX_REPLAY_BYTES));
        Self {
            enabled: AtomicBool::new(preset.is_enabled()),
            preset_secs: AtomicU32::new(preset.as_secs()),
            rewind_active: AtomicBool::new(false),
            rewind_position_us: AtomicU64::new(0),
            buffer: Mutex::new(buffer),
            format: Mutex::new(None),
            rewind: Mutex::new(None),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn preset_secs(&self) -> u32 {
        self.preset_secs.load(Ordering::Relaxed)
    }

    pub fn set_format(&self, format: Format) {
        *self.format.lock().unwrap_or_else(|p| p.into_inner()) = Some(format);
    }

    pub fn set_preset_secs(&self, secs: u32) -> ReplayStatusDto {
        let preset = ReplayDurationPreset::from_secs(secs);
        self.preset_secs.store(preset.as_secs(), Ordering::Release);
        self.enabled.store(preset.is_enabled(), Ordering::Release);
        {
            let mut guard = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
            if preset.is_enabled() {
                *guard = Some(ReplayRingBuffer::new(preset.duration(), MAX_REPLAY_BYTES));
            } else {
                // Free 100% of ring buffer memory immediately when disabled.
                *guard = None;
            }
        }
        if !preset.is_enabled() {
            self.exit_rewind();
        }
        self.status()
    }

    pub fn push_video(&self, packet: RecordedVideoPacket) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut guard = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(buf) = guard.as_mut() {
            buf.push_video(packet);
        }
    }

    pub fn push_audio(&self, packet: RecordedAudioPacket) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let mut guard = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(buf) = guard.as_mut() {
            buf.push_audio(packet);
        }
    }

    pub fn status(&self) -> ReplayStatusDto {
        let (buffered_ms, gop_count, frame_count, total_bytes) = {
            let guard = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
            match guard.as_ref() {
                Some(buf) => (
                    buf.buffered_duration().as_millis() as u64,
                    buf.gop_count(),
                    buf.video_frame_count(),
                    buf.total_bytes(),
                ),
                None => (0, 0, 0, 0),
            }
        };
        let (rewind_active, rewind_playing, rewind_position_us, rewind_duration_us) = {
            let rguard = self.rewind.lock().unwrap_or_else(|p| p.into_inner());
            match rguard.as_ref() {
                Some(r) => (true, r.playing, r.position_us, r.duration_us),
                None => (false, false, 0, 0),
            }
        };
        ReplayStatusDto {
            enabled: self.enabled.load(Ordering::Acquire),
            preset_secs: self.preset_secs.load(Ordering::Acquire),
            buffered_ms,
            gop_count,
            frame_count,
            total_bytes,
            rewind_active,
            rewind_playing,
            rewind_position_us,
            rewind_duration_us,
            keyframe_fractions: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> Result<ReplaySnapshot> {
        let guard = self.buffer.lock().unwrap_or_else(|p| p.into_inner());
        let Some(buf) = guard.as_ref() else {
            bail!("Instant Replay buffer is turned off.");
        };
        let snap = buf.snapshot_all();
        ensure!(!snap.is_empty(), "No buffered replay frames available yet.");
        Ok(snap)
    }

    pub fn save_clip_to_dir(&self, output_dir: Option<&Path>) -> Result<SavedReplayClipDto> {
        let snap = self.snapshot()?;
        let dir = match output_dir {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => default_replay_dir(),
        };
        fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create replay directory {}", dir.display()))?;

        let mp4 = mux_snapshot_to_mp4(&snap).context("Failed to mux replay snapshot to MP4.")?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let file_name = format!("remoters-replay-{ts}-{}.mp4", std::process::id());
        let target = dir.join(file_name);
        let tmp = target.with_extension("mp4.tmp");
        fs::write(&tmp, &mp4)?;
        if let Err(err) = fs::rename(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }

        let duration_secs = (snap.duration_us() / 1_000_000) as u32;
        Ok(SavedReplayClipDto {
            path: target.to_string_lossy().into_owned(),
            duration_secs,
            size_bytes: mp4.len() as u64,
            video_frames: snap.video.len(),
            audio_packets: snap.audio.len(),
        })
    }

    pub fn enter_rewind(&self) -> Result<ReplayStatusDto> {
        let snap = self.snapshot()?;
        let duration_us = snap.duration_us();
        let initial_pos_us = duration_us.saturating_sub(5_000_000);
        self.rewind_position_us
            .store(initial_pos_us, Ordering::Release);
        self.rewind_active.store(true, Ordering::Release);
        *self.rewind.lock().unwrap_or_else(|p| p.into_inner()) = Some(RewindState {
            snapshot: snap,
            position_us: initial_pos_us,
            duration_us,
            playing: false,
        });
        Ok(self.status())
    }

    pub fn exit_rewind(&self) -> ReplayStatusDto {
        self.rewind_active.store(false, Ordering::Release);
        self.rewind_position_us.store(0, Ordering::Release);
        *self.rewind.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.status()
    }

    pub fn seek_rewind(&self, position_us: u64) -> Result<ReplayStatusDto> {
        {
            let mut guard = self.rewind.lock().unwrap_or_else(|p| p.into_inner());
            let Some(state) = guard.as_mut() else {
                bail!("Rewind mode is not active.");
            };
            let clamped = position_us.min(state.duration_us);
            state.position_us = clamped;
            self.rewind_position_us.store(clamped, Ordering::Release);
            let _ = &state.snapshot;
        }
        Ok(self.status())
    }

    pub fn set_rewind_playing(&self, playing: bool) -> Result<ReplayStatusDto> {
        {
            let mut guard = self.rewind.lock().unwrap_or_else(|p| p.into_inner());
            let Some(state) = guard.as_mut() else {
                bail!("Rewind mode is not active.");
            };
            state.playing = playing;
        }
        Ok(self.status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_status_dto_serializes_rewind_duration_and_keyframes() {
        let dto = ReplayStatusDto {
            enabled: true,
            preset_secs: 30,
            buffered_ms: 12_500,
            gop_count: 6,
            frame_count: 750,
            total_bytes: 2_400_000,
            rewind_active: true,
            rewind_playing: true,
            rewind_position_us: 7_500_000,
            rewind_duration_us: 12_500_000,
            keyframe_fractions: vec![0.0, 0.2, 0.4, 0.6, 0.8],
        };
        let v = serde_json::to_value(&dto).expect("serialize ReplayStatusDto");
        assert_eq!(v["rewind_duration_us"], 12_500_000);
        assert_eq!(v["rewind_position_us"], 7_500_000);
        assert_eq!(v["buffered_ms"], 12_500);
        assert_eq!(v["keyframe_fractions"].as_array().unwrap().len(), 5);
    }
}

fn default_replay_dir() -> PathBuf {
    std::env::temp_dir().join("remoters-replays")
}
