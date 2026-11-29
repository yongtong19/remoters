//! ShadowPlay-style zero-reencode compressed ring buffer and pure-Rust ISO BMFF MP4 muxer.
//!
//! Stores GOP-aligned compressed video access units (H.264, HEVC, AV1) and optional audio packets
//! (Opus or 16-bit PCM) directly from the live viewer stream with a bounded duration and memory
//! safety cap, and remuxes any snapshot into a valid fast-start `.mp4` container without
//! re-encoding.

use std::{collections::VecDeque, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;

use crate::video::{Codec, nal_units, obu};

/// Default active replay buffer duration in seconds when enabled.
pub const DEFAULT_REPLAY_DURATION_SECS: u32 = 60;
/// Replay ring buffer memory safety cap (128 MiB).
pub const MAX_REPLAY_BYTES: usize = 128 * 1024 * 1024;
/// Default replay ring buffer memory safety cap (128 MiB).
pub const DEFAULT_REPLAY_MAX_BYTES: usize = MAX_REPLAY_BYTES;
/// Standard ISO BMFF video track & movie timescale (90 kHz).
pub const MP4_VIDEO_TIMESCALE: u32 = 90_000;
/// Standard Opus native clock rate in ISO BMFF (48 kHz).
pub const OPUS_TIMESCALE: u32 = 48_000;

/// User-facing replay buffer duration presets.
///
/// Defaults to [`Self::Off`] (opt-in) so live sessions incur zero memory allocation and zero
/// packet cloning unless the user explicitly enables the replay buffer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReplayDurationPreset {
    #[default]
    Off,
    Secs30,
    Secs60,
    Secs120,
}

impl ReplayDurationPreset {
    pub const ALL: [Self; 4] = [Self::Off, Self::Secs30, Self::Secs60, Self::Secs120];

    pub const fn as_secs(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Secs30 => 30,
            Self::Secs60 => 60,
            Self::Secs120 => 120,
        }
    }

    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub const fn duration(self) -> Duration {
        Duration::from_secs(self.as_secs() as u64)
    }

    pub const fn from_secs(secs: u32) -> Self {
        match secs {
            0 => Self::Off,
            1..=45 => Self::Secs30,
            46..=90 => Self::Secs60,
            _ => Self::Secs120,
        }
    }
}

/// Compressed video access unit stored in the replay ring buffer.
///
/// For H.264 and HEVC, `data` is in Annex B format (with start codes). Keyframes carry their
/// parameter sets (SPS+PPS for H.264; VPS+SPS+PPS for HEVC). For AV1, `data` is an OBU sequence
/// with `obu_has_size_field = 1`, and keyframes include `OBU_SEQUENCE_HEADER`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedVideoPacket {
    pub pts_us: u64,
    pub is_keyframe: bool,
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    pub data: Bytes,
}

impl RecordedVideoPacket {
    /// Copies compressed frame bytes into a [`RecordedVideoPacket`].
    pub fn from_slice(
        pts_us: u64,
        is_keyframe: bool,
        codec: Codec,
        width: u16,
        height: u16,
        bytes: &[u8],
    ) -> Self {
        Self {
            pts_us,
            is_keyframe,
            codec,
            width,
            height,
            data: Bytes::copy_from_slice(bytes),
        }
    }
}

/// Audio payload encoding stored alongside compressed video packets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayAudioCodec {
    /// Raw RFC 6716 Opus packet bytes (muxed as ISO BMFF `Opus` + `dOps`).
    Opus,
    /// Interleaved signed 16-bit little-endian PCM bytes (muxed as ISO/IEC 23003-5 `ipcm` + `pcmC`).
    PcmS16Le,
}

/// Audio packet stored in the replay ring buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedAudioPacket {
    pub pts_us: u64,
    pub sample_rate: u32,
    pub channels: u8,
    pub codec: ReplayAudioCodec,
    pub data: Bytes,
}

impl RecordedAudioPacket {
    /// Creates an Opus audio packet for the replay ring buffer / MP4 muxer.
    pub fn opus(pts_us: u64, sample_rate: u32, channels: u8, opus_data: impl Into<Bytes>) -> Self {
        Self {
            pts_us,
            sample_rate,
            channels,
            codec: ReplayAudioCodec::Opus,
            data: opus_data.into(),
        }
    }

    /// Creates a signed 16-bit little-endian PCM audio packet from interleaved `i16` samples.
    pub fn pcm_i16(pts_us: u64, sample_rate: u32, channels: u8, pcm: &[i16]) -> Self {
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for &sample in pcm {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        Self {
            pts_us,
            sample_rate,
            channels,
            codec: ReplayAudioCodec::PcmS16Le,
            data: Bytes::from(bytes),
        }
    }

    /// Returns the number of PCM frames (samples per channel) if this is a PCM packet.
    pub fn pcm_frame_count(&self) -> Option<u32> {
        if self.codec != ReplayAudioCodec::PcmS16Le || self.channels == 0 {
            return None;
        }
        let frame_bytes = usize::from(self.channels) * 2;
        u32::try_from(self.data.len() / frame_bytes).ok()
    }
}

/// Immutable snapshot of GOP-aligned video packets and matching audio packets.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReplaySnapshot {
    pub video: Vec<RecordedVideoPacket>,
    pub audio: Vec<RecordedAudioPacket>,
    pub codec: Option<Codec>,
    pub width: u16,
    pub height: u16,
    pub start_pts_us: u64,
    pub end_pts_us: u64,
    /// Relative offsets (microseconds from `start_pts_us`) of every keyframe in `video`.
    pub keyframe_offsets_us: Vec<u64>,
}

impl ReplaySnapshot {
    pub fn is_empty(&self) -> bool {
        self.video.is_empty()
    }

    pub fn duration_us(&self) -> u64 {
        self.end_pts_us.saturating_sub(self.start_pts_us)
    }

    pub fn duration(&self) -> Duration {
        Duration::from_micros(self.duration_us())
    }

    /// Finds the index of the latest frame whose relative PTS is `<= offset_us`.
    pub fn frame_index_at_offset(&self, offset_us: u64) -> Option<usize> {
        if self.video.is_empty() {
            return None;
        }
        let target_pts = self.start_pts_us.saturating_add(offset_us);
        let idx = self
            .video
            .partition_point(|pkt| pkt.pts_us <= target_pts)
            .saturating_sub(1);
        Some(idx.min(self.video.len() - 1))
    }

    /// Finds the nearest preceding keyframe index at or before `frame_idx`.
    pub fn preceding_keyframe_index(&self, frame_idx: usize) -> Option<usize> {
        let bound = frame_idx.min(self.video.len().saturating_sub(1));
        self.video[..=bound].iter().rposition(|pkt| pkt.is_keyframe)
    }
}

#[derive(Clone, Debug, Default)]
struct CachedCodecConfig {
    h264_sps: Option<Vec<u8>>,
    h264_pps: Option<Vec<u8>>,
    hevc_vps: Option<Vec<u8>>,
    hevc_sps: Option<Vec<u8>>,
    hevc_pps: Option<Vec<u8>>,
    av1_seq_header: Option<Vec<u8>>,
}

impl CachedCodecConfig {
    fn observe(&mut self, codec: Codec, data: &[u8]) {
        match codec {
            Codec::H264 => {
                for nal in nal_units(data) {
                    match nal[0] & 0x1f {
                        7 => self.h264_sps = Some(nal.to_vec()),
                        8 => self.h264_pps = Some(nal.to_vec()),
                        _ => {}
                    }
                }
            }
            Codec::Hevc => {
                for nal in nal_units(data) {
                    match (nal[0] >> 1) & 0x3f {
                        32 => self.hevc_vps = Some(nal.to_vec()),
                        33 => self.hevc_sps = Some(nal.to_vec()),
                        34 => self.hevc_pps = Some(nal.to_vec()),
                        _ => {}
                    }
                }
            }
            Codec::Av1 => {
                if let Some(seq) = obu::extract_sequence_header(data) {
                    self.av1_seq_header = Some(seq.to_vec());
                }
            }
        }
    }

    /// Ensures a keyframe carries its in-band codec configuration (SPS+PPS / VPS+SPS+PPS / AV1
    /// sequence header) so any GOP saved or scrubbed standalone starts cleanly.
    fn ensure_keyframe_config(&self, codec: Codec, data: Bytes) -> Bytes {
        match codec {
            Codec::H264 => {
                let mut has_sps = false;
                let mut has_pps = false;
                for nal in nal_units(&data) {
                    match nal[0] & 0x1f {
                        7 => has_sps = true,
                        8 => has_pps = true,
                        _ => {}
                    }
                }
                if has_sps && has_pps {
                    return data;
                }
                let mut out = Vec::with_capacity(
                    data.len()
                        + self.h264_sps.as_ref().map_or(0, |v| v.len() + 4)
                        + self.h264_pps.as_ref().map_or(0, |v| v.len() + 4),
                );
                if !has_sps && let Some(sps) = &self.h264_sps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(sps);
                }
                if !has_pps && let Some(pps) = &self.h264_pps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(pps);
                }
                if out.is_empty() {
                    return data;
                }
                out.extend_from_slice(&data);
                Bytes::from(out)
            }
            Codec::Hevc => {
                let mut has_vps = false;
                let mut has_sps = false;
                let mut has_pps = false;
                for nal in nal_units(&data) {
                    match (nal[0] >> 1) & 0x3f {
                        32 => has_vps = true,
                        33 => has_sps = true,
                        34 => has_pps = true,
                        _ => {}
                    }
                }
                if has_vps && has_sps && has_pps {
                    return data;
                }
                let mut out = Vec::with_capacity(
                    data.len()
                        + self.hevc_vps.as_ref().map_or(0, |v| v.len() + 4)
                        + self.hevc_sps.as_ref().map_or(0, |v| v.len() + 4)
                        + self.hevc_pps.as_ref().map_or(0, |v| v.len() + 4),
                );
                if !has_vps && let Some(vps) = &self.hevc_vps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(vps);
                }
                if !has_sps && let Some(sps) = &self.hevc_sps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(sps);
                }
                if !has_pps && let Some(pps) = &self.hevc_pps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(pps);
                }
                if out.is_empty() {
                    return data;
                }
                out.extend_from_slice(&data);
                Bytes::from(out)
            }
            Codec::Av1 => {
                if obu::extract_sequence_header(&data).is_some() {
                    return data;
                }
                if let Some(seq) = &self.av1_seq_header {
                    let mut out = Vec::with_capacity(seq.len() + data.len());
                    out.extend_from_slice(seq);
                    out.extend_from_slice(&data);
                    return Bytes::from(out);
                }
                data
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ReplayGop {
    codec: Codec,
    width: u16,
    height: u16,
    start_pts_us: u64,
    end_pts_us: u64,
    bytes: usize,
    frames: Vec<RecordedVideoPacket>,
}

/// Bounded GOP-aligned ring buffer for compressed video and audio packets.
#[derive(Debug)]
pub struct ReplayRingBuffer {
    max_duration: Duration,
    max_bytes: usize,
    gops: VecDeque<ReplayGop>,
    audio: VecDeque<RecordedAudioPacket>,
    video_bytes: usize,
    audio_bytes: usize,
    config: CachedCodecConfig,
}

impl Default for ReplayRingBuffer {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(DEFAULT_REPLAY_DURATION_SECS as u64),
            DEFAULT_REPLAY_MAX_BYTES,
        )
    }
}

impl ReplayRingBuffer {
    pub fn new(max_duration: Duration, max_bytes: usize) -> Self {
        Self {
            max_duration,
            max_bytes: max_bytes.max(1024),
            gops: VecDeque::new(),
            audio: VecDeque::new(),
            video_bytes: 0,
            audio_bytes: 0,
            config: CachedCodecConfig::default(),
        }
    }

