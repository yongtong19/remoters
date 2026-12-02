//! In-process VideoToolbox hardware video decoder (H.264, HEVC, and AV1) on macOS.

use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{Arc, Mutex, OnceLock, Weak},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    data::CFData,
    dictionary::CFDictionary,
    number::CFNumber,
    string::CFString,
};
use core_video::pixel_buffer::{
    CVPixelBufferKeys, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
};
use remoters_core::video::{Codec, Format, ReceivedFrame, nal_units, obu};
use screencapturekit::cv::CVPixelBuffer;

use super::ffi::{
    CM_BLOCK_BUFFER_CUSTOM_BLOCK_SOURCE_VERSION, CMBlockBufferCreateWithMemoryBlock,
    CMBlockBufferCustomBlockSource, CMSampleBufferCreateReady, CMVideoFormatDescriptionCreate,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, DecodeCallbacks, Owned, Ref, Time, Timing,
    VT_DECODE_FRAME_ENABLE_ASYNCHRONOUS_DECOMPRESSION, VTDecompressionSessionCreate,
    VTDecompressionSessionDecodeFrame, VTDecompressionSessionInvalidate,
    VTDecompressionSessionWaitForAsynchronousFrames, VTIsHardwareDecodeSupported,
    VTSessionSetProperty, check, hdr_color_extension_pairs,
    kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
    kVTDecompressionPropertyKey_OutputPoolRequestedMinimumBufferCount,
    kVTDecompressionPropertyKey_RealTime,
    kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
};
use crate::platform::VideoFrame;

const MAX_POOLED_SAMPLE_BUFFERS: usize = 4;
const MAX_POOLED_SAMPLE_CAPACITY: usize = 4 * 1024 * 1024;
const OUTPUT_POOL_MIN_BUFFER_COUNT: i32 = 6;

/// Builds a minimal Main-profile 1080p AV1 `av1C` sequence header config record for hardware probe/test.
pub(super) fn build_probe_av1c(high_bitdepth: bool) -> Result<Vec<u8>> {
    let mut bits: Vec<bool> = Vec::new();
    let push_bits = |bits: &mut Vec<bool>, val: u32, n: u8| {
        for shift in (0..n).rev() {
            bits.push(((val >> shift) & 1) != 0);
        }
    };
    push_bits(&mut bits, 0, 3); // seq_profile = 0 (Main)
    bits.push(false); // still_picture
    bits.push(false); // reduced_still_picture_header
    bits.push(false); // timing_info_present_flag
    bits.push(false); // initial_display_delay_present_flag
    push_bits(&mut bits, 0, 5); // operating_points_cnt_minus_1 = 0
    push_bits(&mut bits, 0, 12); // operating_point_idc[0]
    push_bits(&mut bits, 12, 5); // seq_level_idx[0] = 5.0
    bits.push(false); // seq_tier[0]
    push_bits(&mut bits, 10, 4); // frame_width_bits_minus_1 = 10 (11 bits)
    push_bits(&mut bits, 10, 4); // frame_height_bits_minus_1 = 10 (11 bits)
    push_bits(&mut bits, 1919, 11); // max_frame_width_minus_1
    push_bits(&mut bits, 1079, 11); // max_frame_height_minus_1
    bits.push(false); // frame_id_numbers_present_flag
    bits.push(true); // use_128x128_superblock
    bits.push(false); // enable_filter_intra
    bits.push(false); // enable_intra_edge_filter
    bits.push(false); // enable_interintra_compound
    bits.push(false); // enable_masked_compound
    bits.push(false); // enable_warped_motion
    bits.push(false); // enable_dual_filter
    bits.push(true); // enable_order_hint
    bits.push(false); // enable_jnt_comp
    bits.push(false); // enable_ref_frame_mvs
    bits.push(true); // seq_choose_screen_content_tools
    bits.push(true); // seq_choose_integer_mv
    push_bits(&mut bits, 6, 3); // order_hint_bits_minus_1
    bits.push(false); // enable_superres
    bits.push(true); // enable_cdef
    bits.push(true); // enable_restoration
    bits.push(high_bitdepth); // high_bitdepth (8-bit or 10-bit)
    bits.push(false); // mono_chrome = false
    bits.push(true); // color_description_present_flag
    if high_bitdepth {
        push_bits(&mut bits, 9, 8); // BT.2020 primaries
        push_bits(&mut bits, 16, 8); // SMPTE ST 2084 PQ
        push_bits(&mut bits, 9, 8); // BT.2020 NCL
    } else {
        push_bits(&mut bits, 1, 8); // BT.709
        push_bits(&mut bits, 1, 8);
        push_bits(&mut bits, 1, 8);
    }
    bits.push(false); // color_range (studio/limited)
    push_bits(&mut bits, 0, 2); // chroma_sample_position
    bits.push(false); // separate_uv_delta_q
    bits.push(false); // film_grain_params_present
    bits.push(true); // trailing_one_bit

    let mut payload = Vec::new();
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for (i, &bit) in chunk.iter().enumerate() {
            if bit {
                byte |= 1 << (7 - i);
            }
        }
        payload.push(byte);
    }
    let mut seq_obu = vec![0x0a, payload.len() as u8]; // OBU_SEQUENCE_HEADER (1) + obu_has_size_field (1)
    seq_obu.extend_from_slice(&payload);
    obu::build_av1c(&seq_obu)
}

