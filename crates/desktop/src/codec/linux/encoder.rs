//! Linux host `Encoder` facade, FFmpeg `EncoderProcess`, and `ActiveEncoder`
//! dispatcher (preferring direct NVENC with transparent FFmpeg fallback).

use std::{
    cell::RefCell,
    collections::VecDeque,
    io::{Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use remoters_core::video::{AccessUnit, AnnexBReader, Codec, Format};
use tokio::sync::mpsc;

use super::{
    capture::{capture_loop, wayland_capture_loop},
    ffmpeg_args::{
        EncoderArgsConfig, LinuxVideoBackend, build_encoder_args_with_input, probe_nvenc_codec,
    },
    ivf::IvfReader,
    nvenc,
    nvenc_ffi::RfiOutcome,
};

const NO_RFI_REQUEST: u64 = u64::MAX;

pub(super) struct RfiSharedState {
    last_good_seq: Arc<AtomicU64>,
    supports_rfi: Arc<AtomicBool>,
}

thread_local! {
    static WORKER_RFI_STATE: RefCell<Option<Arc<RfiSharedState>>> = const { RefCell::new(None) };
}

struct WorkerRfiGuard;

impl WorkerRfiGuard {
    fn install(state: Arc<RfiSharedState>) -> Self {
        WORKER_RFI_STATE.with(|slot| {
            *slot.borrow_mut() = Some(state);
        });
        Self
    }
}

impl Drop for WorkerRfiGuard {
    fn drop(&mut self) {
        WORKER_RFI_STATE.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

fn current_worker_rfi_state() -> Option<Arc<RfiSharedState>> {
    WORKER_RFI_STATE.with(|slot| slot.borrow().clone())
}

#[derive(Clone)]
pub struct KeyframeTrigger {
    request: Arc<AtomicBool>,
    rfi_last_good_seq: Arc<AtomicU64>,
}

impl KeyframeTrigger {
    pub fn request(&self) {
        self.request.store(true, Ordering::Release);
    }

    /// Requests NVENC Reference Frame Invalidation (RFI) after `last_good_seq`,
    /// coalescing concurrent requests conservatively to the earliest sequence.
    #[allow(dead_code)]
    pub fn request_rfi(&self, last_good_seq: u64) {
        if last_good_seq == NO_RFI_REQUEST {
            self.request();
            return;
        }
        self.rfi_last_good_seq
            .fetch_min(last_good_seq, Ordering::AcqRel);
    }
}

/// Thread-safe handle for requesting NVENC Reference Frame Invalidation (RFI)
/// from transport recovery logic.
#[derive(Clone)]
pub struct RfiTrigger {
    request: Arc<AtomicBool>,
    rfi_last_good_seq: Arc<AtomicU64>,
}

impl RfiTrigger {
    pub fn request_rfi(&self, last_good_seq: u64) {
        if last_good_seq == NO_RFI_REQUEST {
            self.request.store(true, Ordering::Release);
            return;
        }
        self.rfi_last_good_seq
            .fetch_min(last_good_seq, Ordering::AcqRel);
    }
}

pub struct Encoder {
    request: Arc<AtomicBool>,
    rfi_last_good_seq: Arc<AtomicU64>,
    supports_rfi: Arc<AtomicBool>,
    bitrate_override: Arc<AtomicU32>,
    embed_cursor: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    pub units: mpsc::Receiver<Result<AccessUnit>>,
    worker: Option<JoinHandle<()>>,
}

impl Encoder {
    #[allow(dead_code)]
    pub fn start(format: Format, monitor: &xcap::Monitor) -> Result<Self> {
        Self::start_with_bitrate(format, monitor, None)
    }

    #[allow(dead_code)]
    pub fn start_with_bitrate(
        format: Format,
        monitor: &xcap::Monitor,
        bitrate_mbps: Option<u16>,
    ) -> Result<Self> {
        ensure!(
            matches!(format.codec, Codec::H264 | Codec::Hevc | Codec::Av1),
            "The Linux desktop encoder requires H.264, HEVC, or AV1."
        );
        let monitor_id = monitor.id()?;
        let request = Arc::new(AtomicBool::new(false));
        let rfi_last_good_seq = Arc::new(AtomicU64::new(NO_RFI_REQUEST));
        let supports_rfi = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let bitrate_override = Arc::new(AtomicU32::new(crate::codec::encode_bitrate_override(
            bitrate_mbps,
        )));
        let embed_cursor = Arc::new(AtomicBool::new(false));
        let worker_request = request.clone();
        let worker_stop = stop.clone();
        let worker_bitrate = bitrate_override.clone();
        let worker_rfi_state = Arc::new(RfiSharedState {
            last_good_seq: rfi_last_good_seq.clone(),
            supports_rfi: supports_rfi.clone(),
        });
        let (output, units) = mpsc::channel(8);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("linux-screen-encoder".into())
            .spawn(move || {
                let _rfi_guard = WorkerRfiGuard::install(worker_rfi_state);
                let mut ready = Some(ready_tx);
                if let Err(error) = capture_loop(
                    format,
                    monitor_id,
                    bitrate_mbps,
                    &worker_bitrate,
                    &worker_request,
                    &worker_stop,
                    &output,
                    &mut ready,
                ) {
                    if let Some(ready_tx) = ready.take() {
                        let _ = ready_tx.send(Err(error));
                    } else {
                        let _ = output.blocking_send(Err(error));
                    }
                }
            })?;
        ready_rx
            .recv()
            .map_err(|_| anyhow!("Linux encoder initialization stopped."))??;
        Ok(Self {
            request,
            rfi_last_good_seq,
            supports_rfi,
            bitrate_override,
            embed_cursor,
            stop,
            units,
            worker: Some(worker),
        })
    }

    pub fn start_wayland(
        format: Format,
        portal: Arc<crate::platform::wayland_portal::WaylandPortalSession>,
        bitrate_mbps: Option<u16>,
    ) -> Result<Self> {
        ensure!(
            matches!(format.codec, Codec::H264 | Codec::Hevc | Codec::Av1),
            "The Linux desktop encoder requires H.264, HEVC, or AV1."
        );
        let request = Arc::new(AtomicBool::new(false));
        let rfi_last_good_seq = Arc::new(AtomicU64::new(NO_RFI_REQUEST));
        let supports_rfi = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let bitrate_override = Arc::new(AtomicU32::new(crate::codec::encode_bitrate_override(
            bitrate_mbps,
        )));
        let embed_cursor = Arc::new(AtomicBool::new(false));
        let worker_request = request.clone();
        let worker_stop = stop.clone();
        let worker_bitrate = bitrate_override.clone();
        let worker_embed_cursor = embed_cursor.clone();
        let worker_rfi_state = Arc::new(RfiSharedState {
            last_good_seq: rfi_last_good_seq.clone(),
            supports_rfi: supports_rfi.clone(),
        });
        let (output, units) = mpsc::channel(8);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("linux-wayland-encoder".into())
            .spawn(move || {
                let _rfi_guard = WorkerRfiGuard::install(worker_rfi_state);
                let mut ready = Some(ready_tx);
                if let Err(error) = wayland_capture_loop(
                    format,
                    portal,
                    bitrate_mbps,
                    &worker_bitrate,
                    &worker_embed_cursor,
                    &worker_request,
                    &worker_stop,
                    &output,
                    &mut ready,
                ) {
                    if let Some(ready_tx) = ready.take() {
                        let _ = ready_tx.send(Err(error));
                    } else {
                        let _ = output.blocking_send(Err(error));
                    }
                }
            })?;
        ready_rx
            .recv()
            .map_err(|_| anyhow!("Linux Wayland encoder initialization stopped."))??;
        Ok(Self {
            request,
            rfi_last_good_seq,
            supports_rfi,
            bitrate_override,
            embed_cursor,
            stop,
            units,
            worker: Some(worker),
        })
    }

    pub fn keyframe_trigger(&self) -> KeyframeTrigger {
        KeyframeTrigger {
            request: self.request.clone(),
            rfi_last_good_seq: self.rfi_last_good_seq.clone(),
        }
    }

    pub fn rfi_trigger(&self) -> RfiTrigger {
        RfiTrigger {
            request: self.request.clone(),
            rfi_last_good_seq: self.rfi_last_good_seq.clone(),
        }
    }

    pub fn supports_rfi(&self) -> bool {
        self.supports_rfi.load(Ordering::Acquire)
    }

    pub fn bitrate_control(&self) -> crate::codec::BitrateControl {
        crate::codec::BitrateControl::from_raw(self.bitrate_override.clone())
    }

    pub fn cursor_control(&self) -> crate::codec::CursorControl {
        crate::codec::CursorControl::from_raw(self.embed_cursor.clone())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.units.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) struct EncoderProcess {
    pub(super) child: Child,
    stdin: Option<ChildStdin>,
    reader: Option<JoinHandle<()>>,
    pub(super) input_width: u32,
    pub(super) input_height: u32,
    input_pix_fmt: &'static str,
    pub(super) bitrate_bps: u32,
    timestamps: Option<Arc<Mutex<VecDeque<Instant>>>>,
    pub(super) packets_seen: Arc<AtomicU64>,
}

impl EncoderProcess {
    pub(super) fn start(
        config: &EncoderArgsConfig,
        output: mpsc::Sender<Result<AccessUnit>>,
        started_at: Instant,
        sequence_base: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
    ) -> Result<Self> {
        Self::start_with_input(config, None, true, output, started_at, sequence_base, stop)
    }

    pub(super) fn start_x11grab(
        config: &EncoderArgsConfig,
        display_input: &str,
        output: mpsc::Sender<Result<AccessUnit>>,
        started_at: Instant,
        sequence_base: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
    ) -> Result<Self> {
        Self::start_with_input(
            config,
            Some(display_input),
            false,
            output,
            started_at,
            sequence_base,
            stop,
        )
    }

    fn start_with_input(
        config: &EncoderArgsConfig,
        x11grab_input: Option<&str>,
        track_timestamps: bool,
        output: mpsc::Sender<Result<AccessUnit>>,
        started_at: Instant,
        sequence_base: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
    ) -> Result<Self> {
        let args = build_encoder_args_with_input(config, x11grab_input);
        let mut cmd = Command::new("ffmpeg");
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if x11grab_input.is_some() {
            cmd.stdin(Stdio::null());
        } else {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                anyhow!("ffmpeg is required for desktop video encoding on Linux.")
            } else {
                anyhow!("Failed to start ffmpeg for desktop video encoding: {err}")
            }
        })?;
        let stdin = if x11grab_input.is_some() {
            None
        } else {
            Some(
                child
                    .stdin
                    .take()
                    .context("Missing ffmpeg encoder stdin.")?,
            )
        };
        let stdout = child
            .stdout
            .take()
            .context("Missing ffmpeg encoder stdout.")?;
        let stderr = child.stderr.take();
        let codec = config.codec;
        let timestamps =
            track_timestamps.then(|| Arc::new(Mutex::new(VecDeque::<Instant>::with_capacity(8))));
        let reader_timestamps = timestamps.clone();
        let packets_seen = Arc::new(AtomicU64::new(0));
        let reader_packets = packets_seen.clone();

        let reader = thread::Builder::new()
            .name("linux-ffmpeg-encode".into())
            .spawn(move || {
                enum PacketReader<R> {
                    AnnexB(AnnexBReader<R>),
                    Ivf(IvfReader<R>),
                }
                impl<R: Read> PacketReader<R> {
                    fn next_unit(&mut self) -> Result<Option<AccessUnit>> {
                        match self {
                            Self::AnnexB(r) => r.next_unit(),
                            Self::Ivf(r) => r.next_unit(),
                        }
                    }
                }
                let mut reader = if codec == Codec::Av1 {
                    PacketReader::Ivf(IvfReader::new(stdout))
                } else {
                    PacketReader::AnnexB(AnnexBReader::new(stdout, codec))
                };
                let mut stats = crate::metrics::EncodeStats::new();
                let mut previous_time: Option<u64> = None;
                loop {
                    if stop.load(Ordering::Acquire) || output.is_closed() {
                        break;
                    }
                    match reader.next_unit() {
                        Ok(Some(mut unit)) => {
                            reader_packets.fetch_add(1, Ordering::Release);
                            let seq = sequence_base.fetch_add(1, Ordering::Relaxed);
                            unit.sequence = seq;
                            let elapsed_us = started_at.elapsed().as_micros();
                            let ticks = u64::try_from(elapsed_us * 90 / 1000).unwrap_or(u64::MAX);
                            let timestamp = previous_time.map_or(ticks, |last| ticks.max(last + 1));
                            previous_time = Some(timestamp);
                            let encode_us = reader_timestamps
                                .as_ref()
                                .and_then(|queue| queue.lock().unwrap().pop_front())
                                .map_or(0, |captured_at| captured_at.elapsed().as_micros() as u64);
                            let unit = unit
                                .with_rtp_timestamp(timestamp)
                                .with_host_latency_us(encode_us.min(u64::from(u32::MAX)) as u32);
                            match output.try_send(Ok(unit)) {
                                Ok(()) => {
                                    stats.record(encode_us, false);
                                }
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    stats.record(encode_us, true);
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                        Ok(None) => {
                            if let Some(mut err_pipe) = stderr {
                                let mut msg = String::new();
                                let _ = err_pipe.read_to_string(&mut msg);
                                let trimmed = msg.trim();
                                if !trimmed.is_empty() && !stop.load(Ordering::Acquire) {
                                    let _ = output.blocking_send(Err(anyhow!(
                                        "ffmpeg encoder exited: {trimmed}"
                                    )));
                                }
                            }
                            break;
                        }
                        Err(err) => {
                            if !stop.load(Ordering::Acquire) {
                                let _ = output.blocking_send(Err(err));
                            }
                            break;
                        }
                    }
                }
            })?;

        Ok(Self {
            child,
            stdin,
            reader: Some(reader),
            input_width: config.input_width,
            input_height: config.input_height,
            input_pix_fmt: config.input_pix_fmt,
            bitrate_bps: config.bitrate_bps,
            timestamps,
            packets_seen,
        })
    }

    fn write_frame_at(&mut self, pixels: &[u8], captured_at: Instant) -> Result<()> {
        if let Some(queue) = &self.timestamps {
            let mut guard = queue.lock().unwrap();
            if guard.len() >= 16 {
                guard.pop_front();
            }
            guard.push_back(captured_at);
        }
        let stdin = self
            .stdin
            .as_mut()
            .context("ffmpeg encoder input pipe closed.")?;
        stdin
            .write_all(pixels)
            .and_then(|()| stdin.flush())
            .map_err(|err| anyhow!("Failed to write raw frame to ffmpeg encoder: {err}"))
    }

    pub(super) fn shutdown(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(200);
        while let Ok(None) = self.child.try_wait() {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

pub(super) enum ActiveEncoder {
    Direct {
        nvenc: nvenc::DirectNvencEncoder,
        output: mpsc::Sender<Result<AccessUnit>>,
        started_at: Instant,
        sequence_base: Arc<AtomicU64>,
        previous_time: Option<u64>,
        stats: crate::metrics::EncodeStats,
        rfi_state: Option<Arc<RfiSharedState>>,
        rfi_recovery_frames: u64,
    },
    Ffmpeg(EncoderProcess),
}

impl ActiveEncoder {
    pub(super) fn start(
        config: &EncoderArgsConfig,
        output: mpsc::Sender<Result<AccessUnit>>,
        started_at: Instant,
        sequence_base: Arc<AtomicU64>,
        child_stop: Arc<AtomicBool>,
    ) -> Result<(Self, LinuxVideoBackend)> {
        let rfi_state = current_worker_rfi_state();
        let mut backend = config.backend;
        let can_direct = backend == LinuxVideoBackend::NvencDirect
            && !config.hdr
            && config.input_width == u32::from(config.output_width)
            && config.input_height == u32::from(config.output_height);
        if can_direct {
            match nvenc::DirectNvencEncoder::new(
                config.codec,
                config.input_width,
                config.input_height,
                config.fps,
                config.bitrate_bps,
                config.input_pix_fmt,
            ) {
                Ok(nvenc) => {
                    if let Some(state) = &rfi_state {
                        state
                            .supports_rfi
                            .store(nvenc.supports_rfi(), Ordering::Release);
                    }
                    return Ok((
                        Self::Direct {
                            nvenc,
                            output,
                            started_at,
                            sequence_base,
                            previous_time: None,
                            stats: crate::metrics::EncodeStats::new(),
                            rfi_state,
                            rfi_recovery_frames: 0,
                        },
                        LinuxVideoBackend::NvencDirect,
                    ));
                }
                Err(err) => {
                    eprintln!(
                        "Linux direct NVENC unavailable ({err:#}); falling back to FFmpeg encoder"
                    );
                    backend = if probe_nvenc_codec(config.codec, config.hdr) {
                        LinuxVideoBackend::Nvenc
                    } else {
                        LinuxVideoBackend::Software
                    };
                }
            }
        } else if backend == LinuxVideoBackend::NvencDirect {
            backend = if probe_nvenc_codec(config.codec, config.hdr) {
                LinuxVideoBackend::Nvenc
            } else {
                LinuxVideoBackend::Software
            };
        }

        if let Some(state) = &rfi_state {
            state.supports_rfi.store(false, Ordering::Release);
        }

        let mut ffmpeg_cfg = *config;
        ffmpeg_cfg.backend = backend;
        match EncoderProcess::start(
            &ffmpeg_cfg,
            output.clone(),
            started_at,
            sequence_base.clone(),
            child_stop.clone(),
        ) {
            Ok(proc_state) => Ok((Self::Ffmpeg(proc_state), backend)),
            Err(err) if matches!(backend, LinuxVideoBackend::Nvenc | LinuxVideoBackend::Vaapi) => {
                eprintln!(
                    "Linux hardware encoder ({backend:?}) unavailable ({err:#}); falling back to software"
                );
                ffmpeg_cfg.backend = LinuxVideoBackend::Software;
                let proc_state = EncoderProcess::start(
                    &ffmpeg_cfg,
                    output,
                    started_at,
                    sequence_base,
                    child_stop,
                )?;
                Ok((Self::Ffmpeg(proc_state), LinuxVideoBackend::Software))
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn input_width(&self) -> u32 {
        match self {
            Self::Direct { nvenc, .. } => nvenc.width(),
            Self::Ffmpeg(p) => p.input_width,
        }
    }

    pub(super) fn input_height(&self) -> u32 {
        match self {
            Self::Direct { nvenc, .. } => nvenc.height(),
            Self::Ffmpeg(p) => p.input_height,
        }
    }

    pub(super) fn input_pix_fmt(&self) -> &'static str {
        match self {
            Self::Direct { nvenc, .. } => nvenc.input_pix_fmt(),
            Self::Ffmpeg(p) => p.input_pix_fmt,
        }
    }

    pub(super) fn bitrate_bps(&self) -> u32 {
        match self {
            Self::Direct { nvenc, .. } => nvenc.bitrate_bps(),
            Self::Ffmpeg(p) => p.bitrate_bps,
        }
    }

    pub(super) fn set_bitrate_live(&mut self, bitrate_bps: u32) -> Result<bool> {
        match self {
            Self::Direct { nvenc, .. } => {
                nvenc.set_bitrate(bitrate_bps)?;
                Ok(true)
            }
            Self::Ffmpeg(_) => Ok(false),
        }
    }

    pub(super) fn encode_frame(
        &mut self,
        pixels: &[u8],
        captured_at: Instant,
        force_keyframe: bool,
    ) -> Result<()> {
        match self {
            Self::Direct {
                nvenc,
                output,
                started_at,
                sequence_base,
                previous_time,
                stats,
                rfi_state,
                rfi_recovery_frames,
            } => {
                let mut effective_force_keyframe = force_keyframe;
                if let Some(state) = rfi_state {
                    let raw_rfi = state.last_good_seq.swap(NO_RFI_REQUEST, Ordering::AcqRel);
                    if raw_rfi != NO_RFI_REQUEST && !effective_force_keyframe {
                        let dpb_window = nvenc.rfi_usable_dpb_window();
                        match nvenc.invalidate_frames_after(raw_rfi) {
                            RfiOutcome::Invalidated { count } => {
                                eprintln!(
                                    "[remoters:linux] nvenc rfi invalidated={count} frames after last_good_seq={raw_rfi} dpb_window={dpb_window}"
                                );
                            }
                            RfiOutcome::FallbackKeyframe => {
                                effective_force_keyframe = true;
                                eprintln!(
                                    "[remoters:linux] nvenc rfi fallback_idr for last_good_seq={raw_rfi} dpb_window={dpb_window}"
                                );
                            }
                        }
                    }
                }
                let seq = sequence_base.load(Ordering::Relaxed);
                let encoded = nvenc.encode_unit_frame(pixels, effective_force_keyframe, seq)?;
                if encoded.bytes.is_empty() {
                    return Ok(());
                }
                sequence_base.store(seq.wrapping_add(1), Ordering::Relaxed);
                let elapsed_us = started_at.elapsed().as_micros();
                let ticks = u64::try_from(elapsed_us * 90 / 1000).unwrap_or(u64::MAX);
                let timestamp = previous_time.map_or(ticks, |last| ticks.max(last + 1));
                *previous_time = Some(timestamp);
                let encode_us = captured_at.elapsed().as_micros() as u64;
                let unit = AccessUnit::from_annex_b(nvenc.codec(), seq, encoded.bytes.into())?
                    .with_rtp_timestamp(timestamp)
                    .with_host_latency_us(encode_us.min(u64::from(u32::MAX)) as u32)
                    .with_rfi_recovery(encoded.rfi_recovery);
                if encoded.rfi_recovery {
                    *rfi_recovery_frames = rfi_recovery_frames.saturating_add(1);
                    eprintln!(
                        "[remoters:linux] nvenc rfi_recovery_emitted seq={seq} total={}",
                        *rfi_recovery_frames
                    );
                }
                match output.try_send(Ok(unit)) {
                    Ok(()) => stats.record(encode_us, false),
                    Err(mpsc::error::TrySendError::Full(_)) => stats.record(encode_us, true),
                    Err(mpsc::error::TrySendError::Closed(_)) => {}
                }
                Ok(())
            }
            Self::Ffmpeg(proc_state) => proc_state.write_frame_at(pixels, captured_at),
        }
    }

    pub(super) fn shutdown(self, child_stop: &AtomicBool) {
        match self {
            Self::Direct { .. } => {}
            Self::Ffmpeg(proc_state) => {
                child_stop.store(true, Ordering::Release);
                proc_state.shutdown();
                child_stop.store(false, Ordering::Release);
            }
        }
    }
}