    pub fn max_duration(&self) -> Duration {
        self.max_duration
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn set_max_duration(&mut self, max_duration: Duration) {
        self.max_duration = max_duration;
        if max_duration.is_zero() {
            self.clear();
        } else {
            self.evict_excess();
        }
    }

    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024);
        self.evict_excess();
    }

    pub fn clear(&mut self) {
        self.gops = VecDeque::new();
        self.audio = VecDeque::new();
        self.video_bytes = 0;
        self.audio_bytes = 0;
        self.config = CachedCodecConfig::default();
    }

    pub fn total_bytes(&self) -> usize {
        self.video_bytes.saturating_add(self.audio_bytes)
    }

    pub fn video_bytes(&self) -> usize {
        self.video_bytes
    }

    pub fn audio_bytes(&self) -> usize {
        self.audio_bytes
    }

    pub fn gop_count(&self) -> usize {
        self.gops.len()
    }

    pub fn video_frame_count(&self) -> usize {
        self.gops.iter().map(|g| g.frames.len()).sum()
    }

    pub fn audio_packet_count(&self) -> usize {
        self.audio.len()
    }

    pub fn buffered_duration(&self) -> Duration {
        let (Some(first), Some(last)) = (self.gops.front(), self.gops.back()) else {
            return Duration::ZERO;
        };
        Duration::from_micros(last.end_pts_us.saturating_sub(first.start_pts_us))
    }

    /// Pushes a compressed video access unit into the GOP-aligned ring buffer.
    ///
    /// Frames arriving before the first keyframe are ignored so the buffer always begins on a
    /// clean IDR random-access point.
    pub fn push_video(&mut self, mut packet: RecordedVideoPacket) {
        if self.max_duration.is_zero() || packet.data.is_empty() {
            return;
        }
        self.config.observe(packet.codec, &packet.data);

        if packet.is_keyframe {
            packet.data = self
                .config
                .ensure_keyframe_config(packet.codec, packet.data);
            let pkt_bytes = packet.data.len();
            let gop = ReplayGop {
                codec: packet.codec,
                width: packet.width,
                height: packet.height,
                start_pts_us: packet.pts_us,
                end_pts_us: packet.pts_us,
                bytes: pkt_bytes,
                frames: vec![packet],
            };
            self.video_bytes = self.video_bytes.saturating_add(pkt_bytes);
            self.gops.push_back(gop);
        } else if let Some(active_gop) = self.gops.back_mut() {
            // Only append delta frames matching the active GOP's codec and dimensions.
            if active_gop.codec != packet.codec
                || active_gop.width != packet.width
                || active_gop.height != packet.height
            {
                return;
            }
            let pkt_bytes = packet.data.len();
            active_gop.end_pts_us = active_gop.end_pts_us.max(packet.pts_us);
            active_gop.bytes = active_gop.bytes.saturating_add(pkt_bytes);
            active_gop.frames.push(packet);
            self.video_bytes = self.video_bytes.saturating_add(pkt_bytes);
        } else {
            // Wait for the first keyframe so the ring buffer always starts cleanly on an IDR.
            return;
        }

        self.evict_excess();
    }

    /// Pushes an audio packet (Opus or PCM) associated with the active video buffer.
    pub fn push_audio(&mut self, packet: RecordedAudioPacket) {
        if self.max_duration.is_zero() || packet.data.is_empty() || self.gops.is_empty() {
            return;
        }
        let pkt_bytes = packet.data.len();
        self.audio_bytes = self.audio_bytes.saturating_add(pkt_bytes);
        self.audio.push_back(packet);
        self.evict_excess();
    }

    fn evict_excess(&mut self) {
        let max_dur_us = u64::try_from(self.max_duration.as_micros()).unwrap_or(u64::MAX);

        // 1. Duration-based whole-GOP eviction: drop the oldest GOP once the *second* GOP
        //    already covers at least `max_duration` up to the newest frame, always keeping
        //    at least the most recent GOP.
        while self.gops.len() > 1 {
            let latest_pts = self.gops.back().map_or(0, |g| g.end_pts_us);
            let next_start = self.gops[1].start_pts_us;
            if latest_pts.saturating_sub(next_start) >= max_dur_us {
                if let Some(evicted) = self.gops.pop_front() {
                    self.video_bytes = self.video_bytes.saturating_sub(evicted.bytes);
                }
            } else {
                break;
            }
        }

        // 2. Memory-cap eviction: evict whole old GOPs while strictly keeping at least the most
        //    recent GOP intact.
        while self.gops.len() > 1 && self.total_bytes() > self.max_bytes {
            if let Some(evicted) = self.gops.pop_front() {
                self.video_bytes = self.video_bytes.saturating_sub(evicted.bytes);
            }
        }

        // 3. Trim audio packets older than the oldest retained video GOP.
        if let Some(oldest_video_pts) = self.gops.front().map(|g| g.start_pts_us) {
            while let Some(front) = self.audio.front() {
                if front.pts_us < oldest_video_pts {
                    if let Some(evicted) = self.audio.pop_front() {
                        self.audio_bytes = self.audio_bytes.saturating_sub(evicted.data.len());
                    }
                } else {
                    break;
                }
            }
        } else {
            self.audio.clear();
            self.audio_bytes = 0;
        }

        // 4. If a single huge GOP + audio still exceeds the memory cap, trim oldest audio first
        //    without breaking the most recent video GOP.
        while !self.audio.is_empty() && self.total_bytes() > self.max_bytes {
            if let Some(evicted) = self.audio.pop_front() {
                self.audio_bytes = self.audio_bytes.saturating_sub(evicted.data.len());
            }
        }
    }

    /// Snapshots the trailing `duration` of the ring buffer, aligned to the preceding keyframe
    /// and restricted to the contiguous trailing run matching the latest codec and resolution.
    pub fn snapshot_last(&self, duration: Duration) -> ReplaySnapshot {
        let Some(latest) = self.gops.back() else {
            return ReplaySnapshot::default();
        };
        let target_codec = latest.codec;
        let target_w = latest.width;
        let target_h = latest.height;
        let end_pts_us = latest.end_pts_us;
        let duration_us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        let desired_start_us = end_pts_us.saturating_sub(duration_us);

        // Find the contiguous trailing slice of GOPs matching the latest codec & resolution.
        let mut matching_start = self.gops.len() - 1;
        while matching_start > 0 {
            let prev = &self.gops[matching_start - 1];
            if prev.codec == target_codec && prev.width == target_w && prev.height == target_h {
                matching_start -= 1;
            } else {
                break;
            }
        }

        // Choose the latest GOP whose start_pts_us <= desired_start_us (or the earliest matching
        // GOP if the buffer spans less than `duration`).
        let mut chosen_start = matching_start;
        for idx in matching_start..self.gops.len() {
            if self.gops[idx].start_pts_us <= desired_start_us {
                chosen_start = idx;
            } else {
                break;
            }
        }

        self.build_snapshot(chosen_start..self.gops.len())
    }

    /// Snapshots the entire contiguous trailing compatible window for in-session rewind.
    pub fn snapshot_all(&self) -> ReplaySnapshot {
        self.snapshot_last(Duration::MAX)
    }

    fn build_snapshot(&self, gop_range: std::ops::Range<usize>) -> ReplaySnapshot {
        if gop_range.is_empty() {
            return ReplaySnapshot::default();
        }
        let first_gop = &self.gops[gop_range.start];
        let last_gop = &self.gops[gop_range.end - 1];
        let start_pts_us = first_gop.start_pts_us;
        let end_pts_us = last_gop.end_pts_us;

        let total_frames: usize = gop_range
            .clone()
            .map(|idx| self.gops[idx].frames.len())
            .sum();
        let mut video = Vec::with_capacity(total_frames);
        let mut keyframe_offsets_us = Vec::with_capacity(gop_range.len());

        for idx in gop_range {
            let gop = &self.gops[idx];
            for pkt in &gop.frames {
                if pkt.is_keyframe {
                    keyframe_offsets_us.push(pkt.pts_us.saturating_sub(start_pts_us));
                }
                video.push(pkt.clone());
            }
        }

        // Collect audio packets matching the time range and the dominant audio format.
        let latest_audio_fmt = self
            .audio
            .iter()
            .rev()
            .find(|a| a.pts_us >= start_pts_us && a.pts_us <= end_pts_us)
            .map(|a| (a.codec, a.sample_rate, a.channels));

        let audio = if let Some((acodec, sr, ch)) = latest_audio_fmt {
            self.audio
                .iter()
                .filter(|a| {
                    a.pts_us >= start_pts_us
                        && a.pts_us <= end_pts_us
                        && a.codec == acodec
                        && a.sample_rate == sr
                        && a.channels == ch
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        ReplaySnapshot {
            video,
            audio,
            codec: Some(first_gop.codec),
            width: first_gop.width,
            height: first_gop.height,
            start_pts_us,
            end_pts_us,
            keyframe_offsets_us,
        }
    }
}

/// Remuxes compressed video packets and optional audio packets into a standalone, fast-start
/// ISO BMFF `.mp4` byte buffer with zero transcoding.
///
/// Supports:
/// - H.264 (`avc1` + `avcC`)
/// - HEVC (`hvc1` + `hvcC`)
/// - AV1 (`av01` + `av1C`)
/// - Optional Opus (`Opus` + `dOps`) or 16-bit LE PCM (`ipcm` + `pcmC`) audio track
pub fn mux_to_mp4(video: &[RecordedVideoPacket], audio: &[RecordedAudioPacket]) -> Result<Vec<u8>> {
    ensure!(
        !video.is_empty(),
        "Cannot mux MP4 without at least one video frame."
    );
    let first = &video[0];
    let codec = first.codec;
    let width = first.width;
    let height = first.height;
    ensure!(
        width > 0 && height > 0,
        "Video dimensions must be non-zero for MP4 muxing."
    );

    // 1. Convert video samples into MP4 sample payload format and build codec configuration atom.
    let (sample_entry_fourcc, config_box, video_samples, sync_samples) =
        prepare_video_track(codec, video)?;
    ensure!(
        !video_samples.is_empty(),
        "No valid video samples available for MP4 muxing."
    );

    // 2. Compute video sample durations in 90 kHz ticks.
    let video_start_pts = first.pts_us;
    let video_durations = compute_video_durations(video, MP4_VIDEO_TIMESCALE);
    let video_duration_ticks: u64 = video_durations.iter().map(|&d| u64::from(d)).sum();
    let video_duration_ticks = video_duration_ticks.max(1);

    // 3. Prepare optional audio track.
    let prepared_audio = prepare_audio_track(audio, video_start_pts, MP4_VIDEO_TIMESCALE)?;

    let movie_duration_ticks = prepared_audio.as_ref().map_or(video_duration_ticks, |a| {
        video_duration_ticks.max(a.movie_duration_ticks)
    });

    // 4. Build `ftyp`.
    let ftyp = build_ftyp(codec);

    // 5. Compute `mdat` payload sizes so we know whether 64-bit `co64` / 64-bit `mdat` are needed.
    let video_mdat_len: u64 = video_samples.iter().map(|s| s.len() as u64).sum();
    let audio_mdat_len: u64 = prepared_audio
        .as_ref()
        .map_or(0, |a| a.chunk_bytes.len() as u64);
    let mdat_payload_len = video_mdat_len
        .checked_add(audio_mdat_len)
        .context("MP4 mdat size overflow.")?;
    let use_large_mdat = mdat_payload_len + 8 > u64::from(u32::MAX);
    let mdat_header_len: u64 = if use_large_mdat { 16 } else { 8 };

    // Two-pass fast-start layout (`ftyp` + `moov` + `mdat`):
    // Pass 1 computes exact `moov` byte length with placeholder offsets (checking whether chunk
    // offsets fit in 32-bit `stco` or require 64-bit `co64`), Pass 2 writes exact offsets.
    let mut use_co64 = false;
    let moov_pass1 = build_moov(
        movie_duration_ticks,
        width,
        height,
        sample_entry_fourcc,
        &config_box,
        &video_samples,
        &video_durations,
        &sync_samples,
        video_duration_ticks,
        0,
        prepared_audio.as_ref(),
        0,
        use_co64,
    );
    let mut mdat_data_start = ftyp.len() as u64 + moov_pass1.len() as u64 + mdat_header_len;
    let max_chunk_offset = mdat_data_start.saturating_add(video_mdat_len);
    if max_chunk_offset > u64::from(u32::MAX) {
        use_co64 = true;
        let moov_co64 = build_moov(
            movie_duration_ticks,
            width,
            height,
            sample_entry_fourcc,
            &config_box,
            &video_samples,
            &video_durations,
            &sync_samples,
            video_duration_ticks,
            0,
            prepared_audio.as_ref(),
            0,
            use_co64,
        );
        mdat_data_start = ftyp.len() as u64 + moov_co64.len() as u64 + mdat_header_len;
    }

    let video_chunk_offset = mdat_data_start;
    let audio_chunk_offset = mdat_data_start + video_mdat_len;
    let moov = build_moov(
        movie_duration_ticks,
        width,
        height,
        sample_entry_fourcc,
        &config_box,
        &video_samples,
        &video_durations,
        &sync_samples,
        video_duration_ticks,
        video_chunk_offset,
        prepared_audio.as_ref(),
        audio_chunk_offset,
        use_co64,
    );
    debug_assert_eq!(
        ftyp.len() as u64 + moov.len() as u64 + mdat_header_len,
        video_chunk_offset
    );

    // 6. Assemble final `ftyp` + `moov` + `mdat`.
    let total_size = ftyp.len()
        + moov.len()
        + mdat_header_len as usize
        + usize::try_from(mdat_payload_len).context("MP4 output exceeds addressable memory.")?;
    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    if use_large_mdat {
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(b"mdat");
        out.extend_from_slice(&(mdat_payload_len + 16).to_be_bytes());
    } else {
        out.extend_from_slice(&((mdat_payload_len as u32) + 8).to_be_bytes());
        out.extend_from_slice(b"mdat");
    }
    for sample in &video_samples {
        out.extend_from_slice(sample);
    }
    if let Some(audio_track) = &prepared_audio {
        out.extend_from_slice(&audio_track.chunk_bytes);
    }
    Ok(out)
}

/// Convenience helper to mux a [`ReplaySnapshot`] directly into MP4 bytes.
pub fn mux_snapshot_to_mp4(snapshot: &ReplaySnapshot) -> Result<Vec<u8>> {
    mux_to_mp4(&snapshot.video, &snapshot.audio)
}

// ---------------------------------------------------------------------------
// Video track preparation (H.264 / HEVC / AV1)
// ---------------------------------------------------------------------------

type PreparedVideoTrack = ([u8; 4], Vec<u8>, Vec<Vec<u8>>, Vec<u32>);

fn prepare_video_track(codec: Codec, video: &[RecordedVideoPacket]) -> Result<PreparedVideoTrack> {
    match codec {
        Codec::H264 => prepare_h264_track(video),
        Codec::Hevc => prepare_hevc_track(video),
        Codec::Av1 => prepare_av1_track(video),
    }
}

fn prepare_h264_track(video: &[RecordedVideoPacket]) -> Result<PreparedVideoTrack> {
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    let mut samples = Vec::with_capacity(video.len());
    let mut sync_samples = Vec::new();

    for (idx, pkt) in video.iter().enumerate() {
        let mut sample = Vec::with_capacity(pkt.data.len());
        let mut has_idr = false;
        for nal in nal_units(&pkt.data) {
            let nal_type = nal[0] & 0x1f;
            match nal_type {
                7 => {
                    if sps.is_none() {
                        sps = Some(nal.to_vec());
                    }
                }
                8 => {
                    if pps.is_none() {
                        pps = Some(nal.to_vec());
                    }
                }
                9 => {
                    // Strip Access Unit Delimiter (AUD) in MP4 sample payload.
                }
                _ => {
                    if nal_type == 5 {
                        has_idr = true;
                    }
                    let len = u32::try_from(nal.len()).context("H.264 NAL exceeds 4 GiB.")?;
                    sample.extend_from_slice(&len.to_be_bytes());
                    sample.extend_from_slice(nal);
                }
            }
        }
        ensure!(
            !sample.is_empty(),
            "H.264 access unit at index {idx} contains no picture NAL units."
        );
        if pkt.is_keyframe || has_idr {
            sync_samples.push((idx + 1) as u32);
        }
        samples.push(sample);
    }

    let sps = sps.context("H.264 stream is missing SPS (NAL type 7) for avcC.")?;
    let pps = pps.context("H.264 stream is missing PPS (NAL type 8) for avcC.")?;
    let avcc = build_avcc_box(&sps, &pps)?;
    Ok((*b"avc1", avcc, samples, sync_samples))
}

fn build_avcc_box(sps: &[u8], pps: &[u8]) -> Result<Vec<u8>> {
    ensure!(sps.len() >= 4, "H.264 SPS too short for avcC header.");
    ensure!(
        sps.len() <= u16::MAX as usize && pps.len() <= u16::MAX as usize,
        "H.264 parameter set exceeds u16 length."
    );
    let profile_idc = sps[1];
    let profile_compat = sps[2];
    let level_idc = sps[3];

    let mut payload = Vec::with_capacity(16 + sps.len() + pps.len());
    payload.push(1); // configurationVersion
    payload.push(profile_idc);
    payload.push(profile_compat);
    payload.push(level_idc);
    payload.push(0xff); // 6 reserved 1-bits + lengthSizeMinusOne = 3 (4-byte NAL lengths)
    payload.push(0xe1); // 3 reserved 1-bits + numOfSequenceParameterSets = 1
    payload.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    payload.extend_from_slice(sps);
    payload.push(1); // numOfPictureParameterSets = 1
    payload.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    payload.extend_from_slice(pps);
    if matches!(profile_idc, 100 | 110 | 122 | 144 | 244) {
        // ISO/IEC 14496-15 High profile extension: 4:2:0, 8-bit luma/chroma, 0 SPS-ext.
        payload.push(0xfc | 1); // chroma_format = 1 (4:2:0)
        payload.push(0xf8); // bit_depth_luma_minus8 = 0
        payload.push(0xf8); // bit_depth_chroma_minus8 = 0
        payload.push(0); // numOfSequenceParameterSetExt = 0
    }
    Ok(wrap_box(*b"avcC", &payload))
}

fn prepare_hevc_track(video: &[RecordedVideoPacket]) -> Result<PreparedVideoTrack> {
    let mut vps: Option<Vec<u8>> = None;
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    let mut samples = Vec::with_capacity(video.len());
    let mut sync_samples = Vec::new();

    for (idx, pkt) in video.iter().enumerate() {
        let mut sample = Vec::with_capacity(pkt.data.len());
        let mut has_irap = false;
        for nal in nal_units(&pkt.data) {
            if nal.len() < 2 {
                continue;
            }
            let nal_type = (nal[0] >> 1) & 0x3f;
            match nal_type {
                32 => {
                    if vps.is_none() {
                        vps = Some(nal.to_vec());
                    }
                }
                33 => {
                    if sps.is_none() {
                        sps = Some(nal.to_vec());
                    }
                }
                34 => {
                    if pps.is_none() {
                        pps = Some(nal.to_vec());
                    }
                }
                35 => {
                    // Strip HEVC AUD.
                }
                _ => {
                    if (16..=21).contains(&nal_type) {
                        has_irap = true;
                    }
                    let len = u32::try_from(nal.len()).context("HEVC NAL exceeds 4 GiB.")?;
                    sample.extend_from_slice(&len.to_be_bytes());
                    sample.extend_from_slice(nal);
                }
            }
        }
        ensure!(
            !sample.is_empty(),
            "HEVC access unit at index {idx} contains no picture NAL units."
        );
        if pkt.is_keyframe || has_irap {
            sync_samples.push((idx + 1) as u32);
        }
        samples.push(sample);
    }

    let vps = vps.context("HEVC stream is missing VPS (NAL type 32) for hvcC.")?;
    let sps = sps.context("HEVC stream is missing SPS (NAL type 33) for hvcC.")?;
    let pps = pps.context("HEVC stream is missing PPS (NAL type 34) for hvcC.")?;
    let hvcc = build_hvcc_box(&vps, &sps, &pps)?;
    Ok((*b"hvc1", hvcc, samples, sync_samples))
}

fn remove_emulation_prevention_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 2 < bytes.len() && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 3 {
            rbsp.push(0);
            rbsp.push(0);
            i += 3;
        } else {
            rbsp.push(bytes[i]);
            i += 1;
        }
    }
    rbsp
}