/// Returns `true` when Apple VideoToolbox can actually open a hardware-accelerated AV1 decoder.
pub fn supports_av1_hardware_decoder() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        // SAFETY: VTIsHardwareDecodeSupported is thread-safe and takes a 4CC codec type.
        let reported = unsafe { VTIsHardwareDecodeSupported(u32::from_be_bytes(*b"av01")) != 0 };
        if !reported {
            return false;
        }
        // Virtualized macOS guests (e.g. CI VMs) can report `true` from VTIsHardwareDecodeSupported
        // yet fail with -12906 (kVTCouldNotFindVideoDecoderErr) when creating the hardware session.
        build_probe_av1c(false)
            .and_then(|av1c| DecodeSession::new_av1(&av1c, 1920, 1080, false))
            .is_ok()
    })
}

pub(super) fn create_av1_format_description(
    av1c: &[u8],
    width: u16,
    height: u16,
    hdr: bool,
) -> Result<Owned> {
    let atoms = CFDictionary::from_CFType_pairs(&[(
        CFString::new("av1C"),
        CFData::from_buffer(av1c).as_CFType(),
    )]);
    let mut pairs = vec![(
        // SAFETY: Process-lifetime CoreMedia constant.
        unsafe {
            CFString::wrap_under_get_rule(
                kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
            )
        },
        atoms.as_CFType(),
    )];
    if hdr {
        pairs.extend(hdr_color_extension_pairs());
    }
    let extensions = CFDictionary::from_CFType_pairs(&pairs);
    Owned::create("Creating the AV1 video format", |out| {
        // SAFETY: `extensions` is a valid CFDictionary retained through the call.
        unsafe {
            CMVideoFormatDescriptionCreate(
                null(),
                u32::from_be_bytes(*b"av01"),
                i32::from(width),
                i32::from(height),
                extensions.as_CFTypeRef().cast(),
                out,
            )
        }
    })
}

/// Bounded pool of boxed AVCC/HVCC sample scratch buffers recycled directly from
/// CoreMedia's `CMBlockBufferCustomBlockSource::free_block` callback so steady-state
/// H.264/HEVC decoding performs zero heap allocations and zero `CMBlockBuffer` copies.
#[derive(Default)]
pub(super) struct SamplePool {
    // Intentionally stores `Box<PooledBuffer>` so the boxed `ref_con` allocation itself is
    // reused across `Box::into_raw` / `Box::from_raw` without per-frame heap allocations.
    #[allow(clippy::vec_box)]
    buffers: Mutex<Vec<Box<PooledBuffer>>>,
}

impl SamplePool {
    pub(super) fn take(self: &Arc<Self>, capacity_hint: usize) -> Box<PooledBuffer> {
        let reused = self
            .buffers
            .lock()
            .ok()
            .and_then(|mut buffers| buffers.pop());
        if let Some(mut buf) = reused {
            buf.data.clear();
            if buf.data.capacity() < capacity_hint {
                buf.data.reserve(capacity_hint);
            }
            return buf;
        }
        Box::new(PooledBuffer {
            data: Vec::with_capacity(capacity_hint),
            pool: Arc::downgrade(self),
        })
    }

