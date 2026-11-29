#[cfg(test)]
use std::collections::VecDeque;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::thread::{self, JoinHandle};
use std::time::Instant;
#[cfg(target_os = "linux")]
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
};
#[cfg(target_os = "macos")]
use std::{
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};

use remoters_core::session::{
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, AudioFrame, MIC_CHANNELS as CORE_MIC_CHANNELS,
    MIC_SAMPLE_RATE as CORE_MIC_SAMPLE_RATE, MicFrame,
};

pub const SAMPLE_RATE: u32 = AUDIO_SAMPLE_RATE;
pub const CHANNELS: u8 = AUDIO_CHANNELS;
pub const MIC_SAMPLE_RATE: u32 = CORE_MIC_SAMPLE_RATE;
pub const MIC_CHANNELS: u8 = CORE_MIC_CHANNELS;
pub const MIC_CHUNK_FRAMES: usize = 960;
pub const MIC_OUTPUT_DEVICE_ENV: &str = "REMOTERS_MIC_OUTPUT_DEVICE";
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub const CHUNK_FRAMES: usize = 960;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub const CHUNK_SAMPLES: usize = CHUNK_FRAMES * CHANNELS as usize;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub const SILENCE_TAIL_CHUNKS: usize = 5;
#[cfg(test)]
pub const TARGET_DRIFT_SAMPLES: usize = 3_840;
#[cfg(test)]
pub const MAX_DRIFT_SAMPLES: usize = 9_600;
#[cfg(test)]
pub const RING_CAPACITY_SAMPLES: usize = 24_000;

#[cfg(any(target_os = "macos", target_os = "windows"))]
const NATIVE_MIC_ERR_PERMISSION_DENIED: i32 = -2;
#[cfg(any(target_os = "macos", target_os = "windows"))]
const NATIVE_MIC_ERR_NO_DEVICE: i32 = -3;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn remoters_macos_audio_player_create() -> *mut c_void;
    fn remoters_macos_audio_player_create_for_device(device_uid: *const c_char) -> *mut c_void;
    fn remoters_macos_audio_player_push(player: *mut c_void, samples: *const i16, count: usize);
    fn remoters_macos_audio_player_destroy(player: *mut c_void);
    #[cfg(test)]
    fn remoters_macos_audio_player_simulate_device_change(player: *mut c_void);
    fn remoters_macos_list_output_devices(
        callback: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char),
        ctx: *mut c_void,
    );
    fn remoters_macos_mic_capture_start(
        callback: unsafe extern "C" fn(*mut c_void, *const i16, usize),
        ctx: *mut c_void,
        out_error: *mut i32,
    ) -> *mut c_void;
    fn remoters_macos_mic_capture_stop(capture: *mut c_void);
}

#[cfg(target_os = "windows")]
unsafe extern "C" {
    fn remoters_win_audio_player_create() -> *mut c_void;
    fn remoters_win_audio_player_create_for_device(device_id_utf8: *const c_char) -> *mut c_void;
    fn remoters_win_audio_player_push(player: *mut c_void, samples: *const i16, count: usize);
    fn remoters_win_audio_player_destroy(player: *mut c_void);
    fn remoters_win_list_output_devices(
        callback: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char),
        ctx: *mut c_void,
    );
    fn remoters_win_audio_capture_start(
        callback: unsafe extern "C" fn(*mut c_void, *const i16, usize),
        ctx: *mut c_void,
    ) -> *mut c_void;
    fn remoters_win_audio_capture_stop(capture: *mut c_void);
    fn remoters_win_mic_capture_start(
        callback: unsafe extern "C" fn(*mut c_void, *const i16, usize),
        ctx: *mut c_void,
        out_error: *mut i32,
    ) -> *mut c_void;
    fn remoters_win_mic_capture_stop(capture: *mut c_void);
}

#[cfg(test)]
pub fn float32_to_i16(sample: f32) -> i16 {
    if sample.is_nan() {
        return 0;
    }
    if sample >= 1.0 {
        return i16::MAX;
    }
    if sample <= -1.0 {
        return i16::MIN;
    }
    (sample * 32767.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

#[cfg(test)]
pub fn planar_f32_to_stereo_i16(channels: &[&[f32]]) -> Vec<i16> {
    if channels.is_empty() {
        return Vec::new();
    }
    let frames = channels.iter().map(|ch| ch.len()).min().unwrap_or(0);
    if frames == 0 {
        return Vec::new();
    }
    let left = channels[0];
    let right = if channels.len() >= 2 {
        channels[1]
    } else {
        channels[0]
    };
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        out.push(float32_to_i16(left[i]));
        out.push(float32_to_i16(right[i]));
    }
    out
}

#[cfg(test)]
pub fn interleaved_f32_to_stereo_i16(samples: &[f32], channel_count: usize) -> Vec<i16> {
    if channel_count == 0 || samples.len() < channel_count {
        return Vec::new();
    }
    let frames = samples.len() / channel_count;
    let right_ch = usize::from(channel_count >= 2);
    let mut out = Vec::with_capacity(frames * 2);
    for frame in samples.chunks_exact(channel_count) {
        out.push(float32_to_i16(frame[0]));
        out.push(float32_to_i16(frame[right_ch]));
    }
    out
}

pub fn mono_to_stereo_i16(samples: &[i16]) -> Vec<i16> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        out.push(sample);
        out.push(sample);
    }
    out
}