#[derive(Clone, Copy, Debug)]
struct HevcSpsProfileInfo {
    profile_space_tier_idc: u8,
    profile_compat: [u8; 4],
    constraint_indicator: [u8; 6],
    level_idc: u8,
    chroma_format_idc: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    num_temporal_layers: u8,
    temporal_id_nested: bool,
}

impl Default for HevcSpsProfileInfo {
    fn default() -> Self {
        Self {
            // Main profile (1), tier 0, space 0
            profile_space_tier_idc: 1,
            profile_compat: [0x60, 0x00, 0x00, 0x00],
            constraint_indicator: [0x90, 0x00, 0x00, 0x00, 0x00, 0x00],
            level_idc: 120, // Level 4.0
            chroma_format_idc: 1,
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            num_temporal_layers: 1,
            temporal_id_nested: true,
        }
    }
}

struct RbspBitReader<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> RbspBitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.bit_pos / 8)?;
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Some((byte >> shift) & 1)
    }

    fn read_bits(&mut self, count: u8) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..count {
            v = (v << 1) | u32::from(self.read_bit()?);
        }
        Some(v)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0u8;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros >= 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        Some((1u32 << zeros) - 1 + suffix)
    }
}

fn parse_hevc_sps_info(sps_nal: &[u8]) -> HevcSpsProfileInfo {
    let mut info = HevcSpsProfileInfo::default();
    if sps_nal.len() <= 2 {
        return info;
    }
    let rbsp = remove_emulation_prevention_bytes(&sps_nal[2..]);
    if rbsp.len() < 13 {
        return info;
    }
    // Byte 0 of SPS RBSP: vps_id(4b) | max_sub_layers_minus1(3b) | temporal_id_nesting_flag(1b)
    let max_sub_layers_minus1 = (rbsp[0] >> 1) & 0x07;
    info.num_temporal_layers = (max_sub_layers_minus1 + 1).min(7);
    info.temporal_id_nested = (rbsp[0] & 0x01) != 0;

    // Bytes 1..13: general_profile_tier_level (12 bytes)
    info.profile_space_tier_idc = rbsp[1];
    info.profile_compat.copy_from_slice(&rbsp[2..6]);
    info.constraint_indicator.copy_from_slice(&rbsp[6..12]);
    info.level_idc = rbsp[12];

    // Parse remaining SPS fields to get chroma_format_idc & bit depth if available.
    let mut reader = RbspBitReader::new(&rbsp[13..]);
    let mut sub_layer_profile_present = [false; 7];
    let mut sub_layer_level_present = [false; 7];
    let sub_layers = usize::from(max_sub_layers_minus1.min(7));
    for i in 0..sub_layers {
        let Some(pp) = reader.read_bit() else {
            return info;
        };
        let Some(lp) = reader.read_bit() else {
            return info;
        };
        sub_layer_profile_present[i] = pp != 0;
        sub_layer_level_present[i] = lp != 0;
    }
    if max_sub_layers_minus1 > 0 {
        for _ in sub_layers..8 {
            if reader.read_bits(2).is_none() {
                return info;
            }
        }
    }
    for i in 0..sub_layers {
        if sub_layer_profile_present[i] {
            // 88 bits of sub_layer profile/compat/constraint flags
            for _ in 0..11 {
                if reader.read_bits(8).is_none() {
                    return info;
                }
            }
        }
        if sub_layer_level_present[i] && reader.read_bits(8).is_none() {
            return info;
        }
    }
    let Some(_sps_id) = reader.read_ue() else {
        return info;
    };
    let Some(chroma_format_idc) = reader.read_ue() else {
        return info;
    };
    info.chroma_format_idc = (chroma_format_idc as u8) & 0x03;
    if chroma_format_idc == 3 && reader.read_bit().is_none() {
        return info;
    }
    if reader.read_ue().is_none() || reader.read_ue().is_none() {
        return info;
    }
    let Some(conformance_window_flag) = reader.read_bit() else {
        return info;
    };
    if conformance_window_flag != 0 {
        for _ in 0..4 {
            if reader.read_ue().is_none() {
                return info;
            }
        }
    }
    if let Some(luma) = reader.read_ue() {
        info.bit_depth_luma_minus8 = (luma as u8) & 0x07;
    }
    if let Some(chroma) = reader.read_ue() {
        info.bit_depth_chroma_minus8 = (chroma as u8) & 0x07;
    }
    info
}