    fn put(&self, mut buf: Box<PooledBuffer>) {
        buf.data.clear();
        if buf.data.capacity() > MAX_POOLED_SAMPLE_CAPACITY {
            return;
        }
        if let Ok(mut buffers) = self.buffers.lock()
            && buffers.len() < MAX_POOLED_SAMPLE_BUFFERS
        {
            buffers.push(buf);
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.buffers.lock().map_or(0, |buffers| buffers.len())
    }
}

pub(super) struct PooledBuffer {
    pub(super) data: Vec<u8>,
    pool: Weak<SamplePool>,
}

impl PooledBuffer {
    pub(super) fn recycle(self: Box<Self>) {
        if let Some(pool) = self.pool.upgrade() {
            pool.put(self);
        }
    }
}

extern "C" fn free_pooled_block(
    ref_con: *mut c_void,
    _doomed_memory_block: *mut c_void,
    _size_in_bytes: usize,
) {
    if !ref_con.is_null() {
        // SAFETY: `ref_con` came from `Box::into_raw(buf)` in `create_pooled_block_buffer`
        // and ownership transferred to CoreMedia only when `CMBlockBufferCreateWithMemoryBlock`
        // returned 0. `SamplePool::put` never panics across the FFI boundary.
        let buf = unsafe { Box::from_raw(ref_con.cast::<PooledBuffer>()) };
        buf.recycle();
    }
}

extern "C" fn free_arc_slice_block(
    ref_con: *mut c_void,
    _doomed_memory_block: *mut c_void,
    _size_in_bytes: usize,
) {
    if !ref_con.is_null() {
        // SAFETY: `ref_con` came from `Box::into_raw(Box::new(bytes))` in
        // `create_arc_block_buffer` and ownership transferred to CoreMedia only when
        // `CMBlockBufferCreateWithMemoryBlock` returned 0.
        unsafe { drop(Box::from_raw(ref_con.cast::<Arc<[u8]>>())) };
    }
}

/// Wraps a `PooledBuffer` in a zero-copy `CMBlockBuffer` backed directly by `buf.data`.
/// When CoreMedia releases the `CMBlockBuffer`, `free_pooled_block` returns `buf` to its pool.
pub(super) fn create_pooled_block_buffer(buf: Box<PooledBuffer>) -> Result<(Owned, usize)> {
    let len = buf.data.len();
    if len == 0 {
        buf.recycle();
        bail!("Empty compressed video sample.");
    }
    let raw = Box::into_raw(buf);
    // SAFETY: `raw` is exclusively owned here and `data` is non-empty, so `as_mut_ptr`
    // is non-null and valid for `len` bytes until CoreMedia invokes `free_pooled_block`.
    let memory = unsafe { (*raw).data.as_mut_ptr().cast::<c_void>() };
    let source = CMBlockBufferCustomBlockSource {
        version: CM_BLOCK_BUFFER_CUSTOM_BLOCK_SOURCE_VERSION,
        allocate_block: None,
        free_block: Some(free_pooled_block),
        ref_con: raw.cast::<c_void>(),
    };
    let mut out = null();
    // SAFETY: `memory` points to `len` valid bytes owned by `raw`. CoreMedia copies the
    // fields of `source` before returning and assumes ownership of `raw` only on status 0.
    let status = unsafe {
        CMBlockBufferCreateWithMemoryBlock(
            null(),
            memory,
            len,
            null(),
            &source,
            0,
            len,
            0,
            &mut out,
        )
    };
    if status != 0 || out.is_null() {
        // SAFETY: CoreMedia did not take ownership of `raw`, so reclaim and recycle it.
        unsafe { Box::from_raw(raw) }.recycle();
        check(status, "Wrapping a compressed video sample")?;
        bail!("Wrapping a compressed video sample returned no object.");
    }
    Ok((Owned(out), len))
}

/// Wraps an `Arc<[u8]>` in a zero-copy `CMBlockBuffer` without copying the compressed payload.
/// CoreMedia holds one `Arc` refcount until `free_arc_slice_block` runs on final release.
pub(super) fn create_arc_block_buffer(bytes: Arc<[u8]>) -> Result<(Owned, usize)> {
    let len = bytes.len();
    ensure!(len > 0, "Empty compressed video sample.");
    let raw = Box::into_raw(Box::new(bytes));
    // SAFETY: `raw` is exclusively owned here and its `Arc<[u8]>` is non-empty.
    // VideoToolbox only reads compressed bitstream bytes; the mutable pointer type is
    // solely an artifact of CoreMedia's C API signature.
    let memory = unsafe { (*raw).as_ptr().cast_mut().cast::<c_void>() };
    let source = CMBlockBufferCustomBlockSource {
        version: CM_BLOCK_BUFFER_CUSTOM_BLOCK_SOURCE_VERSION,
        allocate_block: None,
        free_block: Some(free_arc_slice_block),
        ref_con: raw.cast::<c_void>(),
    };
    let mut out = null();
    // SAFETY: `memory` points to `len` valid bytes kept alive by `raw`. CoreMedia copies
    // the fields of `source` before returning and assumes ownership of `raw` only on status 0.
    let status = unsafe {
        CMBlockBufferCreateWithMemoryBlock(
            null(),
            memory,
            len,
            null(),
            &source,
            0,
            len,
            0,
            &mut out,
        )
    };
    if status != 0 || out.is_null() {
        // SAFETY: CoreMedia did not take ownership of `raw`, so drop it here.
        unsafe { drop(Box::from_raw(raw)) };
        check(status, "Wrapping a compressed video sample")?;
        bail!("Wrapping a compressed video sample returned no object.");
    }
    Ok((Owned(out), len))
}

#[derive(Default)]
struct AsyncDecodeState {
    completed: Mutex<VecDeque<Result<CVPixelBuffer>>>,
}

pub(super) struct DecodeSession {
    session: Owned,
    description: Owned,
    // Declared after `session` so it outlives the VTDecompressionSession on drop.
    // Held via `Arc` so moving `DecodeSession` never retags the callback context pointer.
    state: Arc<AsyncDecodeState>,
}

impl DecodeSession {
    fn new(codec: Codec, parameters: &[Vec<u8>], hdr: bool) -> Result<Self> {
        let reference = parameters
            .iter()
            .map(|nal| nal.as_ptr())
            .collect::<Vec<_>>();
        let sizes = parameters.iter().map(Vec::len).collect::<Vec<_>>();
        let hdr_extensions = (hdr && codec == Codec::Hevc)
            .then(|| CFDictionary::from_CFType_pairs(&hdr_color_extension_pairs()));
        let description = Owned::create("Creating the video format", |out| {
            // SAFETY: Both arrays have one valid entry per parameter and live through the call.
            unsafe {
                match codec {
                    Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        null(),
                        reference.len(),
                        reference.as_ptr(),
                        sizes.as_ptr(),
                        4,
                        out,
                    ),
                    Codec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                        null(),
                        reference.len(),
                        reference.as_ptr(),
                        sizes.as_ptr(),
                        4,
                        hdr_extensions
                            .as_ref()
                            .map_or(null(), |dict| dict.as_CFTypeRef().cast()),
                        out,
                    ),
                    Codec::Av1 => {
                        debug_assert!(false, "AV1 uses DecodeSession::new_av1");
                        -1
                    }
                }
            }
        })?;
        Self::from_description(description, hdr)
    }

    pub(super) fn new_av1(av1c: &[u8], width: u16, height: u16, hdr: bool) -> Result<Self> {
        let description = create_av1_format_description(av1c, width, height, hdr)?;
        Self::from_description(description, hdr)
    }

    fn from_description(description: Owned, hdr: bool) -> Result<Self> {
        let iosurface = CFDictionary::<CFString, CFType>::from_CFType_pairs(&[]);
        let required_hardware =
            // SAFETY: This constant is a process-lifetime Core Foundation string.
            unsafe { CFString::wrap_under_get_rule(kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder) };
        let hardware = CFDictionary::from_CFType_pairs(&[(
            required_hardware,
            CFBoolean::true_value().as_CFType(),
        )]);
        let pixel_format = if hdr {
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
        } else {
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        };
        let attrs = CFDictionary::<CFString, CFType>::from_CFType_pairs(&[
            (
                CVPixelBufferKeys::PixelFormatType.into(),
                CFNumber::from(i64::from(pixel_format)).as_CFType(),
            ),
            (
                CVPixelBufferKeys::MetalCompatibility.into(),
                CFBoolean::true_value().as_CFType(),
            ),
            (
                CVPixelBufferKeys::IOSurfaceProperties.into(),
                iosurface.as_CFType(),
            ),
        ]);
        let state = Arc::new(AsyncDecodeState::default());
        let callbacks = DecodeCallbacks {
            callback: decoded,
            context: Arc::as_ptr(&state).cast_mut().cast::<c_void>(),
        };
        let result = Self {
            session: Owned::create("Opening the hardware video decoder", |out| {
                // SAFETY: VideoToolbox copies the callback record and retains its configuration.
                // `state` stays alive until after `VTDecompressionSessionInvalidate` in `Drop`.
                unsafe {
                    VTDecompressionSessionCreate(
                        null(),
                        description.0,
                        hardware.as_CFTypeRef().cast(),
                        attrs.as_CFTypeRef().cast(),
                        &callbacks,
                        out,
                    )
                }
            })?,
            description,
            state,
        };
        // SAFETY: The session and property values are live for the calls.
        // Note: Apple's VTDecompressionProperties.h explicitly warns that setting both
        // `kVTDecompressionPropertyKey_RealTime` and
        // `kVTDecompressionPropertyKey_MaximizePowerEfficiency` is unsupported and causes
        // undefined behavior. `MaximizePowerEfficiency` defaults to NULL (false), so we
        // set `RealTime = true` alone.
        unsafe {
            let _ = VTSessionSetProperty(
                result.session.0,
                kVTDecompressionPropertyKey_RealTime,
                CFBoolean::true_value().as_CFTypeRef().cast(),
            );
            // Best-effort output pool sizing so CoreVideo avoids IOSurface reallocation
            // churn while decoded surfaces are held in PresentQueue and Metal presentation.
            let min_buffers = CFNumber::from(OUTPUT_POOL_MIN_BUFFER_COUNT);
            let _ = VTSessionSetProperty(
                result.session.0,
                kVTDecompressionPropertyKey_OutputPoolRequestedMinimumBufferCount,
                min_buffers.as_CFTypeRef().cast(),
            );
        }
        Ok(result)
    }

    fn submit_async(&self, block: Owned, length: usize, timestamp: u64) -> Result<()> {
        let timing = Timing {
            duration: Time::INVALID,
            presentation: Time::ticks(i64::try_from(timestamp)?),
            decode: Time::INVALID,
        };
        let sample = Owned::create("Creating a compressed video sample", |out| {
            // SAFETY: The sample retains its block and format. Timing and size are copied.
            unsafe {
                CMSampleBufferCreateReady(
                    null(),
                    block.0,
                    self.description.0,
                    1,
                    1,
                    &timing,
                    1,
                    &length,
                    out,
                )
            }
        })?;
        // SAFETY: `VT_DECODE_FRAME_ENABLE_ASYNCHRONOUS_DECOMPRESSION` allows VideoToolbox
        // to decode asynchronously while retaining `sample.0` (and its zero-copy `block.0`)
        // until decode completes; `kVTDecodeFrame_EnableTemporalProcessing` stays clear so
        // frames are never delayed for reordering. Callback state is owned by `self.state`.
        let status = unsafe {
            VTDecompressionSessionDecodeFrame(
                self.session.0,
                sample.0,
                VT_DECODE_FRAME_ENABLE_ASYNCHRONOUS_DECOMPRESSION,
                null_mut(),
                null_mut(),
            )
        };
        check(status, "Submitting a compressed video frame")
    }

    fn wait_for_asynchronous_frames(&self) -> Result<()> {
        // SAFETY: `self.session` is valid and `self.state` outlives any running callbacks.
        check(
            unsafe { VTDecompressionSessionWaitForAsynchronousFrames(self.session.0) },
            "Waiting for asynchronous video frames",
        )
    }

    fn try_recv_decoded(&self) -> Result<Option<VideoFrame>> {
        let next = self
            .state
            .completed
            .lock()
            .map_err(|_| anyhow!("Hardware video decoder callback state was poisoned."))?
            .pop_front();
        let Some(surface) = next.transpose()? else {
            return Ok(None);
        };
        validate_surface(surface).map(Some)
    }

    fn flush(&self) -> Result<Vec<VideoFrame>> {
        self.wait_for_asynchronous_frames()?;
        let mut drained = Vec::new();
        while let Some(frame) = self.try_recv_decoded()? {
            drained.push(frame);
        }
        Ok(drained)
    }

    fn decode_block(
        &self,
        block: Owned,
        length: usize,
        timestamp: u64,
    ) -> Result<Option<VideoFrame>> {
        self.submit_async(block, length, timestamp)?;
        self.wait_for_asynchronous_frames()?;
        self.try_recv_decoded()
    }
}