pub fn resample_stereo_i16(samples: &[i16], in_rate: u32, out_rate: u32) -> Vec<i16> {
    let in_frames = samples.len() / 2;
    if in_frames == 0 || in_rate == 0 || out_rate == 0 {
        return Vec::new();
    }
    if in_rate == out_rate {
        return samples[..in_frames * 2].to_vec();
    }
    let out_frames =
        ((in_frames as f64 * f64::from(out_rate) / f64::from(in_rate)).round() as usize).max(1);
    let ratio = f64::from(in_rate) / f64::from(out_rate);
    let mut out = Vec::with_capacity(out_frames * 2);
    for f in 0..out_frames {
        let pos = f as f64 * ratio;
        let idx0 = (pos as usize).min(in_frames - 1);
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = pos - idx0 as f64;
        let l0 = f64::from(samples[idx0 * 2]);
        let l1 = f64::from(samples[idx1 * 2]);
        let r0 = f64::from(samples[idx0 * 2 + 1]);
        let r1 = f64::from(samples[idx1 * 2 + 1]);
        let l = (l0 + (l1 - l0) * frac)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        let r = (r0 + (r1 - r0) * frac)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        out.push(l);
        out.push(r);
    }
    out
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub fn is_silent_pcm(samples: &[i16]) -> bool {
    samples.iter().all(|&sample| sample == 0)
}

#[cfg(any(target_os = "linux", test))]
pub fn pcm_i16_to_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(any(target_os = "linux", test))]
pub fn le_bytes_to_pcm_i16(bytes: &[u8]) -> Vec<i16> {
    bytes
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
        .collect()
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub struct AudioChunker {
    pending: Vec<i16>,
    silent_tail: usize,
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
impl Default for AudioChunker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
impl AudioChunker {
    pub fn new() -> Self {
        Self {
            pending: Vec::with_capacity(CHUNK_SAMPLES * 2),
            silent_tail: 0,
        }
    }

    pub fn push(&mut self, samples: &[i16], mut on_chunk: impl FnMut(Vec<i16>)) {
        if samples.is_empty() {
            return;
        }
        let aligned = samples.len() & !1;
        if aligned == 0 {
            return;
        }
        self.pending.extend_from_slice(&samples[..aligned]);

        let mut offset = 0;
        while self.pending.len() - offset >= CHUNK_SAMPLES {
            let chunk = &self.pending[offset..offset + CHUNK_SAMPLES];
            if is_silent_pcm(chunk) {
                if self.silent_tail < SILENCE_TAIL_CHUNKS {
                    self.silent_tail += 1;
                    on_chunk(chunk.to_vec());
                }
            } else {
                self.silent_tail = 0;
                on_chunk(chunk.to_vec());
            }
            offset += CHUNK_SAMPLES;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
    }
}

#[cfg(test)]
pub struct AudioRingBuffer {
    buf: VecDeque<i16>,
    capacity: usize,
    target_samples: usize,
    max_samples: usize,
}

#[cfg(test)]
impl Default for AudioRingBuffer {
    fn default() -> Self {
        Self::new(
            RING_CAPACITY_SAMPLES,
            TARGET_DRIFT_SAMPLES,
            MAX_DRIFT_SAMPLES,
        )
    }
}

#[cfg(test)]
impl AudioRingBuffer {
    pub fn new(capacity: usize, target_samples: usize, max_samples: usize) -> Self {
        let capacity = (capacity & !1).max(2);
        let max_samples = (max_samples & !1).min(capacity).max(2);
        let target_samples = (target_samples & !1).min(max_samples);
        Self {
            buf: VecDeque::with_capacity(capacity),
            capacity,
            target_samples,
            max_samples,
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn push(&mut self, mut samples: &[i16]) {
        let aligned = samples.len() & !1;
        if aligned == 0 {
            return;
        }
        samples = &samples[..aligned];

        if samples.len() >= self.max_samples {
            let keep = self.target_samples & !1;
            samples = &samples[samples.len() - keep..];
            self.buf.clear();
        } else if self.buf.len() + samples.len() > self.max_samples {
            let desired_existing = self.target_samples.saturating_sub(samples.len()) & !1;
            if self.buf.len() > desired_existing {
                let drop_count = (self.buf.len() - desired_existing) & !1;
                self.buf.drain(..drop_count);
            }
        }

        if self.buf.len() + samples.len() > self.capacity {
            let overflow = (self.buf.len() + samples.len() - self.capacity + 1) & !1;
            let drop_count = overflow.min(self.buf.len());
            self.buf.drain(..drop_count);
        }

        self.buf.extend(samples);
    }

    pub fn pop_into(&mut self, dst: &mut [i16]) -> usize {
        let copied = self.buf.len().min(dst.len());
        for slot in dst.iter_mut().take(copied) {
            *slot = self.buf.pop_front().unwrap_or(0);
        }
        if copied < dst.len() {
            dst[copied..].fill(0);
        }
        copied
    }
}

#[cfg(target_os = "linux")]
fn spawn_linux_playback_process(device: Option<&str>) -> Option<Child> {
    let mut pw_cmd = Command::new("pw-cat");
    pw_cmd.args([
        "--playback",
        "--rate",
        "48000",
        "--channels",
        "2",
        "--format",
        "s16",
    ]);
    if let Some(target) = device {
        pw_cmd.args(["--target", target]);
    }
    let pw = pw_cmd
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(child) = pw {
        return Some(child);
    }
    let mut pa_cmd = Command::new("pacat");
    pa_cmd.args([
        "--playback",
        "--rate=48000",
        "--channels=2",
        "--format=s16le",
        "--latency-msec=20",
    ]);
    if let Some(target) = device {
        pa_cmd.arg(format!("--device={target}"));
    }
    pa_cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

#[cfg(target_os = "linux")]
fn start_linux_player_for_device(
    device: Option<&str>,
) -> Option<(std::sync::mpsc::SyncSender<Vec<i16>>, JoinHandle<()>)> {
    let mut child = spawn_linux_playback_process(device)
        .or_else(|| device.and_then(|_| spawn_linux_playback_process(None)))?;
    let mut stdin = child.stdin.take()?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<i16>>(8);
    let worker = thread::Builder::new()
        .name("linux-audio-player".into())
        .spawn(move || {
            while let Ok(samples) = rx.recv() {
                let bytes = pcm_i16_to_le_bytes(&samples);
                if stdin.write_all(&bytes).is_err() || stdin.flush().is_err() {
                    break;
                }
            }
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
        })
        .ok()?;
    Some((tx, worker))
}

#[cfg(target_os = "linux")]
fn linux_monitor_source() -> String {
    if let Ok(output) = Command::new("pactl").arg("get-default-sink").output()
        && output.status.success()
    {
        let sink = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !sink.is_empty() {
            return format!("{sink}.monitor");
        }
    }
    "@DEFAULT_MONITOR@".to_owned()
}

pub struct AudioPlayer {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    handle: *mut c_void,
    #[cfg(target_os = "linux")]
    sender: Option<std::sync::mpsc::SyncSender<Vec<i16>>>,
    #[cfg(target_os = "linux")]
    worker: Option<JoinHandle<()>>,
    muted: Arc<AtomicBool>,
}

// SAFETY: The native audio player handles (`RemotersMacosAudioPlayer` and `PlayerState`)
// protect all mutable state internally with mutexes and join/dispose on Drop.
unsafe impl Send for AudioPlayer {}
unsafe impl Sync for AudioPlayer {}

impl AudioPlayer {
    pub fn new(muted: Arc<AtomicBool>) -> Self {
        Self::new_for_device(None, muted)
    }

    pub fn new_for_device(device_id: Option<&str>, muted: Arc<AtomicBool>) -> Self {
        #[cfg(target_os = "macos")]
        let handle = {
            let mut h = std::ptr::null_mut();
            if let Some(uid) = device_id
                && let Ok(c_uid) = CString::new(uid)
            {
                h = unsafe { remoters_macos_audio_player_create_for_device(c_uid.as_ptr()) };
            }
            if h.is_null() {
                h = unsafe { remoters_macos_audio_player_create() };
            }
            h
        };
        #[cfg(target_os = "windows")]
        let handle = {
            let mut h = std::ptr::null_mut();
            if let Some(id) = device_id
                && let Ok(c_id) = CString::new(id)
            {
                h = unsafe { remoters_win_audio_player_create_for_device(c_id.as_ptr()) };
            }
            if h.is_null() {
                h = unsafe { remoters_win_audio_player_create() };
            }
            h
        };
        #[cfg(target_os = "linux")]
        let (sender, worker) = match start_linux_player_for_device(device_id) {
            Some((tx, handle)) => (Some(tx), Some(handle)),
            None => (None, None),
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        let _ = device_id;

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if handle.is_null() {
            eprintln!("System audio playback unavailable; continuing without audio output.");
        }
        #[cfg(target_os = "linux")]
        if sender.is_none() {
            eprintln!(
                "System audio playback unavailable (pw-cat/pacat missing); continuing without audio output."
            );
        }

        Self {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            handle,
            #[cfg(target_os = "linux")]
            sender,
            #[cfg(target_os = "linux")]
            worker,
            muted,
        }
    }

    fn is_available(&self) -> bool {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            !self.handle.is_null()
        }
        #[cfg(target_os = "linux")]
        {
            self.sender.is_some()
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            false
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    pub fn push_frame(&self, frame: &AudioFrame) {
        self.push_pcm(&frame.pcm, frame.sample_rate, frame.channels);
    }

    pub fn push_pcm(&self, pcm: &[i16], sample_rate: u32, channels: u8) {
        if !self.is_available() || self.is_muted() || pcm.is_empty() {
            return;
        }
        if sample_rate == SAMPLE_RATE && channels == CHANNELS {
            self.push_stereo_48k(pcm);
            return;
        }
        let stereo = if channels == 1 {
            mono_to_stereo_i16(pcm)
        } else {
            pcm.to_vec()
        };
        let resampled = resample_stereo_i16(&stereo, sample_rate, SAMPLE_RATE);
        if !resampled.is_empty() {
            self.push_stereo_48k(&resampled);
        }
    }

    fn push_stereo_48k(&self, pcm: &[i16]) {
        if !self.is_available() || pcm.len() < 2 {
            return;
        }
        #[cfg(target_os = "macos")]
        unsafe {
            remoters_macos_audio_player_push(self.handle, pcm.as_ptr(), pcm.len());
        }
        #[cfg(target_os = "windows")]
        unsafe {
            remoters_win_audio_player_push(self.handle, pcm.as_ptr(), pcm.len());
        }
        #[cfg(target_os = "linux")]
        if let Some(sender) = &self.sender {
            let aligned = pcm.len() & !1;
            if aligned > 0 {
                let _ = sender.try_send(pcm[..aligned].to_vec());
            }
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            if self.handle.is_null() {
                return;
            }
            #[cfg(target_os = "macos")]
            unsafe {
                remoters_macos_audio_player_destroy(self.handle);
            }
            #[cfg(target_os = "windows")]
            unsafe {
                remoters_win_audio_player_destroy(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
        #[cfg(target_os = "linux")]
        {
            drop(self.sender.take());
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

pub type AudioSink = Arc<dyn Fn(AudioFrame) + Send + Sync>;

#[cfg(target_os = "windows")]
struct WinCaptureCtx {
    sink: AudioSink,
}

#[cfg(target_os = "windows")]
unsafe extern "C" fn on_win_audio_chunk(
    ctx: *mut c_void,
    samples: *const i16,
    sample_count: usize,
) {
    if ctx.is_null() || samples.is_null() || sample_count == 0 {
        return;
    }
    let state = unsafe { &*ctx.cast::<WinCaptureCtx>() };
    let pcm = unsafe { std::slice::from_raw_parts(samples, sample_count) };
    if let Ok(frame) = AudioFrame::new(SAMPLE_RATE, CHANNELS, pcm.to_vec()) {
        (state.sink)(frame);
    }
}

pub struct HostAudioCapture {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    stop: Arc<AtomicBool>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    worker: Option<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    child: Arc<Mutex<Option<Child>>>,
    #[cfg(target_os = "windows")]
    handle: *mut c_void,
    #[cfg(target_os = "windows")]
    ctx: *mut c_void,
}

#[cfg(target_os = "windows")]
unsafe impl Send for HostAudioCapture {}

impl HostAudioCapture {
    #[cfg(target_os = "macos")]
    pub fn start_macos(sink: AudioSink, rx: Receiver<Vec<i16>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = match thread::Builder::new()
            .name("host-audio".into())
            .spawn(move || {
                while !worker_stop.load(Ordering::Acquire) {
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(pcm) => {
                            if let Ok(frame) = AudioFrame::new(SAMPLE_RATE, CHANNELS, pcm) {
                                sink(frame);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            }) {
            Ok(handle) => Some(handle),
            Err(error) => {
                eprintln!("Host audio thread unavailable; continuing video only: {error}");
                None
            }
        };
        Self { stop, worker }
    }

    #[cfg(target_os = "windows")]
    pub fn start_windows(sink: AudioSink) -> Self {
        let ctx_box = Box::new(WinCaptureCtx { sink });
        let ctx = Box::into_raw(ctx_box).cast::<c_void>();
        let handle = unsafe { remoters_win_audio_capture_start(on_win_audio_chunk, ctx) };
        if handle.is_null() {
            eprintln!("Windows loopback audio capture unavailable; continuing video only.");
            unsafe { drop(Box::from_raw(ctx.cast::<WinCaptureCtx>())) };
            return Self {
                handle: std::ptr::null_mut(),
                ctx: std::ptr::null_mut(),
            };
        }
        Self { handle, ctx }
    }

    #[cfg(target_os = "linux")]
    pub fn start_linux(sink: AudioSink) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let child_slot = Arc::new(Mutex::new(None::<Child>));
        let source = linux_monitor_source();
        let mut command = Command::new("parec");
        command
            .args([
                &format!("--device={source}"),
                "--rate=48000",
                "--channels=2",
                "--format=s16le",
                "--latency-msec=20",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(mut child) = command.spawn() else {
            eprintln!(
                "Linux loopback audio capture unavailable (parec missing); continuing video only."
            );
            return Self {
                stop,
                worker: None,
                child: child_slot,
            };
        };
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Self {
                stop,
                worker: None,
                child: child_slot,
            };
        };
        *child_slot.lock().unwrap() = Some(child);
        let worker_stop = stop.clone();
        let worker_child = child_slot.clone();
        let worker = match thread::Builder::new()
            .name("host-audio".into())
            .spawn(move || {
                let mut chunker = AudioChunker::new();
                let mut buf = [0u8; CHUNK_SAMPLES * 2];
                while !worker_stop.load(Ordering::Acquire) {
                    match stdout.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let aligned = n & !1;
                            if aligned == 0 {
                                continue;
                            }
                            let pcm = le_bytes_to_pcm_i16(&buf[..aligned]);
                            chunker.push(&pcm, |chunk| {
                                if let Ok(frame) = AudioFrame::new(SAMPLE_RATE, CHANNELS, chunk) {
                                    sink(frame);
                                }
                            });
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                if let Some(mut proc_child) = worker_child.lock().unwrap().take() {
                    let _ = proc_child.kill();
                    let _ = proc_child.wait();
                }
            }) {
            Ok(handle) => Some(handle),
            Err(error) => {
                eprintln!("Host audio thread unavailable; continuing video only: {error}");
                if let Some(mut proc_child) = child_slot.lock().unwrap().take() {
                    let _ = proc_child.kill();
                    let _ = proc_child.wait();
                }
                None
            }
        };
        Self {
            stop,
            worker,
            child: child_slot,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    pub fn start_noop(_sink: AudioSink) -> Self {
        let _ = _sink;
        Self {}
    }
}

impl Drop for HostAudioCapture {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.stop.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
        #[cfg(target_os = "linux")]
        {
            self.stop.store(true, Ordering::Release);
            if let Some(mut proc_child) = self.child.lock().unwrap().take() {
                let _ = proc_child.kill();
                let _ = proc_child.wait();
            }
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
        #[cfg(target_os = "windows")]
        {
            if !self.handle.is_null() {
                unsafe { remoters_win_audio_capture_stop(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            if !self.ctx.is_null() {
                unsafe { drop(Box::from_raw(self.ctx.cast::<WinCaptureCtx>())) };
                self.ctx = std::ptr::null_mut();
            }
        }
    }
}

pub type MicFrameSink = Arc<dyn Fn(MicFrame) + Send + Sync>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MicError {
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    PermissionDenied,
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    NoDevice,
    Unavailable(String),
}

impl std::fmt::Display for MicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PermissionDenied => write!(f, "Microphone permission denied."),
            Self::NoDevice => write!(f, "No microphone input device found."),
            Self::Unavailable(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for MicError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MicOutputSelection {
    Configured(AudioOutputDevice),
    VirtualAuto(AudioOutputDevice),
    DefaultFallback { requested: Option<String> },
}

impl MicOutputSelection {
    pub fn device(&self) -> Option<&AudioOutputDevice> {
        match self {
            Self::Configured(dev) | Self::VirtualAuto(dev) => Some(dev),
            Self::DefaultFallback { .. } => None,
        }
    }
}

const VIRTUAL_AUDIO_DEVICE_PATTERNS: &[&str] = &[
    "blackhole",
    "vb-cable",
    "cable input",
    "voicemeeter",
    "virtual audio cable",
    "loopback",
    "soundflower",
    "remoters",
    "virtual_sink",
    "virtual-sink",
    "virtual sink",
    "null_sink",
    "null-sink",
    "null sink",
];

pub fn is_virtual_audio_device_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    VIRTUAL_AUDIO_DEVICE_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

pub fn select_mic_output_device(
    devices: &[AudioOutputDevice],
    env_override: Option<&str>,
) -> MicOutputSelection {
    if let Some(raw) = env_override {
        let query = raw.trim();
        if !query.is_empty() {
            let query_lower = query.to_ascii_lowercase();
            if let Some(exact) = devices.iter().find(|dev| {
                dev.id.eq_ignore_ascii_case(query) || dev.name.eq_ignore_ascii_case(query)
            }) {
                return MicOutputSelection::Configured(exact.clone());
            }
            if let Some(partial) = devices.iter().find(|dev| {
                dev.name.to_ascii_lowercase().contains(&query_lower)
                    || dev.id.to_ascii_lowercase().contains(&query_lower)
            }) {
                return MicOutputSelection::Configured(partial.clone());
            }
            return MicOutputSelection::DefaultFallback {
                requested: Some(query.to_owned()),
            };
        }
    }

    if let Some(virtual_dev) = devices.iter().find(|dev| {
        is_virtual_audio_device_name(&dev.name) || is_virtual_audio_device_name(&dev.id)
    }) {
        return MicOutputSelection::VirtualAuto(virtual_dev.clone());
    }

    MicOutputSelection::DefaultFallback { requested: None }
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_pactl_short_sinks(stdout: &str) -> Vec<AudioOutputDevice> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let _index = cols.next()?;
            let name = cols.next()?.trim();
            if name.is_empty() {
                return None;
            }
            Some(AudioOutputDevice {
                id: name.to_owned(),
                name: name.to_owned(),
            })
        })
        .collect()
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
unsafe extern "C" fn collect_native_output_device(
    ctx: *mut c_void,
    id: *const c_char,
    name: *const c_char,
) {
    if ctx.is_null() || id.is_null() {
        return;
    }
    let out = unsafe { &mut *ctx.cast::<Vec<AudioOutputDevice>>() };
    let id_str = unsafe { CStr::from_ptr(id) }
        .to_string_lossy()
        .trim()
        .to_owned();
    if id_str.is_empty() {
        return;
    }
    let name_str = if name.is_null() {
        id_str.clone()
    } else {
        let parsed = unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .trim()
            .to_owned();
        if parsed.is_empty() {
            id_str.clone()
        } else {
            parsed
        }
    };
    out.push(AudioOutputDevice {
        id: id_str,
        name: name_str,
    });
}

pub fn list_output_devices() -> Vec<AudioOutputDevice> {
    #[cfg(target_os = "macos")]
    {
        let mut devices = Vec::new();
        unsafe {
            remoters_macos_list_output_devices(
                collect_native_output_device,
                std::ptr::from_mut(&mut devices).cast::<c_void>(),
            );
        }
        devices
    }
    #[cfg(target_os = "windows")]
    {
        let mut devices = Vec::new();
        unsafe {
            remoters_win_list_output_devices(
                collect_native_output_device,
                std::ptr::from_mut(&mut devices).cast::<c_void>(),
            );
        }
        devices
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(output) = Command::new("pactl")
            .args(["list", "short", "sinks"])
            .output()
        else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        parse_pactl_short_sinks(&String::from_utf8_lossy(&output.stdout))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Vec::new()
    }
}

pub struct MicChunkEmitter {
    sink: MicFrameSink,
    pending: Vec<i16>,
    sequence: u32,
    started_at: Instant,
}

impl MicChunkEmitter {
    pub fn new(sink: MicFrameSink) -> Self {
        Self {
            sink,
            pending: Vec::with_capacity(MIC_CHUNK_FRAMES * 2),
            sequence: 0,
            started_at: Instant::now(),
        }
    }

    pub fn push_mono_48k(&mut self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        self.pending.extend_from_slice(samples);
        let mut offset = 0usize;
        while self.pending.len() - offset >= MIC_CHUNK_FRAMES {
            let chunk = self.pending[offset..offset + MIC_CHUNK_FRAMES].to_vec();
            let seq = self.sequence;
            self.sequence = self.sequence.wrapping_add(1);
            let ts_ms = self
                .started_at
                .elapsed()
                .as_millis()
                .min(u128::from(u32::MAX)) as u32;
            if let Ok(frame) = MicFrame::new(seq, ts_ms, MIC_SAMPLE_RATE, MIC_CHANNELS, chunk) {
                (self.sink)(frame);
            }
            offset += MIC_CHUNK_FRAMES;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct NativeMicCaptureCtx {
    emitter: Mutex<MicChunkEmitter>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
unsafe extern "C" fn on_native_mic_chunk(
    ctx: *mut c_void,
    samples: *const i16,
    sample_count: usize,
) {
    if ctx.is_null() || samples.is_null() || sample_count == 0 {
        return;
    }
    let state = unsafe { &*ctx.cast::<NativeMicCaptureCtx>() };
    let pcm = unsafe { std::slice::from_raw_parts(samples, sample_count) };
    state
        .emitter
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push_mono_48k(pcm);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn map_native_mic_error(code: i32) -> MicError {
    match code {
        NATIVE_MIC_ERR_PERMISSION_DENIED => MicError::PermissionDenied,
        NATIVE_MIC_ERR_NO_DEVICE => MicError::NoDevice,
        _ => MicError::Unavailable("Microphone capture failed to start.".into()),
    }
}

#[cfg(target_os = "linux")]
fn spawn_linux_mic_capture_process() -> Option<Child> {
    let pw = Command::new("pw-record")
        .args(["--rate", "48000", "--channels", "1", "--format", "s16", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(child) = pw {
        return Some(child);
    }
    Command::new("parec")
        .args([
            "--rate=48000",
            "--channels=1",
            "--format=s16le",
            "--latency-msec=20",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

pub struct MicCapture {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    handle: *mut c_void,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    ctx: *mut c_void,
    #[cfg(target_os = "linux")]
    stop: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    worker: Option<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    child: Arc<Mutex<Option<Child>>>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
unsafe impl Send for MicCapture {}

impl MicCapture {
    pub fn start(sink: MicFrameSink) -> Result<Self, MicError> {
        #[cfg(target_os = "macos")]
        {
            let ctx_box = Box::new(NativeMicCaptureCtx {
                emitter: Mutex::new(MicChunkEmitter::new(sink)),
            });
            let ctx = Box::into_raw(ctx_box).cast::<c_void>();
            let mut err_code: i32 = -1;
            let handle = unsafe {
                remoters_macos_mic_capture_start(on_native_mic_chunk, ctx, &mut err_code)
            };
            if handle.is_null() {
                unsafe { drop(Box::from_raw(ctx.cast::<NativeMicCaptureCtx>())) };
                return Err(map_native_mic_error(err_code));
            }
            Ok(Self { handle, ctx })
        }
        #[cfg(target_os = "windows")]
        {
            let ctx_box = Box::new(NativeMicCaptureCtx {
                emitter: Mutex::new(MicChunkEmitter::new(sink)),
            });
            let ctx = Box::into_raw(ctx_box).cast::<c_void>();
            let mut err_code: i32 = -1;
            let handle =
                unsafe { remoters_win_mic_capture_start(on_native_mic_chunk, ctx, &mut err_code) };
            if handle.is_null() {
                unsafe { drop(Box::from_raw(ctx.cast::<NativeMicCaptureCtx>())) };
                return Err(map_native_mic_error(err_code));
            }
            Ok(Self { handle, ctx })
        }
        #[cfg(target_os = "linux")]
        {
            let stop = Arc::new(AtomicBool::new(false));
            let child_slot = Arc::new(Mutex::new(None::<Child>));
            let Some(mut child) = spawn_linux_mic_capture_process() else {
                return Err(MicError::Unavailable(
                    "Microphone capture unavailable (pw-record/parec missing).".into(),
                ));
            };
            let Some(mut stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                return Err(MicError::Unavailable(
                    "Microphone capture failed to open audio pipe.".into(),
                ));
            };
            *child_slot.lock().unwrap() = Some(child);
            let worker_stop = stop.clone();
            let worker_child = child_slot.clone();
            let worker = thread::Builder::new()
                .name("viewer-mic-capture".into())
                .spawn(move || {
                    let mut emitter = MicChunkEmitter::new(sink);
                    let mut buf = [0u8; MIC_CHUNK_FRAMES * 2];
                    while !worker_stop.load(Ordering::Acquire) {
                        match stdout.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let aligned = n & !1;
                                if aligned == 0 {
                                    continue;
                                }
                                let pcm = le_bytes_to_pcm_i16(&buf[..aligned]);
                                emitter.push_mono_48k(&pcm);
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    if let Some(mut proc_child) = worker_child.lock().unwrap().take() {
                        let _ = proc_child.kill();
                        let _ = proc_child.wait();
                    }
                })
                .map_err(|err| {
                    if let Some(mut proc_child) = child_slot.lock().unwrap().take() {
                        let _ = proc_child.kill();
                        let _ = proc_child.wait();
                    }
                    MicError::Unavailable(format!("Microphone thread unavailable: {err}"))
                })?;
            Ok(Self {
                stop,
                worker: Some(worker),
                child: child_slot,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = sink;
            Err(MicError::Unavailable(
                "Microphone capture is not supported on this platform.".into(),
            ))
        }
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if !self.handle.is_null() {
                unsafe { remoters_macos_mic_capture_stop(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            if !self.ctx.is_null() {
                unsafe { drop(Box::from_raw(self.ctx.cast::<NativeMicCaptureCtx>())) };
                self.ctx = std::ptr::null_mut();
            }
        }
        #[cfg(target_os = "windows")]
        {
            if !self.handle.is_null() {
                unsafe { remoters_win_mic_capture_stop(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            if !self.ctx.is_null() {
                unsafe { drop(Box::from_raw(self.ctx.cast::<NativeMicCaptureCtx>())) };
                self.ctx = std::ptr::null_mut();
            }
        }
        #[cfg(target_os = "linux")]
        {
            self.stop.store(true, Ordering::Release);
            if let Some(mut proc_child) = self.child.lock().unwrap().take() {
                let _ = proc_child.kill();
                let _ = proc_child.wait();
            }
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

pub struct MicSink {
    player: AudioPlayer,
    #[cfg_attr(not(test), allow(dead_code))]
    selection: MicOutputSelection,
}

impl MicSink {
    pub fn new() -> Self {
        let env_override = std::env::var(MIC_OUTPUT_DEVICE_ENV).ok();
        let devices = list_output_devices();
        let selection = select_mic_output_device(&devices, env_override.as_deref());
        match &selection {
            MicOutputSelection::Configured(dev) => {
                eprintln!(
                    "[remoters:mic] Routing viewer microphone to configured output device '{}' ({}).",
                    dev.name, dev.id
                );
            }
            MicOutputSelection::VirtualAuto(dev) => {
                eprintln!(
                    "[remoters:mic] Auto-detected virtual audio device '{}' ({}) for viewer microphone.",
                    dev.name, dev.id
                );
            }
            MicOutputSelection::DefaultFallback {
                requested: Some(req),
            } => {
                eprintln!(
                    "[remoters:mic] Configured {MIC_OUTPUT_DEVICE_ENV}='{req}' not found; falling back to default audio output. Install a virtual audio device (BlackHole on macOS, VB-Cable on Windows, or a PipeWire/PulseAudio virtual sink on Linux) to route into Discord/Zoom."
                );
            }
            MicOutputSelection::DefaultFallback { requested: None } => {
                eprintln!(
                    "[remoters:mic] No virtual audio device detected; playing viewer microphone on default audio output. Tip: install BlackHole (macOS), VB-Cable (Windows), or a PipeWire/PulseAudio virtual sink, or set {MIC_OUTPUT_DEVICE_ENV} to route into Discord/Zoom."
                );
            }
        }
        let target_id = selection.device().map(|dev| dev.id.as_str());
        let player = AudioPlayer::new_for_device(target_id, Arc::new(AtomicBool::new(false)));
        Self { player, selection }
    }

    pub fn push_frame(&self, frame: &MicFrame) {
        self.player
            .push_pcm(&frame.pcm, frame.sample_rate, frame.channels);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn selection(&self) -> &MicOutputSelection {
        &self.selection
    }
}

impl Default for MicSink {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    use remoters_core::session::{AudioFrame, MicFrame};

    use super::{
        AudioChunker, AudioOutputDevice, AudioPlayer, AudioRingBuffer, CHANNELS, CHUNK_SAMPLES,
        MAX_DRIFT_SAMPLES, MIC_CHANNELS, MIC_CHUNK_FRAMES, MIC_SAMPLE_RATE, MicChunkEmitter,
        MicOutputSelection, MicSink, SAMPLE_RATE, SILENCE_TAIL_CHUNKS, TARGET_DRIFT_SAMPLES,
        float32_to_i16, interleaved_f32_to_stereo_i16, is_silent_pcm, is_virtual_audio_device_name,
        le_bytes_to_pcm_i16, parse_pactl_short_sinks, pcm_i16_to_le_bytes,
        planar_f32_to_stereo_i16, resample_stereo_i16, select_mic_output_device,
    };

    #[test]
    fn converts_float32_to_i16_with_clamping_and_nan_safety() {
        assert_eq!(float32_to_i16(0.0), 0);
        assert_eq!(float32_to_i16(1.0), i16::MAX);
        assert_eq!(float32_to_i16(1.75), i16::MAX);
        assert_eq!(float32_to_i16(-1.0), i16::MIN);
        assert_eq!(float32_to_i16(-2.5), i16::MIN);
        assert_eq!(float32_to_i16(f32::NAN), 0);
        assert!((float32_to_i16(0.5) - 16384).abs() <= 1);
    }

    #[test]
    fn converts_planar_and_interleaved_f32_to_stereo_i16() {
        let left = [0.5_f32, -0.5];
        let right = [-0.25_f32, 0.25];
        let planar = planar_f32_to_stereo_i16(&[&left, &right]);
        assert_eq!(planar.len(), 4);
        assert!((planar[0] - 16384).abs() <= 1);
        assert!((planar[1] + 8192).abs() <= 1);
        assert!((planar[2] + 16384).abs() <= 1);
        assert!((planar[3] - 8192).abs() <= 1);

        let mono = planar_f32_to_stereo_i16(&[&[0.5_f32]]);
        assert_eq!(mono[0], mono[1]);

        let interleaved = interleaved_f32_to_stereo_i16(&[0.5, -0.25, -0.5, 0.25], 2);
        assert_eq!(interleaved, planar);
    }

    #[test]
    fn resamples_stereo_i16_proportionally() {
        let input = [1000_i16, -1000].repeat(441); // 10 ms at 44.1 kHz
        let output = resample_stereo_i16(&input, 44_100, 48_000);
        assert_eq!(output.len(), 480 * 2);
        assert_eq!(output[0], 1000);
        assert_eq!(output[1], -1000);

        let passthrough = resample_stereo_i16(&input, 48_000, 48_000);
        assert_eq!(passthrough, input);
    }

    #[test]
    fn chunker_skips_silence_after_short_tail() {
        let mut chunker = AudioChunker::new();
        let mut emitted = Vec::new();

        // Active chunk followed by 8 silent chunks -> active + 5 tail chunks emitted, 3 skipped.
        let mut samples = vec![42_i16; CHUNK_SAMPLES];
        samples.extend(vec![0_i16; CHUNK_SAMPLES * (SILENCE_TAIL_CHUNKS + 3)]);
        chunker.push(&samples, |chunk| emitted.push(chunk));
        assert_eq!(emitted.len(), 1 + SILENCE_TAIL_CHUNKS);
        assert!(!is_silent_pcm(&emitted[0]));
        assert!(is_silent_pcm(&emitted[1]));

        // Non-zero audio resets silence tail counter.
        let active = vec![7_i16; CHUNK_SAMPLES];
        chunker.push(&active, |chunk| emitted.push(chunk));
        assert_eq!(emitted.len(), 2 + SILENCE_TAIL_CHUNKS);
    }

    #[test]
    fn ring_buffer_trims_oldest_excess_drift_and_zero_fills_underrun() {
        let mut ring = AudioRingBuffer::default();
        let chunk = vec![11_i16; 1_920]; // 20 ms
        for _ in 0..5 {
            ring.push(&chunk);
        }
        assert_eq!(ring.len(), MAX_DRIFT_SAMPLES);

        // Pushing another 20 ms exceeds 100 ms max drift -> trims down to 40 ms target.
        let latest = vec![99_i16; 1_920];
        ring.push(&latest);
        assert_eq!(ring.len(), TARGET_DRIFT_SAMPLES);

        let mut out = vec![-1_i16; TARGET_DRIFT_SAMPLES + 10];
        let copied = ring.pop_into(&mut out);
        assert_eq!(copied, TARGET_DRIFT_SAMPLES);
        assert_eq!(
            &out[TARGET_DRIFT_SAMPLES - 1_920..TARGET_DRIFT_SAMPLES],
            &latest[..]
        );
        assert!(out[TARGET_DRIFT_SAMPLES..].iter().all(|&s| s == 0));
    }

    #[test]
    fn player_toggles_mute_and_accepts_frames_gracefully() {
        let muted = Arc::new(AtomicBool::new(false));
        let player = AudioPlayer::new(muted);
        assert!(!player.is_muted());
        player.set_muted(true);
        assert!(player.is_muted());
        let frame = AudioFrame::new(SAMPLE_RATE, CHANNELS, vec![0_i16; CHUNK_SAMPLES]).unwrap();
        player.push_frame(&frame);
        player.set_muted(false);
        assert!(!player.is_muted());
    }

    #[test]
    fn round_trips_pcm_i16_little_endian_bytes() {
        let samples = [0_i16, -32768, 32767, -1, 1234, -5678];
        let bytes = pcm_i16_to_le_bytes(&samples);
        assert_eq!(bytes.len(), samples.len() * 2);
        assert_eq!(le_bytes_to_pcm_i16(&bytes), samples);
        assert_eq!(le_bytes_to_pcm_i16(&[1]), Vec::<i16>::new());
    }

    #[test]
    fn virtual_audio_device_matching_and_env_override() {
        assert!(is_virtual_audio_device_name("BlackHole 2ch"));
        assert!(is_virtual_audio_device_name(
            "CABLE Input (VB-Audio Virtual Cable)"
        ));
        assert!(is_virtual_audio_device_name("VB-Cable Input"));
        assert!(is_virtual_audio_device_name("VoiceMeeter Input (VB-Audio)"));
        assert!(is_virtual_audio_device_name("remoters_virtual_sink"));
        assert!(is_virtual_audio_device_name("PipeWire null-sink"));
        assert!(!is_virtual_audio_device_name("MacBook Pro Speakers"));
        assert!(!is_virtual_audio_device_name(
            "Realtek High Definition Audio"
        ));
        assert!(!is_virtual_audio_device_name(""));

        let speakers = AudioOutputDevice {
            id: "dev-speakers".into(),
            name: "MacBook Pro Speakers".into(),
        };
        let blackhole = AudioOutputDevice {
            id: "BlackHole2ch_UID".into(),
            name: "BlackHole 2ch".into(),
        };
        let vbcable = AudioOutputDevice {
            id: "{0.0.0.00000000}.{abc}".into(),
            name: "CABLE Input (VB-Audio Virtual Cable)".into(),
        };

        // Auto-detect picks first known virtual device when env is absent/blank.
        assert_eq!(
            select_mic_output_device(&[speakers.clone(), blackhole.clone()], None),
            MicOutputSelection::VirtualAuto(blackhole.clone())
        );
        assert_eq!(
            select_mic_output_device(&[speakers.clone(), vbcable.clone()], Some("   ")),
            MicOutputSelection::VirtualAuto(vbcable.clone())
        );

        // Env override takes precedence over auto-detect (exact or substring, id or name).
        assert_eq!(
            select_mic_output_device(&[speakers.clone(), blackhole.clone()], Some("speakers")),
            MicOutputSelection::Configured(speakers.clone())
        );
        assert_eq!(
            select_mic_output_device(
                &[speakers.clone(), vbcable.clone()],
                Some("{0.0.0.00000000}.{abc}"),
            ),
            MicOutputSelection::Configured(vbcable.clone())
        );

        // Missing env target falls back gracefully with requested device recorded.
        assert_eq!(
            select_mic_output_device(&[speakers.clone(), blackhole.clone()], Some("MissingDev")),
            MicOutputSelection::DefaultFallback {
                requested: Some("MissingDev".into()),
            }
        );

        // Physical devices only -> default fallback.
        assert_eq!(
            select_mic_output_device(&[speakers], None),
            MicOutputSelection::DefaultFallback { requested: None }
        );
    }

    #[test]
    fn parses_pactl_short_sinks_for_linux_virtual_devices() {
        let sample = "\
42\talsa_output.pci-0000_00_1f.3.analog-stereo\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED
58\tremoters_virtual_sink\tPipeWire\tfloat32le 2ch 48000Hz\tIDLE
";
        let devices = parse_pactl_short_sinks(sample);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[1].id, "remoters_virtual_sink");
        assert_eq!(
            select_mic_output_device(&devices, None),
            MicOutputSelection::VirtualAuto(devices[1].clone())
        );
    }

    #[test]
    fn mic_chunk_emitter_chunks_mono_48k_with_incrementing_sequence() {
        let emitted = Arc::new(Mutex::new(Vec::<MicFrame>::new()));
        let sink_ref = emitted.clone();
        let mut emitter = MicChunkEmitter::new(Arc::new(move |frame| {
            sink_ref.lock().unwrap().push(frame);
        }));

        // Push 2.5 chunks -> emits 2 exact 960-sample mono chunks, retains 480.
        emitter.push_mono_48k(&vec![100_i16; MIC_CHUNK_FRAMES]);
        emitter.push_mono_48k(&vec![200_i16; MIC_CHUNK_FRAMES + MIC_CHUNK_FRAMES / 2]);
        {
            let frames = emitted.lock().unwrap();
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0].sequence, 0);
            assert_eq!(frames[1].sequence, 1);
            assert_eq!(frames[0].sample_rate, MIC_SAMPLE_RATE);
            assert_eq!(frames[0].channels, MIC_CHANNELS);
            assert_eq!(frames[0].pcm.len(), MIC_CHUNK_FRAMES);
            assert_eq!(frames[0].pcm[0], 100);
            assert_eq!(frames[1].pcm[0], 200);
        }

        // Complete the remaining half-chunk.
        emitter.push_mono_48k(&vec![300_i16; MIC_CHUNK_FRAMES / 2]);
        let frames = emitted.lock().unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[2].sequence, 2);
        assert_eq!(frames[2].pcm[0], 200);
        assert_eq!(frames[2].pcm[MIC_CHUNK_FRAMES - 1], 300);
    }

    #[test]
    fn mic_sink_accepts_mono_and_stereo_frames_gracefully() {
        let sink = MicSink::new();
        let mono = MicFrame::new(0, 0, MIC_SAMPLE_RATE, 1, vec![0_i16; MIC_CHUNK_FRAMES]).unwrap();
        let stereo = MicFrame::new(1, 20, 44_100, 2, vec![0_i16; 441 * 2]).unwrap();
        sink.push_frame(&mono);
        sink.push_frame(&stereo);
        let _ = sink.selection();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_default_player_always_returns_valid_handle_and_survives_stress_lifecycle() {
        use std::ffi::CString;

        use super::{
            remoters_macos_audio_player_create, remoters_macos_audio_player_create_for_device,
            remoters_macos_audio_player_destroy, remoters_macos_audio_player_push,
            remoters_macos_audio_player_simulate_device_change,
        };

        // Explicit nonexistent device UID must still return NULL so MicSink can fall back.
        let invalid_uid = CString::new("com.remoters.nonexistent-audio-device-uid").unwrap();
        let explicit_null =
            unsafe { remoters_macos_audio_player_create_for_device(invalid_uid.as_ptr()) };
        assert!(explicit_null.is_null());

        // Rust AudioPlayer::new_for_device falls back cleanly to default mode (always available).
        let fallback = AudioPlayer::new_for_device(
            Some("com.remoters.nonexistent-audio-device-uid"),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(fallback.is_available());
        let frame = AudioFrame::new(SAMPLE_RATE, CHANNELS, vec![123_i16; CHUNK_SAMPLES]).unwrap();
        fallback.push_frame(&frame);
        drop(fallback);

        // Stress create / concurrent push / simulated hot-plug device change / immediate destroy
        // cycles to verify zero use-after-free and zero deadlock when destroy races control_queue.
        let sample_buf = vec![321_i16; CHUNK_SAMPLES];
        for iter in 0..20 {
            let handle = unsafe { remoters_macos_audio_player_create() };
            assert!(
                !handle.is_null(),
                "default player returned NULL on iter {iter}"
            );

            for _ in 0..4 {
                unsafe {
                    remoters_macos_audio_player_push(handle, sample_buf.as_ptr(), sample_buf.len());
                }
            }
            // Queue one or more async device-change rebuilds right before destroy.
            unsafe {
                remoters_macos_audio_player_simulate_device_change(handle);
                if iter % 2 == 0 {
                    remoters_macos_audio_player_simulate_device_change(handle);
                }
                remoters_macos_audio_player_push(handle, sample_buf.as_ptr(), sample_buf.len());
                remoters_macos_audio_player_destroy(handle);
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_audio_player_handles_concurrent_push_threads_during_hotplug() {
        let player = Arc::new(AudioPlayer::new(Arc::new(AtomicBool::new(false))));
        assert!(player.is_available());

        let stop = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let p = Arc::clone(&player);
            let s = Arc::clone(&stop);
            workers.push(std::thread::spawn(move || {
                let frame =
                    AudioFrame::new(SAMPLE_RATE, CHANNELS, vec![42_i16; CHUNK_SAMPLES]).unwrap();
                while !s.load(std::sync::atomic::Ordering::Acquire) {
                    p.push_frame(&frame);
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }));
        }

        for _ in 0..5 {
            unsafe {
                super::remoters_macos_audio_player_simulate_device_change(player.handle);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        stop.store(true, std::sync::atomic::Ordering::Release);
        for w in workers {
            w.join().unwrap();
        }
        drop(player);
    }
}