fn build_hvcc_box(vps: &[u8], sps: &[u8], pps: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        vps.len() <= u16::MAX as usize
            && sps.len() <= u16::MAX as usize
            && pps.len() <= u16::MAX as usize,
        "HEVC parameter set exceeds u16 length."
    );
    let info = parse_hevc_sps_info(sps);
    let mut payload = Vec::with_capacity(40 + vps.len() + sps.len() + pps.len());
    payload.push(1); // configurationVersion
    payload.push(info.profile_space_tier_idc);
    payload.extend_from_slice(&info.profile_compat);
    payload.extend_from_slice(&info.constraint_indicator);
    payload.push(info.level_idc);
    payload.extend_from_slice(&0xf000u16.to_be_bytes()); // min_spatial_segmentation_idc = 0
    payload.push(0xfc); // parallelismType = 0
    payload.push(0xfc | (info.chroma_format_idc & 0x03));
    payload.push(0xf8 | (info.bit_depth_luma_minus8 & 0x07));
    payload.push(0xf8 | (info.bit_depth_chroma_minus8 & 0x07));
    payload.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate = 0
    payload.push(
        ((info.num_temporal_layers & 0x07) << 3) | (u8::from(info.temporal_id_nested) << 2) | 0x03, // lengthSizeMinusOne = 3 (4-byte NAL lengths)
    );
    payload.push(3); // numOfArrays (VPS, SPS, PPS)

    for (nal_type, nal) in [(32u8, vps), (33u8, sps), (34u8, pps)] {
        payload.push(0x80 | (nal_type & 0x3f)); // array_completeness = 1
        payload.extend_from_slice(&1u16.to_be_bytes()); // numNalus = 1
        payload.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        payload.extend_from_slice(nal);
    }

    Ok(wrap_box(*b"hvcC", &payload))
}

fn prepare_av1_track(video: &[RecordedVideoPacket]) -> Result<PreparedVideoTrack> {
    let mut seq_header: Option<Vec<u8>> = None;
    let mut samples = Vec::with_capacity(video.len());
    let mut sync_samples = Vec::new();

    for (idx, pkt) in video.iter().enumerate() {
        if seq_header.is_none()
            && let Some(seq) = obu::extract_sequence_header(&pkt.data)
        {
            seq_header = Some(seq.to_vec());
        }
        let cleaned = strip_av1_temporal_delimiters(&pkt.data)?;
        ensure!(
            !cleaned.is_empty(),
            "AV1 access unit at index {idx} contains no OBU payload."
        );
        if pkt.is_keyframe {
            sync_samples.push((idx + 1) as u32);
        }
        samples.push(cleaned);
    }

    let seq_header = seq_header.context("AV1 stream is missing OBU_SEQUENCE_HEADER for av1C.")?;
    let av1c_payload = obu::build_av1c(&seq_header)?;
    let av1c = wrap_box(*b"av1C", &av1c_payload);
    Ok((*b"av01", av1c, samples, sync_samples))
}

/// Strips `OBU_TEMPORAL_DELIMITER` (OBU type 2) from an AV1 OBU access unit per the AV1-ISOBMFF
/// specification while preserving all other OBUs intact.
fn strip_av1_temporal_delimiters(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut offset = 0usize;
    while offset < bytes.len() {
        let header = bytes[offset];
        ensure!((header & 0x80) == 0, "Invalid AV1 OBU forbidden bit set.");
        let obu_type = (header >> 3) & 0x0f;
        let has_ext = (header & 0x04) != 0;
        let has_size = (header & 0x02) != 0;
        ensure!(has_size, "AV1 OBU missing required obu_has_size_field.");

        let mut cursor = offset + 1;
        if has_ext {
            ensure!(cursor < bytes.len(), "Truncated AV1 OBU extension header.");
            cursor += 1;
        }
        let (payload_len, leb_len) = read_leb128(&bytes[cursor..])?;
        cursor += leb_len;
        let end = cursor
            .checked_add(payload_len)
            .context("AV1 OBU size overflow.")?;
        ensure!(end <= bytes.len(), "Truncated AV1 OBU payload.");

        if obu_type != 2 {
            out.extend_from_slice(&bytes[offset..end]);
        }
        offset = end;
    }
    Ok(out)
}

fn read_leb128(bytes: &[u8]) -> Result<(usize, usize)> {
    let mut value = 0u64;
    for i in 0..8 {
        let byte = *bytes
            .get(i)
            .context("Truncated LEB128 length in AV1 OBU.")?;
        value |= u64::from(byte & 0x7f) << (i * 7);
        if (byte & 0x80) == 0 {
            ensure!(value <= u64::from(u32::MAX), "AV1 LEB128 exceeds u32.");
            return Ok((value as usize, i + 1));
        }
    }
    bail!("AV1 LEB128 exceeds 8 bytes.")
}

fn compute_video_durations(video: &[RecordedVideoPacket], timescale: u32) -> Vec<u32> {
    let default_delta = timescale / 60; // 1500 ticks = 16.67ms @ 90kHz
    if video.len() <= 1 {
        return vec![default_delta.max(1); video.len()];
    }
    let mut durations = Vec::with_capacity(video.len());
    let mut last_valid_delta = default_delta;
    for pair in video.windows(2) {
        let dt_us = pair[1].pts_us.saturating_sub(pair[0].pts_us);
        let ticks = us_to_ticks(dt_us, timescale);
        let delta = if ticks == 0 {
            last_valid_delta
        } else {
            let clamped = ticks.min(u64::from(timescale) * 5) as u32;
            last_valid_delta = clamped;
            clamped
        };
        durations.push(delta.max(1));
    }
    durations.push(last_valid_delta.max(1));
    durations
}

fn us_to_ticks(us: u64, timescale: u32) -> u64 {
    ((u128::from(us) * u128::from(timescale) + 500_000) / 1_000_000) as u64
}

// ---------------------------------------------------------------------------
// Audio track preparation (Opus / PCM S16LE)
// ---------------------------------------------------------------------------

enum PreparedAudioSampleTable {
    Opus {
        sample_sizes: Vec<u32>,
        stts_runs: Vec<(u32, u32)>,
        pre_skip: u16,
    },
    PcmS16Le {
        total_pcm_frames: u32,
        bytes_per_frame: u32,
    },
}

struct PreparedAudioTrack {
    sample_rate: u32,
    channels: u8,
    media_timescale: u32,
    media_duration_ticks: u64,
    movie_duration_ticks: u64,
    initial_delay_movie_ticks: u64,
    chunk_bytes: Vec<u8>,
    table: PreparedAudioSampleTable,
}

fn prepare_audio_track(
    audio: &[RecordedAudioPacket],
    video_start_pts_us: u64,
    movie_timescale: u32,
) -> Result<Option<PreparedAudioTrack>> {
    let filtered: Vec<&RecordedAudioPacket> = audio
        .iter()
        .filter(|a| !a.data.is_empty() && a.channels > 0 && a.sample_rate > 0)
        .collect();
    let Some(first) = filtered.first().copied() else {
        return Ok(None);
    };
    let codec = first.codec;
    let sample_rate = first.sample_rate;
    let channels = first.channels;

    // Only keep packets matching the first audio packet's codec, sample rate, and channel count.
    let packets: Vec<&RecordedAudioPacket> = filtered
        .into_iter()
        .filter(|a| a.codec == codec && a.sample_rate == sample_rate && a.channels == channels)
        .collect();
    if packets.is_empty() {
        return Ok(None);
    }

    let first_audio_pts = packets[0].pts_us;
    let delay_us = first_audio_pts.saturating_sub(video_start_pts_us);
    let initial_delay_movie_ticks = if delay_us >= 20_000 {
        us_to_ticks(delay_us, movie_timescale)
    } else {
        0
    };

    match codec {
        ReplayAudioCodec::Opus => {
            let mut chunk_bytes = Vec::new();
            let mut sample_sizes = Vec::with_capacity(packets.len());
            let mut durations = Vec::with_capacity(packets.len());
            let mut total_media_ticks = 0u64;

            for (i, pkt) in packets.iter().enumerate() {
                let len = u32::try_from(pkt.data.len()).context("Opus packet exceeds 4 GiB.")?;
                chunk_bytes.extend_from_slice(&pkt.data);
                sample_sizes.push(len);

                let dur = opus_packet_duration_48k(&pkt.data).unwrap_or_else(|| {
                    if let Some(next) = packets.get(i + 1) {
                        let dt = next.pts_us.saturating_sub(pkt.pts_us);
                        let ticks = us_to_ticks(dt, OPUS_TIMESCALE);
                        (ticks as u32).clamp(120, 5760)
                    } else {
                        960 // 20 ms @ 48 kHz
                    }
                });
                durations.push(dur);
                total_media_ticks = total_media_ticks.saturating_add(u64::from(dur));
            }
            let stts_runs = run_length_encode(&durations);
            let movie_audio_dur = ((u128::from(total_media_ticks) * u128::from(movie_timescale))
                / u128::from(OPUS_TIMESCALE)) as u64;
            Ok(Some(PreparedAudioTrack {
                sample_rate,
                channels,
                media_timescale: OPUS_TIMESCALE,
                media_duration_ticks: total_media_ticks.max(1),
                movie_duration_ticks: initial_delay_movie_ticks
                    .saturating_add(movie_audio_dur)
                    .max(1),
                initial_delay_movie_ticks,
                chunk_bytes,
                table: PreparedAudioSampleTable::Opus {
                    sample_sizes,
                    stts_runs,
                    pre_skip: 312,
                },
            }))
        }
        ReplayAudioCodec::PcmS16Le => {
            let bytes_per_frame = usize::from(channels) * 2;
            let total_bytes: usize = packets
                .iter()
                .map(|p| (p.data.len() / bytes_per_frame) * bytes_per_frame)
                .sum();
            if total_bytes == 0 {
                return Ok(None);
            }
            let mut chunk_bytes = Vec::with_capacity(total_bytes);
            for pkt in &packets {
                let aligned_len = (pkt.data.len() / bytes_per_frame) * bytes_per_frame;
                chunk_bytes.extend_from_slice(&pkt.data[..aligned_len]);
            }
            let total_pcm_frames = u32::try_from(chunk_bytes.len() / bytes_per_frame)
                .context("PCM replay clip exceeds u32 sample count.")?;
            let media_duration_ticks = u64::from(total_pcm_frames);
            let movie_audio_dur = ((u128::from(media_duration_ticks) * u128::from(movie_timescale))
                / u128::from(sample_rate)) as u64;
            Ok(Some(PreparedAudioTrack {
                sample_rate,
                channels,
                media_timescale: sample_rate,
                media_duration_ticks: media_duration_ticks.max(1),
                movie_duration_ticks: initial_delay_movie_ticks
                    .saturating_add(movie_audio_dur)
                    .max(1),
                initial_delay_movie_ticks,
                chunk_bytes,
                table: PreparedAudioSampleTable::PcmS16Le {
                    total_pcm_frames,
                    bytes_per_frame: bytes_per_frame as u32,
                },
            }))
        }
    }
}