impl Drop for DecodeSession {
    fn drop(&mut self) {
        // SAFETY: Drain all in-flight asynchronous callbacks and invalidate the session
        // before `self.session` is released and before `self.state` is dropped.
        unsafe {
            let _ = VTDecompressionSessionWaitForAsynchronousFrames(self.session.0);
            VTDecompressionSessionInvalidate(self.session.0);
        }
    }
}

fn validate_surface(surface: CVPixelBuffer) -> Result<VideoFrame> {
    let width = u32::try_from(surface.width())?;
    let height = u32::try_from(surface.height())?;
    ensure!(
        Format::supports_dimensions(width, height),
        "Unsupported decoded video dimensions."
    );
    let pixel_format = surface.pixel_format();
    ensure!(
        [
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
        ]
        .contains(&pixel_format),
        "VideoToolbox did not return a GPU-compatible NV12/P010 surface ({pixel_format:#x}).",
    );
    Ok(VideoFrame {
        surface,
        width,
        height,
    })
}

extern "C" fn decoded(
    context: *mut c_void,
    _source: *mut c_void,
    status: i32,
    _info_flags: u32,
    image: Ref,
    _presentation: Time,
    _duration: Time,
) {
    // SAFETY: `DecodeSession` keeps `self.state` alive until after
    // `VTDecompressionSessionWaitForAsynchronousFrames` and `VTDecompressionSessionInvalidate`.
    let Some(state) = (unsafe { context.cast::<AsyncDecodeState>().as_ref() }) else {
        return;
    };
    let item = if status != 0 {
        Some(Err(anyhow!(
            "Hardware video decoder returned status {status}."
        )))
    } else if image.is_null() {
        None
    } else {
        // SAFETY: Retain the borrowed CVPixelBuffer before returning from the callback so
        // Core Video keeps it alive until the GPU is done with it.
        unsafe { CVPixelBuffer::from_raw_borrowed(image.cast_mut()) }.map(Ok)
    };
    if let Some(item) = item
        && let Ok(mut completed) = state.completed.lock()
    {
        completed.push_back(item);
    }
}