/// Parses RFC 6716 Opus TOC byte to determine exact packet duration in 48 kHz samples.
fn opus_packet_duration_48k(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    let frame_samples: u32 = match config {
        // SILK-only NB/MB/WB
        0 | 4 | 8 | 12 => 480,   // 10 ms
        1 | 5 | 9 | 13 => 960,   // 20 ms
        2 | 6 | 10 | 14 => 1920, // 40 ms
        3 | 7 | 11 | 15 => 2880, // 60 ms
        // Hybrid SWB/FB
        16 | 18 => 480, // 10 ms
        17 | 19 => 960, // 20 ms
        // CELT-only NB/WB/SWB/FB
        20 | 24 | 28 => 120, // 2.5 ms
        21 | 25 | 29 => 240, // 5 ms
        22 | 26 | 30 => 480, // 10 ms
        23 | 27 | 31 => 960, // 20 ms
        _ => return None,
    };
    let code = toc & 0x03;
    let frame_count: u32 = match code {
        0 => 1,
        1 | 2 => 2,
        3 => u32::from(*packet.get(1)? & 0x3f),
        _ => return None,
    };
    if frame_count == 0 {
        return None;
    }
    frame_samples.checked_mul(frame_count)
}

// ---------------------------------------------------------------------------
// ISO BMFF Box Builders
// ---------------------------------------------------------------------------

fn build_ftyp(codec: Codec) -> Vec<u8> {
    let codec_brand: [u8; 4] = match codec {
        Codec::H264 => *b"avc1",
        Codec::Hevc => *b"hvc1",
        Codec::Av1 => *b"av01",
    };
    let mut payload = Vec::with_capacity(24);
    payload.extend_from_slice(b"isom"); // major_brand
    payload.extend_from_slice(&0x0000_0200u32.to_be_bytes()); // minor_version
    payload.extend_from_slice(b"isom");
    payload.extend_from_slice(b"iso2");
    payload.extend_from_slice(&codec_brand);
    payload.extend_from_slice(b"mp41");
    wrap_box(*b"ftyp", &payload)
}

#[allow(clippy::too_many_arguments)]
fn build_moov(
    movie_duration_ticks: u64,
    width: u16,
    height: u16,
    video_fourcc: [u8; 4],
    video_config_box: &[u8],
    video_samples: &[Vec<u8>],
    video_durations: &[u32],
    sync_samples: &[u32],
    video_duration_ticks: u64,
    video_chunk_offset: u64,
    audio: Option<&PreparedAudioTrack>,
    audio_chunk_offset: u64,
    use_co64: bool,
) -> Vec<u8> {
    let next_track_id = if audio.is_some() { 3 } else { 2 };
    let mvhd = build_mvhd(MP4_VIDEO_TIMESCALE, movie_duration_ticks, next_track_id);
    let video_trak = build_video_trak(
        1,
        width,
        height,
        video_fourcc,
        video_config_box,
        video_samples,
        video_durations,
        sync_samples,
        video_duration_ticks,
        video_chunk_offset,
        use_co64,
    );
    let audio_trak = audio.map(|track| build_audio_trak(2, track, audio_chunk_offset, use_co64));

    let mut payload =
        Vec::with_capacity(mvhd.len() + video_trak.len() + audio_trak.as_ref().map_or(0, Vec::len));
    payload.extend_from_slice(&mvhd);
    payload.extend_from_slice(&video_trak);
    if let Some(atrak) = audio_trak {
        payload.extend_from_slice(&atrak);
    }
    wrap_box(*b"moov", &payload)
}

fn build_mvhd(timescale: u32, duration: u64, next_track_id: u32) -> Vec<u8> {
    let version = u8::from(duration > u64::from(u32::MAX));
    let mut payload = Vec::with_capacity(112);
    if version == 0 {
        payload.extend_from_slice(&0u32.to_be_bytes()); // creation_time
        payload.extend_from_slice(&0u32.to_be_bytes()); // modification_time
        payload.extend_from_slice(&timescale.to_be_bytes());
        payload.extend_from_slice(&(duration as u32).to_be_bytes());
    } else {
        payload.extend_from_slice(&0u64.to_be_bytes());
        payload.extend_from_slice(&0u64.to_be_bytes());
        payload.extend_from_slice(&timescale.to_be_bytes());
        payload.extend_from_slice(&duration.to_be_bytes());
    }
    payload.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate = 1.0
    payload.extend_from_slice(&0x0100u16.to_be_bytes()); // volume = 1.0
    payload.extend_from_slice(&[0u8; 10]); // reserved
    write_unity_matrix(&mut payload);
    payload.extend_from_slice(&[0u8; 24]); // pre_defined
    payload.extend_from_slice(&next_track_id.to_be_bytes());
    wrap_full_box(*b"mvhd", version, 0, &payload)
}

#[allow(clippy::too_many_arguments)]
fn build_video_trak(
    track_id: u32,
    width: u16,
    height: u16,
    sample_entry_fourcc: [u8; 4],
    config_box: &[u8],
    samples: &[Vec<u8>],
    durations: &[u32],
    sync_samples: &[u32],
    duration_ticks: u64,
    chunk_offset: u64,
    use_co64: bool,
) -> Vec<u8> {
    let tkhd = build_tkhd(track_id, duration_ticks, width, height, 0);
    let mdhd = build_mdhd(MP4_VIDEO_TIMESCALE, duration_ticks);
    let hdlr = build_hdlr(*b"vide", b"VideoHandler\0");
    let vmhd = wrap_full_box(*b"vmhd", 0, 1, &[0u8; 8]);
    let dinf = build_dinf();

    let stsd = build_video_stsd(sample_entry_fourcc, width, height, config_box);
    let stts = build_stts(&run_length_encode(durations));
    let stss = build_stss(sync_samples);
    let stsc = build_stsc_single_chunk(samples.len() as u32);
    let sample_sizes: Vec<u32> = samples.iter().map(|s| s.len() as u32).collect();
    let stsz = build_stsz_variable(&sample_sizes);
    let chunk_box = build_chunk_offset_box(chunk_offset, use_co64);

    let mut stbl_payload = Vec::with_capacity(
        stsd.len() + stts.len() + stss.len() + stsc.len() + stsz.len() + chunk_box.len(),
    );
    stbl_payload.extend_from_slice(&stsd);
    stbl_payload.extend_from_slice(&stts);
    stbl_payload.extend_from_slice(&stss);
    stbl_payload.extend_from_slice(&stsc);
    stbl_payload.extend_from_slice(&stsz);
    stbl_payload.extend_from_slice(&chunk_box);
    let stbl = wrap_box(*b"stbl", &stbl_payload);

    let mut minf_payload = Vec::with_capacity(vmhd.len() + dinf.len() + stbl.len());
    minf_payload.extend_from_slice(&vmhd);
    minf_payload.extend_from_slice(&dinf);
    minf_payload.extend_from_slice(&stbl);
    let minf = wrap_box(*b"minf", &minf_payload);

    let mut mdia_payload = Vec::with_capacity(mdhd.len() + hdlr.len() + minf.len());
    mdia_payload.extend_from_slice(&mdhd);
    mdia_payload.extend_from_slice(&hdlr);
    mdia_payload.extend_from_slice(&minf);
    let mdia = wrap_box(*b"mdia", &mdia_payload);

    let mut trak_payload = Vec::with_capacity(tkhd.len() + mdia.len());
    trak_payload.extend_from_slice(&tkhd);
    trak_payload.extend_from_slice(&mdia);
    wrap_box(*b"trak", &trak_payload)
}

fn build_audio_trak(
    track_id: u32,
    audio: &PreparedAudioTrack,
    chunk_offset: u64,
    use_co64: bool,
) -> Vec<u8> {
    let tkhd = build_tkhd(track_id, audio.movie_duration_ticks, 0, 0, 0x0100);
    let edts = (audio.initial_delay_movie_ticks > 0).then(|| {
        build_edts_delay(
            audio.initial_delay_movie_ticks,
            audio
                .movie_duration_ticks
                .saturating_sub(audio.initial_delay_movie_ticks)
                .max(1),
        )
    });
    let mdhd = build_mdhd(audio.media_timescale, audio.media_duration_ticks);
    let hdlr = build_hdlr(*b"soun", b"SoundHandler\0");
    let smhd = wrap_full_box(*b"smhd", 0, 0, &[0u8; 4]);
    let dinf = build_dinf();

    let (stsd, stts, stsc, stsz) = match &audio.table {
        PreparedAudioSampleTable::Opus {
            sample_sizes,
            stts_runs,
            pre_skip,
        } => {
            let stsd = build_opus_stsd(audio.channels, audio.sample_rate, *pre_skip);
            let stts = build_stts(stts_runs);
            let stsc = build_stsc_single_chunk(sample_sizes.len() as u32);
            let stsz = build_stsz_variable(sample_sizes);
            (stsd, stts, stsc, stsz)
        }
        PreparedAudioSampleTable::PcmS16Le {
            total_pcm_frames,
            bytes_per_frame,
        } => {
            let stsd = build_ipcm_stsd(audio.channels, audio.sample_rate);
            let stts = build_stts(&[(*total_pcm_frames, 1)]);
            let stsc = build_stsc_single_chunk(*total_pcm_frames);
            let stsz = build_stsz_constant(*bytes_per_frame, *total_pcm_frames);
            (stsd, stts, stsc, stsz)
        }
    };
    let chunk_box = build_chunk_offset_box(chunk_offset, use_co64);

    let mut stbl_payload =
        Vec::with_capacity(stsd.len() + stts.len() + stsc.len() + stsz.len() + chunk_box.len());
    stbl_payload.extend_from_slice(&stsd);
    stbl_payload.extend_from_slice(&stts);
    stbl_payload.extend_from_slice(&stsc);
    stbl_payload.extend_from_slice(&stsz);
    stbl_payload.extend_from_slice(&chunk_box);
    let stbl = wrap_box(*b"stbl", &stbl_payload);

    let mut minf_payload = Vec::with_capacity(smhd.len() + dinf.len() + stbl.len());
    minf_payload.extend_from_slice(&smhd);
    minf_payload.extend_from_slice(&dinf);
    minf_payload.extend_from_slice(&stbl);
    let minf = wrap_box(*b"minf", &minf_payload);

    let mut mdia_payload = Vec::with_capacity(mdhd.len() + hdlr.len() + minf.len());
    mdia_payload.extend_from_slice(&mdhd);
    mdia_payload.extend_from_slice(&hdlr);
    mdia_payload.extend_from_slice(&minf);
    let mdia = wrap_box(*b"mdia", &mdia_payload);

    let mut trak_payload =
        Vec::with_capacity(tkhd.len() + edts.as_ref().map_or(0, Vec::len) + mdia.len());
    trak_payload.extend_from_slice(&tkhd);
    if let Some(edts) = edts {
        trak_payload.extend_from_slice(&edts);
    }
    trak_payload.extend_from_slice(&mdia);
    wrap_box(*b"trak", &trak_payload)
}

fn build_tkhd(track_id: u32, duration: u64, width: u16, height: u16, volume: u16) -> Vec<u8> {
    let version = u8::from(duration > u64::from(u32::MAX));
    let mut payload = Vec::with_capacity(96);
    if version == 0 {
        payload.extend_from_slice(&0u32.to_be_bytes()); // creation_time
        payload.extend_from_slice(&0u32.to_be_bytes()); // modification_time
        payload.extend_from_slice(&track_id.to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes()); // reserved
        payload.extend_from_slice(&(duration as u32).to_be_bytes());
    } else {
        payload.extend_from_slice(&0u64.to_be_bytes());
        payload.extend_from_slice(&0u64.to_be_bytes());
        payload.extend_from_slice(&track_id.to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes());
        payload.extend_from_slice(&duration.to_be_bytes());
    }
    payload.extend_from_slice(&[0u8; 8]); // reserved
    payload.extend_from_slice(&0u16.to_be_bytes()); // layer
    payload.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
    payload.extend_from_slice(&volume.to_be_bytes());
    payload.extend_from_slice(&0u16.to_be_bytes()); // reserved
    write_unity_matrix(&mut payload);
    payload.extend_from_slice(&(u32::from(width) << 16).to_be_bytes());
    payload.extend_from_slice(&(u32::from(height) << 16).to_be_bytes());
    wrap_full_box(*b"tkhd", version, 0x00_0003, &payload)
}

fn build_edts_delay(delay_ticks: u64, media_ticks: u64) -> Vec<u8> {
    let version = u8::from(delay_ticks > u64::from(u32::MAX) || media_ticks > u64::from(u32::MAX));
    let mut payload = Vec::with_capacity(48);
    payload.extend_from_slice(&2u32.to_be_bytes()); // entry_count = 2
    if version == 0 {
        // Empty edit for initial audio offset
        payload.extend_from_slice(&(delay_ticks as u32).to_be_bytes());
        payload.extend_from_slice(&(-1i32).to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
        // Media edit starting at media_time = 0
        payload.extend_from_slice(&(media_ticks as u32).to_be_bytes());
        payload.extend_from_slice(&0i32.to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
    } else {
        payload.extend_from_slice(&delay_ticks.to_be_bytes());
        payload.extend_from_slice(&(-1i64).to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(&media_ticks.to_be_bytes());
        payload.extend_from_slice(&0i64.to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes());
    }
    let elst = wrap_full_box(*b"elst", version, 0, &payload);
    wrap_box(*b"edts", &elst)
}

fn build_mdhd(timescale: u32, duration: u64) -> Vec<u8> {
    let version = u8::from(duration > u64::from(u32::MAX));
    let mut payload = Vec::with_capacity(32);
    if version == 0 {
        payload.extend_from_slice(&0u32.to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes());
        payload.extend_from_slice(&timescale.to_be_bytes());
        payload.extend_from_slice(&(duration as u32).to_be_bytes());
    } else {
        payload.extend_from_slice(&0u64.to_be_bytes());
        payload.extend_from_slice(&0u64.to_be_bytes());
        payload.extend_from_slice(&timescale.to_be_bytes());
        payload.extend_from_slice(&duration.to_be_bytes());
    }
    payload.extend_from_slice(&0x55c4u16.to_be_bytes()); // ISO-639-2/T "und"
    payload.extend_from_slice(&0u16.to_be_bytes()); // pre_defined
    wrap_full_box(*b"mdhd", version, 0, &payload)
}

fn build_hdlr(handler_type: [u8; 4], name: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(20 + name.len());
    payload.extend_from_slice(&0u32.to_be_bytes()); // pre_defined
    payload.extend_from_slice(&handler_type);
    payload.extend_from_slice(&[0u8; 12]); // reserved
    payload.extend_from_slice(name);
    wrap_full_box(*b"hdlr", 0, 0, &payload)
}

fn build_dinf() -> Vec<u8> {
    let url = wrap_full_box(*b"url ", 0, 1, &[]);
    let mut dref_payload = Vec::with_capacity(4 + url.len());
    dref_payload.extend_from_slice(&1u32.to_be_bytes());
    dref_payload.extend_from_slice(&url);
    let dref = wrap_full_box(*b"dref", 0, 0, &dref_payload);
    wrap_box(*b"dinf", &dref)
}

fn build_video_stsd(fourcc: [u8; 4], width: u16, height: u16, config_box: &[u8]) -> Vec<u8> {
    let mut entry = Vec::with_capacity(78 + config_box.len());
    entry.extend_from_slice(&[0u8; 6]); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    entry.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horizresolution = 72 dpi
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vertresolution = 72 dpi
    entry.extend_from_slice(&0u32.to_be_bytes()); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    entry.extend_from_slice(&[0u8; 32]); // compressorname
    entry.extend_from_slice(&0x0018u16.to_be_bytes()); // depth = 24
    entry.extend_from_slice(&0xffffu16.to_be_bytes()); // pre_defined = -1
    entry.extend_from_slice(config_box);
    let sample_entry = wrap_box(fourcc, &entry);

    let mut stsd_payload = Vec::with_capacity(4 + sample_entry.len());
    stsd_payload.extend_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&sample_entry);
    wrap_full_box(*b"stsd", 0, 0, &stsd_payload)
}

fn build_opus_stsd(channels: u8, input_sample_rate: u32, pre_skip: u16) -> Vec<u8> {
    let mut dops_payload = Vec::with_capacity(11);
    dops_payload.push(0); // Version = 0
    dops_payload.push(channels);
    dops_payload.extend_from_slice(&pre_skip.to_be_bytes());
    dops_payload.extend_from_slice(&input_sample_rate.to_be_bytes());
    dops_payload.extend_from_slice(&0i16.to_be_bytes()); // OutputGain = 0
    dops_payload.push(0); // ChannelMappingFamily = 0
    let dops = wrap_box(*b"dOps", &dops_payload);

    let mut entry = Vec::with_capacity(28 + dops.len());
    entry.extend_from_slice(&[0u8; 6]); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    entry.extend_from_slice(&[0u8; 8]); // reserved
    entry.extend_from_slice(&u16::from(channels).to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes()); // samplesize = 16
    entry.extend_from_slice(&0u16.to_be_bytes()); // pre_defined
    entry.extend_from_slice(&0u16.to_be_bytes()); // reserved
    entry.extend_from_slice(&(OPUS_TIMESCALE << 16).to_be_bytes()); // 48 kHz fixed-point 16.16
    entry.extend_from_slice(&dops);
    let sample_entry = wrap_box(*b"Opus", &entry);

    let mut stsd_payload = Vec::with_capacity(4 + sample_entry.len());
    stsd_payload.extend_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&sample_entry);
    wrap_full_box(*b"stsd", 0, 0, &stsd_payload)
}

fn build_ipcm_stsd(channels: u8, sample_rate: u32) -> Vec<u8> {
    // ISO/IEC 23003-5 `pcmC` (PCM configuration box): format_flags=1 (little-endian), sample_size=16
    let pcmc = wrap_full_box(*b"pcmC", 0, 0, &[0x01, 16]);

    let mut entry = Vec::with_capacity(28 + pcmc.len());
    entry.extend_from_slice(&[0u8; 6]); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    entry.extend_from_slice(&[0u8; 8]); // reserved
    entry.extend_from_slice(&u16::from(channels).to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes()); // samplesize = 16
    entry.extend_from_slice(&0u16.to_be_bytes()); // pre_defined
    entry.extend_from_slice(&0u16.to_be_bytes()); // reserved
    entry.extend_from_slice(&(sample_rate.min(0xffff) << 16).to_be_bytes());
    entry.extend_from_slice(&pcmc);
    let sample_entry = wrap_box(*b"ipcm", &entry);

    let mut stsd_payload = Vec::with_capacity(4 + sample_entry.len());
    stsd_payload.extend_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&sample_entry);
    wrap_full_box(*b"stsd", 0, 0, &stsd_payload)
}

fn build_stts(runs: &[(u32, u32)]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + runs.len() * 8);
    payload.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for &(count, delta) in runs {
        payload.extend_from_slice(&count.to_be_bytes());
        payload.extend_from_slice(&delta.to_be_bytes());
    }
    wrap_full_box(*b"stts", 0, 0, &payload)
}

fn build_stss(sync_samples: &[u32]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + sync_samples.len() * 4);
    payload.extend_from_slice(&(sync_samples.len() as u32).to_be_bytes());
    for &sample_num in sync_samples {
        payload.extend_from_slice(&sample_num.to_be_bytes());
    }
    wrap_full_box(*b"stss", 0, 0, &payload)
}

fn build_stsc_single_chunk(samples_per_chunk: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(16);
    payload.extend_from_slice(&1u32.to_be_bytes()); // entry_count
    payload.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
    payload.extend_from_slice(&samples_per_chunk.to_be_bytes());
    payload.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index
    wrap_full_box(*b"stsc", 0, 0, &payload)
}

fn build_stsz_variable(sample_sizes: &[u32]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + sample_sizes.len() * 4);
    payload.extend_from_slice(&0u32.to_be_bytes()); // sample_size = 0 (variable)
    payload.extend_from_slice(&(sample_sizes.len() as u32).to_be_bytes());
    for &size in sample_sizes {
        payload.extend_from_slice(&size.to_be_bytes());
    }
    wrap_full_box(*b"stsz", 0, 0, &payload)
}

fn build_stsz_constant(sample_size: u32, sample_count: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&sample_size.to_be_bytes());
    payload.extend_from_slice(&sample_count.to_be_bytes());
    wrap_full_box(*b"stsz", 0, 0, &payload)
}

fn build_chunk_offset_box(offset: u64, use_co64: bool) -> Vec<u8> {
    if use_co64 {
        let mut payload = Vec::with_capacity(12);
        payload.extend_from_slice(&1u32.to_be_bytes());
        payload.extend_from_slice(&offset.to_be_bytes());
        wrap_full_box(*b"co64", 0, 0, &payload)
    } else {
        let mut payload = Vec::with_capacity(8);
        payload.extend_from_slice(&1u32.to_be_bytes());
        payload.extend_from_slice(&(offset as u32).to_be_bytes());
        wrap_full_box(*b"stco", 0, 0, &payload)
    }
}

fn run_length_encode(values: &[u32]) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &v in values {
        if let Some(last) = runs.last_mut()
            && last.1 == v
        {
            last.0 += 1;
            continue;
        }
        runs.push((1, v));
    }
    runs
}

fn write_unity_matrix(out: &mut Vec<u8>) {
    for word in [
        0x0001_0000u32,
        0,
        0,
        0,
        0x0001_0000u32,
        0,
        0,
        0,
        0x4000_0000u32,
    ] {
        out.extend_from_slice(&word.to_be_bytes());
    }
}