#[derive(Default)]
pub struct Decoder {
    // Declared before `sample_pool` so `DecodeSession::drop` drains VT and releases all
    // outstanding zero-copy CMBlockBuffers before the pool drops.
    session: Option<DecodeSession>,
    codec: Option<Codec>,
    hdr: bool,
    format: Option<Format>,
    parameters: Vec<Vec<u8>>,
    av1c: Vec<u8>,
    sample_pool: Arc<SamplePool>,
}

impl Decoder {
    /// Creates a decoder pre-configured with negotiated stream format metadata (dimensions + HDR).
    pub fn with_format(format: Format) -> Self {
        Self {
            hdr: format.hdr,
            format: Some(format),
            ..Self::default()
        }
    }

    pub fn decode(&mut self, frame: &ReceivedFrame) -> Result<Option<VideoFrame>> {
        let Some((block, length)) = self.prepare_frame(frame)? else {
            return Ok(None);
        };
        self.session
            .as_ref()
            .context("The hardware decoder is unavailable.")?
            .decode_block(block, length, frame.rtp_timestamp)
    }

    /// Submits a frame to VideoToolbox asynchronously without blocking on completion.
    /// Pair with `try_recv_decoded()` while more frames are queued and `flush()` when idle
    /// so the final frame before a static screen is never held waiting for the next packet.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn submit_async(&mut self, frame: &ReceivedFrame) -> Result<()> {
        let Some((block, length)) = self.prepare_frame(frame)? else {
            return Ok(());
        };
        self.session
            .as_ref()
            .context("The hardware decoder is unavailable.")?
            .submit_async(block, length, frame.rtp_timestamp)
    }

    /// Pops one completed frame from the asynchronous VideoToolbox callback queue without blocking.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn try_recv_decoded(&mut self) -> Result<Option<VideoFrame>> {
        let Some(session) = self.session.as_ref() else {
            return Ok(None);
        };
        session.try_recv_decoded()
    }

    /// Waits for all in-flight asynchronous VideoToolbox frames and returns them in order.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let Some(session) = self.session.as_ref() else {
            return Ok(Vec::new());
        };
        session.flush()
    }

    #[cfg(test)]
    pub(super) fn pooled_sample_count(&self) -> usize {
        self.sample_pool.len()
    }

    fn prepare_frame(&mut self, frame: &ReceivedFrame) -> Result<Option<(Owned, usize)>> {
        if frame.codec == Codec::Av1 {
            return self.prepare_av1_frame(frame);
        }
        let mut parameters = [None, None, None];
        let mut picture = false;
        let mut keyframe = false;
        let mut sample = self.sample_pool.take(frame.bytes.len().saturating_add(16));
        for nal in nal_units(&frame.bytes) {
            let (index, video, idr) = match frame.codec {
                Codec::H264 => match nal[0] & 0x1f {
                    7 => (Some(0), false, false),
                    8 => (Some(1), false, false),
                    kind @ 1..=5 => (None, true, kind == 5),
                    _ => (None, false, false),
                },
                Codec::Hevc => match (nal[0] >> 1) & 0x3f {
                    kind @ 32..=34 => (Some(usize::from(kind - 32)), false, false),
                    kind @ 0..=31 => (None, true, matches!(kind, 19..=21)),
                    _ => (None, false, false),
                },
                Codec::Av1 => unreachable!(),
            };
            if let Some(index) = index {
                parameters[index] = Some(nal);
            } else {
                sample
                    .data
                    .extend_from_slice(&u32::try_from(nal.len())?.to_be_bytes());
                sample.data.extend_from_slice(nal);
            }
            picture |= video;
            keyframe |= idr;
        }
        if !picture {
            sample.recycle();
            return Ok(None);
        }
        let count = match frame.codec {
            Codec::H264 => 2,
            Codec::Hevc => 3,
            Codec::Av1 => unreachable!(),
        };
        let complete = parameters[..count]
            .iter()
            .copied()
            .collect::<Option<Vec<_>>>();
        let hdr = frame.hdr && frame.codec == Codec::Hevc;
        if keyframe
            && let Some(complete) = complete
            && (self.codec != Some(frame.codec)
                || self.hdr != hdr
                || !self
                    .parameters
                    .iter()
                    .map(Vec::as_slice)
                    .eq(complete.iter().copied()))
        {
            let next = complete.into_iter().map(<[u8]>::to_vec).collect::<Vec<_>>();
            self.session = Some(DecodeSession::new(frame.codec, &next, hdr)?);
            self.codec = Some(frame.codec);
            self.hdr = hdr;
            self.parameters = next;
            self.av1c.clear();
        }
        if self.codec != Some(frame.codec) {
            sample.recycle();
            return Ok(None);
        }
        create_pooled_block_buffer(sample).map(Some)
    }

    fn prepare_av1_frame(&mut self, frame: &ReceivedFrame) -> Result<Option<(Owned, usize)>> {
        let is_keyframe = obu::inspect_av1(&frame.bytes)?;
        if is_keyframe {
            let seq = obu::extract_sequence_header(&frame.bytes)
                .context("AV1 keyframe is missing a sequence header OBU.")?;
            let av1c = obu::build_av1c(seq)?;
            if self.codec != Some(Codec::Av1) || self.hdr != frame.hdr || self.av1c != av1c {
                let format = self
                    .format
                    .context("AV1 decoding requires stream format metadata.")?;
                self.session = Some(DecodeSession::new_av1(
                    &av1c,
                    format.width,
                    format.height,
                    frame.hdr,
                )?);
                self.codec = Some(Codec::Av1);
                self.hdr = frame.hdr;
                self.av1c = av1c;
                self.parameters.clear();
            }
        }
        if self.codec != Some(Codec::Av1) {
            return Ok(None);
        }
        create_arc_block_buffer(Arc::clone(&frame.bytes)).map(Some)
    }
}