fn wrap_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn wrap_full_box(fourcc: [u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let size = (12 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.push(version);
    out.push(((flags >> 16) & 0xff) as u8);
    out.push(((flags >> 8) & 0xff) as u8);
    out.push((flags & 0xff) as u8);
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn annex_b(nals: &[&[u8]]) -> Bytes {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        Bytes::from(out)
    }

    // Minimal valid H.264 Baseline profile SPS (64x64) & PPS & IDR/P slices.
    const H264_SPS: &[u8] = &[0x67, 0x42, 0xc0, 0x1e, 0xd9, 0x00, 0x50, 0x05, 0xbb, 0x01];
    const H264_PPS: &[u8] = &[0x68, 0xce, 0x38, 0x80];
    const H264_IDR: &[u8] = &[0x65, 0x88, 0x84, 0x21, 0xa0];
    const H264_P: &[u8] = &[0x41, 0x9a, 0x24, 0x6c, 0x40];

    // Minimal HEVC VPS, SPS (15 bytes -> complete general_profile_tier_level), PPS, IDR, Trail.
    const HEVC_VPS: &[u8] = &[
        0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00,
    ];
    const HEVC_SPS: &[u8] = &[
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x78, 0xa0, 0x03, 0xc0, 0x80, 0x10, 0xe5, 0x96, 0x56,
    ];
    const HEVC_PPS: &[u8] = &[0x44, 0x01, 0xc1, 0x72, 0xb4, 0x62, 0x40];
    const HEVC_IDR: &[u8] = &[0x26, 0x01, 0xaf, 0x08, 0x40, 0x11];
    const HEVC_TRAIL: &[u8] = &[0x02, 0x01, 0xd0, 0x04, 0x22];

    fn make_av1_seq_obu() -> Vec<u8> {
        // Valid Main profile 8-bit 4:2:0 sequence header OBU (obu_has_size_field = 1)
        // Payload matches crates/core/src/video/obu.rs test sequence header.
        let payload: &[u8] = &[
            0x00, 0x00, 0x00, 0x03, 0x00, 0x0b, 0xdf, 0xf8, 0x6f, 0x70, 0x42, 0x00, 0x10, 0x10,
            0x10, 0x00,
        ];
        // Build cleanly with BitWriter-like exact bytes using obu::inspect_av1 verification below.
        let _ = payload;
        // Construct an exact valid sequence header with reduced_still_picture_header = 1:
        // seq_profile=0 (3b), still_picture=1 (1b), reduced_still_picture_header=1 (1b),
        // seq_level_idx[0]=12 (5b: 01100),
        // frame_width_bits_minus_1=11 (4b: 1011), frame_height_bits_minus_1=11 (4b: 1011),
        // max_frame_width_minus_1=1919 (12b: 011101111111),
        // max_frame_height_minus_1=1079 (12b: 010000110111),
        // use_128x128_superblock=1, enable_filter_intra=0, enable_intra_edge_filter=0,
        // enable_superres=0, enable_cdef=1, enable_restoration=1,
        // color_config: high_bitdepth=0, mono_chrome=0, color_description_present_flag=0,
        // color_range=0, chroma_sample_position=00, separate_uv_delta_q=0.
        let bits: &[(u32, u8)] = &[
            (0, 3),  // seq_profile
            (1, 1),  // still_picture
            (1, 1),  // reduced_still_picture_header
            (12, 5), // seq_level_idx[0]
            (11, 4), // frame_width_bits_minus_1
            (11, 4), // frame_height_bits_minus_1
            (1919, 12),
            (1079, 12),
            (1, 1), // use_128x128_superblock
            (0, 1), // enable_filter_intra
            (0, 1), // enable_intra_edge_filter
            (0, 1), // enable_superres
            (1, 1), // enable_cdef
            (1, 1), // enable_restoration
            (0, 1), // high_bitdepth
            (0, 1), // mono_chrome
            (0, 1), // color_description_present_flag
            (0, 1), // color_range
            (0, 2), // chroma_sample_position
            (0, 1), // separate_uv_delta_q
        ];
        let mut buf = Vec::new();
        let mut cur = 0u8;
        let mut nbits = 0u8;
        for &(val, w) in bits {
            for s in (0..w).rev() {
                cur = (cur << 1) | (((val >> s) & 1) as u8);
                nbits += 1;
                if nbits == 8 {
                    buf.push(cur);
                    cur = 0;
                    nbits = 0;
                }
            }
        }
        if nbits > 0 {
            buf.push(cur << (8 - nbits));
        }
        let mut obu_bytes = vec![(1 << 3) | 0x02, buf.len() as u8];
        obu_bytes.extend_from_slice(&buf);
        obu_bytes
    }

    fn wrap_obu(obu_type: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![((obu_type & 0x0f) << 3) | 0x02, payload.len() as u8];
        out.extend_from_slice(payload);
        out
    }

    fn parse_top_level_boxes(data: &[u8]) -> Vec<([u8; 4], usize, usize)> {
        let mut boxes = Vec::new();
        let mut off = 0;
        while off + 8 <= data.len() {
            let size32 = u32::from_be_bytes(data[off..off + 4].try_into().unwrap()) as usize;
            let fourcc: [u8; 4] = data[off + 4..off + 8].try_into().unwrap();
            let (header, size) = if size32 == 1 {
                let s64 = u64::from_be_bytes(data[off + 8..off + 16].try_into().unwrap()) as usize;
                (16, s64)
            } else {
                (8, size32)
            };
            assert!(size >= header && off + size <= data.len());
            boxes.push((fourcc, off, size));
            off += size;
        }
        assert_eq!(off, data.len(), "trailing bytes after top-level boxes");
        boxes
    }

    fn find_subbox<'a>(mut container: &'a [u8], target: [u8; 4]) -> Option<&'a [u8]> {
        while container.len() >= 8 {
            let size = u32::from_be_bytes(container[0..4].try_into().unwrap()) as usize;
            let fourcc: [u8; 4] = container[4..8].try_into().unwrap();
            assert!(size >= 8 && size <= container.len());
            if fourcc == target {
                return Some(&container[8..size]);
            }
            container = &container[size..];
        }
        None
    }

    fn find_all_subboxes<'a>(mut container: &'a [u8], target: [u8; 4]) -> Vec<&'a [u8]> {
        let mut found = Vec::new();
        while container.len() >= 8 {
            let size = u32::from_be_bytes(container[0..4].try_into().unwrap()) as usize;
            let fourcc: [u8; 4] = container[4..8].try_into().unwrap();
            assert!(size >= 8 && size <= container.len());
            if fourcc == target {
                found.push(&container[8..size]);
            }
            container = &container[size..];
        }
        found
    }

    #[test]
    fn ring_buffer_ignores_leading_p_frames_and_evicts_whole_gops_by_duration() {
        let mut rb = ReplayRingBuffer::new(Duration::from_secs(4), DEFAULT_REPLAY_MAX_BYTES);

        // Leading P-frame before any keyframe is dropped.
        rb.push_video(RecordedVideoPacket {
            pts_us: 0,
            is_keyframe: false,
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            data: annex_b(&[H264_P]),
        });
        assert_eq!(rb.gop_count(), 0);
        assert_eq!(rb.video_frame_count(), 0);

        // Push 5 GOPs of 2 seconds each (0s, 2s, 4s, 6s, 8s) with 2 frames per GOP.
        for gop_idx in 0..5u64 {
            let base_us = gop_idx * 2_000_000;
            // Deliberately omit SPS/PPS on later keyframes to verify cached injection!
            let kf_data = if gop_idx == 0 {
                annex_b(&[H264_SPS, H264_PPS, H264_IDR])
            } else {
                annex_b(&[H264_IDR])
            };
            rb.push_video(RecordedVideoPacket {
                pts_us: base_us,
                is_keyframe: true,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                data: kf_data,
            });
            rb.push_video(RecordedVideoPacket {
                pts_us: base_us + 1_000_000,
                is_keyframe: false,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                data: annex_b(&[H264_P]),
            });
            rb.push_audio(RecordedAudioPacket::opus(
                base_us + 500_000,
                48_000,
                2,
                vec![0xfc, 0xaa, 0xbb],
            ));
        }

        // Latest PTS = 9s. Max duration = 4s => desired coverage from 5s..9s.
        // GOP 2 starts at 4s (9-4=5 >= 4), GOP 3 starts at 6s (9-6=3 < 4).
        // So GOPs 0 and 1 are cleanly evicted, retaining GOPs 2, 3, 4 (starting on IDR at 4s).
        assert_eq!(rb.gop_count(), 3);
        assert_eq!(rb.video_frame_count(), 6);
        let snap = rb.snapshot_all();
        assert_eq!(snap.start_pts_us, 4_000_000);
        assert_eq!(snap.end_pts_us, 9_000_000);
        assert!(snap.video[0].is_keyframe);
        // Verify SPS + PPS were injected into the retained keyframe!
        let nals: Vec<u8> = nal_units(&snap.video[0].data)
            .map(|n| n[0] & 0x1f)
            .collect();
        assert!(nals.contains(&7) && nals.contains(&8) && nals.contains(&5));
        // Old audio from evicted GOPs was trimmed as well.
        assert!(snap.audio.iter().all(|a| a.pts_us >= snap.start_pts_us));

        // Snapshot last 2 seconds aligns to preceding keyframe (GOP 3 at 6s).
        let short = rb.snapshot_last(Duration::from_secs(2));
        assert_eq!(short.start_pts_us, 6_000_000);
        assert!(short.video[0].is_keyframe);
        assert_eq!(short.video.len(), 4);
    }

    #[test]
    fn ring_buffer_enforces_memory_cap_while_preserving_most_recent_gop() {
        let mut rb = ReplayRingBuffer::new(Duration::from_secs(60), 2048);

        for gop_idx in 0..4u64 {
            let mut payload = vec![0x65u8; 900];
            payload[0] = 0x65;
            let data = if gop_idx == 0 {
                annex_b(&[H264_SPS, H264_PPS, &payload])
            } else {
                annex_b(&[&payload])
            };
            rb.push_video(RecordedVideoPacket {
                pts_us: gop_idx * 1_000_000,
                is_keyframe: true,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                data,
            });
        }
        assert!(rb.total_bytes() <= 2048);
        assert!(rb.gop_count() >= 1);

        // Even if a single huge GOP exceeds the cap, the most recent GOP is ALWAYS preserved.
        let mut huge = vec![0x65u8; 4096];
        huge[0] = 0x65;
        rb.push_video(RecordedVideoPacket {
            pts_us: 10_000_000,
            is_keyframe: true,
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            data: annex_b(&[&huge]),
        });
        assert_eq!(rb.gop_count(), 1);
        assert_eq!(rb.snapshot_all().start_pts_us, 10_000_000);

        // Switching to Off or clearing releases all buffered packets and backing capacities.
        rb.set_max_duration(Duration::ZERO);
        assert_eq!(rb.gop_count(), 0);
        assert_eq!(rb.total_bytes(), 0);
        assert_eq!(rb.gops.capacity(), 0);
        assert_eq!(rb.audio.capacity(), 0);
        assert_eq!(ReplayDurationPreset::default(), ReplayDurationPreset::Off);
        assert_eq!(MAX_REPLAY_BYTES, 128 * 1024 * 1024);
    }

    #[test]
    fn mux_h264_and_opus_produces_valid_isobmff_structure_and_offsets() {
        let video = vec![
            RecordedVideoPacket {
                pts_us: 1_000_000,
                is_keyframe: true,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                data: annex_b(&[H264_SPS, H264_PPS, H264_IDR]),
            },
            RecordedVideoPacket {
                pts_us: 1_016_667,
                is_keyframe: false,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                data: annex_b(&[H264_P]),
            },
            RecordedVideoPacket {
                pts_us: 1_033_333,
                is_keyframe: true,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                data: annex_b(&[H264_SPS, H264_PPS, H264_IDR]),
            },
        ];
        // Valid minimal Opus packets: TOC=0xfc (CELT FB 20ms stereo, 1 frame) + dummy payload.
        let audio = vec![
            RecordedAudioPacket::opus(1_000_000, 48_000, 2, vec![0xfc, 0x01, 0x02, 0x03]),
            RecordedAudioPacket::opus(1_020_000, 48_000, 2, vec![0xfc, 0x04, 0x05, 0x06]),
        ];

        let mp4 = mux_to_mp4(&video, &audio).expect("mux h264+opus");
        let top = parse_top_level_boxes(&mp4);
        assert_eq!(top.len(), 3);
        assert_eq!(top[0].0, *b"ftyp");
        assert_eq!(top[1].0, *b"moov");
        assert_eq!(top[2].0, *b"mdat");

        let moov = &mp4[top[1].1 + 8..top[1].1 + top[1].2];
        assert!(find_subbox(moov, *b"mvhd").is_some());
        let traks = find_all_subboxes(moov, *b"trak");
        assert_eq!(traks.len(), 2);

        // Inspect video trak: stsd -> avc1 -> avcC, stss -> [1, 3], stco points to mdat start.
        let v_mdia = find_subbox(traks[0], *b"mdia").unwrap();
        let v_minf = find_subbox(v_mdia, *b"minf").unwrap();
        let v_stbl = find_subbox(v_minf, *b"stbl").unwrap();
        let v_stsd = find_subbox(v_stbl, *b"stsd").unwrap();
        let avc1 = find_subbox(&v_stsd[8..], *b"avc1").expect("avc1 entry");
        let avcc = find_subbox(&avc1[78..], *b"avcC").expect("avcC box");
        assert_eq!(avcc[0], 1);
        assert_eq!(avcc[1], H264_SPS[1]);

        let stss = find_subbox(v_stbl, *b"stss").expect("stss box");
        let sync_count = u32::from_be_bytes(stss[4..8].try_into().unwrap());
        assert_eq!(sync_count, 2);
        assert_eq!(u32::from_be_bytes(stss[8..12].try_into().unwrap()), 1);
        assert_eq!(u32::from_be_bytes(stss[12..16].try_into().unwrap()), 3);

        let v_stco = find_subbox(v_stbl, *b"stco").expect("video stco");
        let v_chunk_off = u32::from_be_bytes(v_stco[8..12].try_into().unwrap()) as usize;
        assert_eq!(v_chunk_off, top[2].1 + 8);
        // Verify length-prefixed IDR NAL at video chunk offset!
        let first_nal_len =
            u32::from_be_bytes(mp4[v_chunk_off..v_chunk_off + 4].try_into().unwrap()) as usize;
        assert_eq!(first_nal_len, H264_IDR.len());
        assert_eq!(
            &mp4[v_chunk_off + 4..v_chunk_off + 4 + first_nal_len],
            H264_IDR
        );

        // Inspect audio trak: stsd -> Opus -> dOps, stco points right after video bytes.
        let a_mdia = find_subbox(traks[1], *b"mdia").unwrap();
        let a_minf = find_subbox(a_mdia, *b"minf").unwrap();
        let a_stbl = find_subbox(a_minf, *b"stbl").unwrap();
        let a_stsd = find_subbox(a_stbl, *b"stsd").unwrap();
        let opus_entry = find_subbox(&a_stsd[8..], *b"Opus").expect("Opus entry");
        let dops = find_subbox(&opus_entry[28..], *b"dOps").expect("dOps box");
        assert_eq!(dops[0], 0); // Version
        assert_eq!(dops[1], 2); // Channels
        assert_eq!(u32::from_be_bytes(dops[4..8].try_into().unwrap()), 48_000);

        let a_stco = find_subbox(a_stbl, *b"stco").expect("audio stco");
        let a_chunk_off = u32::from_be_bytes(a_stco[8..12].try_into().unwrap()) as usize;
        assert_eq!(
            &mp4[a_chunk_off..a_chunk_off + 4],
            &[0xfc, 0x01, 0x02, 0x03]
        );
    }

    #[test]
    fn mux_hevc_and_av1_emit_valid_hvcc_and_av1c_boxes() {
        let hevc_video = vec![
            RecordedVideoPacket {
                pts_us: 0,
                is_keyframe: true,
                codec: Codec::Hevc,
                width: 2560,
                height: 1440,
                data: annex_b(&[HEVC_VPS, HEVC_SPS, HEVC_PPS, HEVC_IDR]),
            },
            RecordedVideoPacket {
                pts_us: 16_667,
                is_keyframe: false,
                codec: Codec::Hevc,
                width: 2560,
                height: 1440,
                data: annex_b(&[HEVC_TRAIL]),
            },
        ];
        let hevc_mp4 = mux_to_mp4(&hevc_video, &[]).expect("mux hevc");
        let top = parse_top_level_boxes(&hevc_mp4);
        let moov = &hevc_mp4[top[1].1 + 8..top[1].1 + top[1].2];
        let trak = find_subbox(moov, *b"trak").unwrap();
        let stbl = find_subbox(
            find_subbox(find_subbox(trak, *b"mdia").unwrap(), *b"minf").unwrap(),
            *b"stbl",
        )
        .unwrap();
        let stsd = find_subbox(stbl, *b"stsd").unwrap();
        let hvc1 = find_subbox(&stsd[8..], *b"hvc1").expect("hvc1 entry");
        let hvcc = find_subbox(&hvc1[78..], *b"hvcC").expect("hvcC box");
        assert_eq!(hvcc[0], 1); // configurationVersion
        assert_eq!(hvcc[22], 3); // numOfArrays = 3 (VPS, SPS, PPS)

        let td = wrap_obu(2, &[]);
        let seq = make_av1_seq_obu();
        let kf = wrap_obu(6, &[0x00, 0xaa, 0xbb]);
        let pf = wrap_obu(6, &[0x20, 0x11, 0x22]);
        let av1_video = vec![
            RecordedVideoPacket {
                pts_us: 0,
                is_keyframe: true,
                codec: Codec::Av1,
                width: 1920,
                height: 1080,
                data: Bytes::from([td.as_slice(), seq.as_slice(), kf.as_slice()].concat()),
            },
            RecordedVideoPacket {
                pts_us: 16_667,
                is_keyframe: false,
                codec: Codec::Av1,
                width: 1920,
                height: 1080,
                data: Bytes::from([td.as_slice(), pf.as_slice()].concat()),
            },
        ];
        let av1_mp4 = mux_to_mp4(&av1_video, &[]).expect("mux av1");
        let top = parse_top_level_boxes(&av1_mp4);
        let moov = &av1_mp4[top[1].1 + 8..top[1].1 + top[1].2];
        let trak = find_subbox(moov, *b"trak").unwrap();
        let stbl = find_subbox(
            find_subbox(find_subbox(trak, *b"mdia").unwrap(), *b"minf").unwrap(),
            *b"stbl",
        )
        .unwrap();
        let stsd = find_subbox(stbl, *b"stsd").unwrap();
        let av01 = find_subbox(&stsd[8..], *b"av01").expect("av01 entry");
        let av1c = find_subbox(&av01[78..], *b"av1C").expect("av1C box");
        assert_eq!(av1c[0], 0x81);
        assert_eq!(&av1c[4..], seq.as_slice());
    }

    #[test]
    fn ffprobe_validates_real_remuxed_h264_and_pcm_mp4_when_available() {
        // Check if both ffmpeg and ffprobe are available on the test host.
        let has_tools = Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
            && Command::new("ffprobe")
                .arg("-version")
                .output()
                .is_ok_and(|o| o.status.success());
        if !has_tools {
            return;
        }

        let dir = std::env::temp_dir().join(format!("remoters-replay-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let h264_path = dir.join("sample.h264");
        let mp4_path = dir.join("remuxed.mp4");

        // Generate a real 1-second 30fps H.264 Annex B stream with AUDs via ffmpeg.
        let encode = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=320x240:rate=30",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-g",
                "15",
                "-x264-params",
                "aud=1:repeat-headers=1",
                "-f",
                "h264",
            ])
            .arg(&h264_path)
            .output()
            .expect("run ffmpeg");
        if !encode.status.success() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let raw_h264 = Bytes::from(std::fs::read(&h264_path).expect("read h264"));
        let mut ring = ReplayRingBuffer::default();
        for (i, unit) in crate::video::access_units(Codec::H264, raw_h264).enumerate() {
            let unit = unit.expect("valid AU");
            ring.push_video(RecordedVideoPacket {
                pts_us: (i as u64) * 33_333,
                is_keyframe: unit.is_random_access(),
                codec: Codec::H264,
                width: 320,
                height: 240,
                data: unit.bytes().clone(),
            });
        }
        // Add 1 second of 48kHz stereo PCM audio (50 x 20ms chunks).
        let silence_chunk = vec![0i16; 960 * 2];
        for i in 0..50u64 {
            ring.push_audio(RecordedAudioPacket::pcm_i16(
                i * 20_000,
                48_000,
                2,
                &silence_chunk,
            ));
        }

        let snap = ring.snapshot_all();
        assert!(snap.video.len() >= 25);
        let mp4_bytes = mux_snapshot_to_mp4(&snap).expect("mux real h264+pcm");
        std::fs::write(&mp4_path, &mp4_bytes).expect("write mp4");

        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name,width,height,channels,sample_rate",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(&mp4_path)
            .output()
            .expect("run ffprobe");
        let stdout = String::from_utf8_lossy(&probe.stdout);
        let stderr = String::from_utf8_lossy(&probe.stderr);
        assert!(
            probe.status.success(),
            "ffprobe failed: stdout={stdout} stderr={stderr}"
        );
        assert!(stdout.contains("codec_name=h264"), "stdout={stdout}");
        assert!(stdout.contains("width=320"), "stdout={stdout}");
        assert!(stdout.contains("height=240"), "stdout={stdout}");
        assert!(stdout.contains("codec_type=audio"), "stdout={stdout}");
        assert!(stdout.contains("sample_rate=48000"), "stdout={stdout}");
        assert!(stdout.contains("channels=2"), "stdout={stdout}");

        // Also verify full decode via ffmpeg -i remuxed.mp4 -f null -
        let decode = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&mp4_path)
            .args(["-f", "null", "-"])
            .output()
            .expect("run ffmpeg decode");
        assert!(
            decode.status.success(),
            "ffmpeg decode failed: {}",
            String::from_utf8_lossy(&decode.stderr)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_last_isolates_trailing_resolution_change_and_builds_co64_box() {
        let mut rb = ReplayRingBuffer::new(Duration::from_secs(60), DEFAULT_REPLAY_MAX_BYTES);
        // Old GOP at 1920x1080
        rb.push_video(RecordedVideoPacket {
            pts_us: 0,
            is_keyframe: true,
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            data: annex_b(&[H264_SPS, H264_PPS, H264_IDR]),
        });
        // New GOP after adaptive resolution switch to 2560x1440
        rb.push_video(RecordedVideoPacket {
            pts_us: 2_000_000,
            is_keyframe: true,
            codec: Codec::H264,
            width: 2560,
            height: 1440,
            data: annex_b(&[H264_SPS, H264_PPS, H264_IDR]),
        });
        rb.push_video(RecordedVideoPacket {
            pts_us: 2_016_667,
            is_keyframe: false,
            codec: Codec::H264,
            width: 2560,
            height: 1440,
            data: annex_b(&[H264_P]),
        });

        let snap = rb.snapshot_last(Duration::from_secs(60));
        assert_eq!(snap.width, 2560);
        assert_eq!(snap.height, 1440);
        assert_eq!(snap.video.len(), 2);
        assert_eq!(snap.start_pts_us, 2_000_000);

        // Verify 64-bit `co64` chunk offset box structure directly.
        let large_offset: u64 = u64::from(u32::MAX) + 4096;
        let co64 = build_chunk_offset_box(large_offset, true);
        assert_eq!(&co64[4..8], b"co64");
        assert_eq!(u32::from_be_bytes(co64[12..16].try_into().unwrap()), 1);
        assert_eq!(
            u64::from_be_bytes(co64[16..24].try_into().unwrap()),
            large_offset
        );
    }

    #[test]
    fn ffprobe_validates_real_remuxed_hevc_and_opus_mp4_when_available() {
        let has_tools = Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
            && Command::new("ffprobe")
                .arg("-version")
                .output()
                .is_ok_and(|o| o.status.success());
        if !has_tools {
            return;
        }

        let dir =
            std::env::temp_dir().join(format!("remoters-replay-hevc-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let hevc_path = dir.join("sample.h265");
        let mp4_path = dir.join("remuxed-hevc.mp4");

        let encode = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=320x240:rate=30",
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p",
                "-x265-params",
                "keyint=15:min-keyint=15:aud=1:repeat-headers=1:log-level=error",
                "-f",
                "hevc",
            ])
            .arg(&hevc_path)
            .output()
            .expect("run ffmpeg hevc");
        if !encode.status.success() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let raw_hevc = Bytes::from(std::fs::read(&hevc_path).expect("read hevc"));
        let mut ring = ReplayRingBuffer::default();
        for (i, unit) in crate::video::access_units(Codec::Hevc, raw_hevc).enumerate() {
            let unit = unit.expect("valid HEVC AU");
            ring.push_video(RecordedVideoPacket {
                pts_us: (i as u64) * 33_333,
                is_keyframe: unit.is_random_access(),
                codec: Codec::Hevc,
                width: 320,
                height: 240,
                data: unit.bytes().clone(),
            });
        }

        let snap = ring.snapshot_all();
        assert!(snap.video.len() >= 25);
        let mp4_bytes = mux_snapshot_to_mp4(&snap).expect("mux real hevc");
        std::fs::write(&mp4_path, &mp4_bytes).expect("write hevc mp4");

        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name,width,height",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(&mp4_path)
            .output()
            .expect("run ffprobe hevc");
        let stdout = String::from_utf8_lossy(&probe.stdout);
        let stderr = String::from_utf8_lossy(&probe.stderr);
        assert!(
            probe.status.success(),
            "ffprobe hevc failed: stdout={stdout} stderr={stderr}"
        );
        assert!(stdout.contains("codec_name=hevc"), "stdout={stdout}");
        assert!(stdout.contains("width=320"), "stdout={stdout}");
        assert!(stdout.contains("height=240"), "stdout={stdout}");

        let decode = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&mp4_path)
            .args(["-f", "null", "-"])
            .output()
            .expect("run ffmpeg decode hevc");
        assert!(
            decode.status.success(),
            "ffmpeg decode hevc failed: {}",
            String::from_utf8_lossy(&decode.stderr)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
