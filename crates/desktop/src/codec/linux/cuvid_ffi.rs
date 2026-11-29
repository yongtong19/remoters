//! NVIDIA Video Codec SDK (CUVID / NVDEC) & CUDA External Memory C ABI definitions
//! for Linux x86_64/LP64 dynamic `dlopen` loading (`libcuda.so.1` + `libnvcuvid.so.1`).
//!
//! Deliberately dependency-free so all ABI layout assertions, NV12 buffer geometry math,
//! color-space parsing, and environment-toggle unit tests run on macOS as well as Linux.

#![allow(dead_code)]

use core::ffi::c_void;

use remoters_core::video::Codec;

pub const CU_SUCCESS: i32 = 0;

/// CUDA memory types for `CUDA_MEMCPY2D`.
pub const CU_MEMORYTYPE_DEVICE: u32 = 2;

/// CUDA external memory handle type matching `VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT`.
pub const CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD: u32 = 1;

/// `cudaVideoCodec` enum values from `cuviddec.h`.
pub const CUDA_VIDEO_CODEC_H264: u32 = 4;
pub const CUDA_VIDEO_CODEC_HEVC: u32 = 8;
pub const CUDA_VIDEO_CODEC_AV1: u32 = 11;

/// `cudaVideoChromaFormat` enum values from `cuviddec.h`.
pub const CUDA_VIDEO_CHROMA_420: u32 = 1;

/// `cudaVideoSurfaceFormat` enum values from `cuviddec.h`.
pub const CUDA_VIDEO_SURFACE_FORMAT_NV12: u32 = 0;

/// `cudaVideoDeinterlaceMode` enum values from `cuviddec.h`.
pub const CUDA_VIDEO_DEINTERLACE_WEAVE: u32 = 0;

/// `cudaVideoCreateFlags` enum values from `cuviddec.h`.
pub const CUDA_VIDEO_CREATE_PREFER_CUVID: u32 = 4;

/// `CUvideopacketflags` bitmask values from `nvcuvid.h`.
pub const CUVID_PKT_ENDOFSTREAM: u64 = 0x01;
pub const CUVID_PKT_TIMESTAMP: u64 = 0x02;
pub const CUVID_PKT_DISCONTINUITY: u64 = 0x04;
pub const CUVID_PKT_ENDOFPICTURE: u64 = 0x08;

/// Alignment constants shared with GPUI's Vulkan `LinuxGpuDevice::create_nv12_surface`.
pub const NV12_ROW_PITCH_ALIGNMENT: u32 = 256;
pub const NV12_PLANE_OFFSET_ALIGNMENT: u64 = 4096;
pub const NV12_BUFFER_SIZE_ALIGNMENT: u64 = 65_536;

/// Color space IDs matching `vendor/gpui/src/platform/blade/linux_surface.rs`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum LinuxColorSpace {
    #[default]
    Bt709 = 0,
    Bt601 = 1,
    Bt2020 = 2,
}

impl LinuxColorSpace {
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Maps `remoters_core::video::Codec` to CUVID `cudaVideoCodec`.
pub const fn codec_to_cuvid(codec: Codec) -> u32 {
    match codec {
        Codec::H264 => CUDA_VIDEO_CODEC_H264,
        Codec::Hevc => CUDA_VIDEO_CODEC_HEVC,
        Codec::Av1 => CUDA_VIDEO_CODEC_AV1,
    }
}

/// Returns whether CUVID's parser expects Annex-B start codes (`bAnnexb = 1`) for `codec`.
/// H.264 and HEVC streams are Annex-B; AV1 streams are raw length-delimited OBU access units.
pub const fn codec_uses_annex_b(codec: Codec) -> bool {
    matches!(codec, Codec::H264 | Codec::Hevc)
}

/// Decodes `CUVIDEOFORMAT::video_signal_description` into `(LinuxColorSpace, is_full_range)`.
///
/// Per `nvcuvid.h`:
/// - `video_format_flags` bit 3 (`0x08`) is `video_full_range_flag`.
/// - `matrix_coefficients`: `1` = BT.709, `5`/`6` = BT.601, `9`/`10` = BT.2020 NCL/CL.
pub const fn decode_cuvid_color_info(
    video_format_flags: u8,
    matrix_coefficients: u8,
) -> (LinuxColorSpace, bool) {
    let full_range = (video_format_flags & 0x08) != 0;
    let color_space = match matrix_coefficients {
        5 | 6 => LinuxColorSpace::Bt601,
        9 | 10 => LinuxColorSpace::Bt2020,
        _ => LinuxColorSpace::Bt709,
    };
    (color_space, full_range)
}

/// Computes exact Vulkan/CUDA aligned NV12 staging buffer layout matching GPUI's `LinuxSurface`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Nv12BufferLayout {
    pub width: u32,
    pub height: u32,
    pub uv_width: u32,
    pub uv_height: u32,
    pub y_pitch: u32,
    pub uv_offset: u64,
    pub uv_pitch: u32,
    pub total_size: u64,
}

pub const fn align_up_u32(value: u32, align: u32) -> u32 {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

pub const fn align_up_u64(value: u64, align: u64) -> u64 {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

impl Nv12BufferLayout {
    pub fn compute(width: u32, height: u32) -> Option<Self> {
        if width < 2 || height < 2 || width > 16_384 || height > 16_384 {
            return None;
        }
        let y_pitch = align_up_u32(width, NV12_ROW_PITCH_ALIGNMENT);
        let uv_width = width.div_ceil(2);
        let uv_height = height.div_ceil(2);
        let uv_pitch = align_up_u32(uv_width.checked_mul(2)?, NV12_ROW_PITCH_ALIGNMENT);
        let y_bytes = u64::from(y_pitch).checked_mul(u64::from(height))?;
        let uv_offset = align_up_u64(y_bytes, NV12_PLANE_OFFSET_ALIGNMENT);
        let uv_bytes = u64::from(uv_pitch).checked_mul(u64::from(uv_height))?;
        let total_size = align_up_u64(uv_offset.checked_add(uv_bytes)?, NV12_BUFFER_SIZE_ALIGNMENT);
        Some(Self {
            width,
            height,
            uv_width,
            uv_height,
            y_pitch,
            uv_offset,
            uv_pitch,
            total_size,
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CuvidRectI32 {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CuvidRectI16 {
    pub left: i16,
    pub top: i16,
    pub right: i16,
    pub bottom: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CuvidDecodeCaps {
    pub codec_type: u32,
    pub chroma_format: u32,
    pub bit_depth_minus8: u32,
    pub reserved1: [u32; 3],
    pub is_supported: u8,
    pub num_nvdecs: u8,
    pub output_format_mask: u16,
    pub max_width: u32,
    pub max_height: u32,
    pub max_mb_count: u32,
    pub min_width: u16,
    pub min_height: u16,
    pub is_histogram_supported: u8,
    pub counter_bit_depth: u8,
    pub max_histogram_bins: u16,
    pub reserved3: [u32; 10],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CuvidVideoFormat {
    pub codec: u32,
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub progressive_sequence: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub min_num_decode_surfaces: u8,
    pub coded_width: u32,
    pub coded_height: u32,
    pub display_area: CuvidRectI32,
    pub chroma_format: u32,
    pub bitrate: u32,
    pub display_aspect_x: i32,
    pub display_aspect_y: i32,
    pub video_format_flags: u8,
    pub color_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub seqhdr_data_length: u32,
}

impl CuvidVideoFormat {
    /// Returns the even-aligned visible display dimensions derived from `display_area`
    /// (falling back to `coded_width`/`coded_height` when `display_area` is unset).
    pub fn target_dimensions(&self) -> (u32, u32) {
        let disp_w = (self.display_area.right - self.display_area.left).max(0) as u32;
        let disp_h = (self.display_area.bottom - self.display_area.top).max(0) as u32;
        let w = if disp_w >= 2 {
            disp_w
        } else {
            self.coded_width
        };
        let h = if disp_h >= 2 {
            disp_h
        } else {
            self.coded_height
        };
        ((w + 1) & !1, (h + 1) & !1)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CuvidDecodeCreateInfo {
    pub ul_width: u64,
    pub ul_height: u64,
    pub ul_num_decode_surfaces: u64,
    pub codec_type: u32,
    pub chroma_format: u32,
    pub ul_creation_flags: u64,
    pub bit_depth_minus8: u64,
    pub ul_intra_decode_only: u64,
    pub ul_max_width: u64,
    pub ul_max_height: u64,
    pub reserved1: u64,
    pub display_area: CuvidRectI16,
    pub output_format: u32,
    pub deinterlace_mode: u32,
    pub ul_target_width: u64,
    pub ul_target_height: u64,
    pub ul_num_output_surfaces: u64,
    pub vid_lock: *mut c_void,
    pub target_rect: CuvidRectI16,
    pub enable_histogram: u64,
    pub reserved2: [u64; 4],
}

pub type PfnVidSequenceCallback =
    unsafe extern "C" fn(user_data: *mut c_void, format: *mut CuvidVideoFormat) -> i32;
pub type PfnVidDecodeCallback =
    unsafe extern "C" fn(user_data: *mut c_void, pic_params: *mut c_void) -> i32;
pub type PfnVidDisplayCallback =
    unsafe extern "C" fn(user_data: *mut c_void, disp_info: *mut CuvidParserDispInfo) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CuvidParserParams {
    pub codec_type: u32,
    pub ul_max_num_decode_surfaces: u32,
    pub ul_clock_rate: u32,
    pub ul_error_threshold: u32,
    pub ul_max_display_delay: u32,
    pub b_annexb_flags: u32,
    pub u_reserved1: [u32; 4],
    pub p_user_data: *mut c_void,
    pub pfn_sequence_callback: Option<PfnVidSequenceCallback>,
    pub pfn_decode_picture: Option<PfnVidDecodeCallback>,
    pub pfn_display_picture: Option<PfnVidDisplayCallback>,
    pub pfn_get_operating_point: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>,
    pub pfn_get_sei_msg: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>,
    pub pv_reserved2: [*mut c_void; 5],
    pub p_ext_video_info: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CuvidSourceDataPacket {
    pub flags: u64,
    pub payload_size: u64,
    pub payload: *const u8,
    pub timestamp: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CuvidParserDispInfo {
    pub picture_index: i32,
    pub progressive_frame: i32,
    pub top_field_first: i32,
    pub repeat_first_field: i32,
    pub timestamp: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CuvidProcParams {
    pub progressive_frame: i32,
    pub second_field: i32,
    pub top_field_first: i32,
    pub unpaired_field: i32,
    pub reserved_flags: u32,
    pub reserved_zero: u32,
    pub raw_input_dptr: u64,
    pub raw_input_pitch: u32,
    pub raw_input_format: u32,
    pub raw_output_dptr: u64,
    pub raw_output_pitch: u32,
    pub reserved1: u32,
    pub output_stream: *mut c_void,
    pub reserved: [u32; 46],
    pub histogram_dptr: *mut u64,
    pub reserved2: [*mut c_void; 1],
}

/// `CUDA_EXTERNAL_MEMORY_HANDLE_DESC` (LP64 Linux ABI).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CudaExternalMemoryHandleDesc {
    pub handle_type: u32,
    pub _pad0: u32,
    pub fd: i32,
    pub _handle_union_pad: [u32; 3],
    pub size: u64,
    pub flags: u32,
    pub reserved: [u32; 16],
    pub _pad1: u32,
}

/// `CUDA_EXTERNAL_MEMORY_BUFFER_DESC` (LP64 Linux ABI).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CudaExternalMemoryBufferDesc {
    pub offset: u64,
    pub size: u64,
    pub flags: u32,
    pub reserved: [u32; 16],
    pub _pad: u32,
}

/// `CUDA_MEMCPY2D_v2` (LP64 Linux ABI).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CudaMemcpy2d {
    pub src_x_in_bytes: usize,
    pub src_y: usize,
    pub src_memory_type: u32,
    pub _pad0: u32,
    pub src_host: *const c_void,
    pub src_device: u64,
    pub src_array: *mut c_void,
    pub src_pitch: usize,
    pub dst_x_in_bytes: usize,
    pub dst_y: usize,
    pub dst_memory_type: u32,
    pub _pad1: u32,
    pub dst_host: *mut c_void,
    pub dst_device: u64,
    pub dst_array: *mut c_void,
    pub dst_pitch: usize,
    pub width_in_bytes: usize,
    pub height: usize,
}

#[cfg(test)]
mod tests {
    use core::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn cuvid_and_cuda_external_memory_abi_layouts_match_lp64() {
        assert_eq!(size_of::<CuvidDecodeCaps>(), 88);
        assert_eq!(offset_of!(CuvidDecodeCaps, is_supported), 24);
        assert_eq!(offset_of!(CuvidDecodeCaps, output_format_mask), 26);
        assert_eq!(offset_of!(CuvidDecodeCaps, max_width), 28);
        assert_eq!(offset_of!(CuvidDecodeCaps, max_height), 32);

        assert_eq!(size_of::<CuvidVideoFormat>(), 64);
        assert_eq!(offset_of!(CuvidVideoFormat, coded_width), 16);
        assert_eq!(offset_of!(CuvidVideoFormat, display_area), 24);
        assert_eq!(offset_of!(CuvidVideoFormat, chroma_format), 40);
        assert_eq!(offset_of!(CuvidVideoFormat, video_format_flags), 56);
        assert_eq!(offset_of!(CuvidVideoFormat, matrix_coefficients), 59);

        assert_eq!(size_of::<CuvidDecodeCreateInfo>(), 176);
        assert_eq!(offset_of!(CuvidDecodeCreateInfo, codec_type), 24);
        assert_eq!(offset_of!(CuvidDecodeCreateInfo, ul_creation_flags), 32);
        assert_eq!(offset_of!(CuvidDecodeCreateInfo, display_area), 80);
        assert_eq!(offset_of!(CuvidDecodeCreateInfo, output_format), 88);
        assert_eq!(offset_of!(CuvidDecodeCreateInfo, ul_target_width), 96);
        assert_eq!(offset_of!(CuvidDecodeCreateInfo, vid_lock), 120);
        assert_eq!(offset_of!(CuvidDecodeCreateInfo, target_rect), 128);

        assert_eq!(size_of::<CuvidParserParams>(), 136);
        assert_eq!(offset_of!(CuvidParserParams, ul_max_display_delay), 16);
        assert_eq!(offset_of!(CuvidParserParams, b_annexb_flags), 20);
        assert_eq!(offset_of!(CuvidParserParams, p_user_data), 40);
        assert_eq!(offset_of!(CuvidParserParams, pfn_sequence_callback), 48);
        assert_eq!(offset_of!(CuvidParserParams, pfn_decode_picture), 56);
        assert_eq!(offset_of!(CuvidParserParams, pfn_display_picture), 64);
        assert_eq!(offset_of!(CuvidParserParams, p_ext_video_info), 128);

        assert_eq!(size_of::<CuvidSourceDataPacket>(), 32);
        assert_eq!(offset_of!(CuvidSourceDataPacket, payload), 16);
        assert_eq!(offset_of!(CuvidSourceDataPacket, timestamp), 24);

        assert_eq!(size_of::<CuvidParserDispInfo>(), 24);
        assert_eq!(offset_of!(CuvidParserDispInfo, timestamp), 16);

        assert_eq!(size_of::<CuvidProcParams>(), 264);
        assert_eq!(offset_of!(CuvidProcParams, raw_input_dptr), 24);
        assert_eq!(offset_of!(CuvidProcParams, output_stream), 56);
        assert_eq!(offset_of!(CuvidProcParams, histogram_dptr), 248);

        assert_eq!(size_of::<CudaExternalMemoryHandleDesc>(), 104);
        assert_eq!(offset_of!(CudaExternalMemoryHandleDesc, fd), 8);
        assert_eq!(offset_of!(CudaExternalMemoryHandleDesc, size), 24);
        assert_eq!(offset_of!(CudaExternalMemoryHandleDesc, flags), 32);

        assert_eq!(size_of::<CudaExternalMemoryBufferDesc>(), 88);
        assert_eq!(offset_of!(CudaExternalMemoryBufferDesc, offset), 0);
        assert_eq!(offset_of!(CudaExternalMemoryBufferDesc, size), 8);
        assert_eq!(offset_of!(CudaExternalMemoryBufferDesc, flags), 16);

        assert_eq!(size_of::<CudaMemcpy2d>(), 128);
        assert_eq!(offset_of!(CudaMemcpy2d, src_device), 32);
        assert_eq!(offset_of!(CudaMemcpy2d, dst_device), 88);
        assert_eq!(offset_of!(CudaMemcpy2d, width_in_bytes), 112);
        assert_eq!(offset_of!(CudaMemcpy2d, height), 120);
    }

    #[test]
    fn nv12_buffer_layout_aligns_pitches_offsets_and_total_size() {
        let hd = Nv12BufferLayout::compute(1920, 1080).unwrap();
        assert_eq!(hd.y_pitch, 2048);
        assert_eq!(hd.uv_width, 960);
        assert_eq!(hd.uv_height, 540);
        assert_eq!(hd.uv_pitch, 2048);
        assert_eq!(hd.uv_offset % NV12_PLANE_OFFSET_ALIGNMENT, 0);
        assert!(hd.uv_offset >= u64::from(hd.y_pitch) * 1080);
        assert_eq!(hd.total_size % NV12_BUFFER_SIZE_ALIGNMENT, 0);
        assert!(hd.total_size >= hd.uv_offset + u64::from(hd.uv_pitch) * 540);

        let uhd = Nv12BufferLayout::compute(3840, 2160).unwrap();
        assert_eq!(uhd.y_pitch, 3840);
        assert_eq!(uhd.uv_pitch, 3840);
        assert_eq!(uhd.total_size % NV12_BUFFER_SIZE_ALIGNMENT, 0);

        assert!(Nv12BufferLayout::compute(0, 1080).is_none());
        assert!(Nv12BufferLayout::compute(1920, 1).is_none());
        assert!(Nv12BufferLayout::compute(20_000, 1080).is_none());
    }

    #[test]
    fn decodes_cuvid_vui_color_space_and_range_flags() {
        // Studio BT.709 (default NVENC output)
        assert_eq!(
            decode_cuvid_color_info(0x00, 1),
            (LinuxColorSpace::Bt709, false)
        );
        // Full-range BT.709 (bit 3 = 0x08)
        assert_eq!(
            decode_cuvid_color_info(0x08, 1),
            (LinuxColorSpace::Bt709, true)
        );
        // Studio BT.601
        assert_eq!(
            decode_cuvid_color_info(0x05, 5),
            (LinuxColorSpace::Bt601, false)
        );
        assert_eq!(
            decode_cuvid_color_info(0x0d, 6),
            (LinuxColorSpace::Bt601, true)
        );
        // BT.2020
        assert_eq!(
            decode_cuvid_color_info(0x00, 9),
            (LinuxColorSpace::Bt2020, false)
        );
        // Unspecified matrix defaults cleanly to BT.709
        assert_eq!(
            decode_cuvid_color_info(0x00, 2),
            (LinuxColorSpace::Bt709, false)
        );
    }

    #[test]
    fn maps_codecs_and_annex_b_flags_correctly() {
        assert_eq!(codec_to_cuvid(Codec::H264), CUDA_VIDEO_CODEC_H264);
        assert_eq!(codec_to_cuvid(Codec::Hevc), CUDA_VIDEO_CODEC_HEVC);
        assert_eq!(codec_to_cuvid(Codec::Av1), CUDA_VIDEO_CODEC_AV1);
        assert!(codec_uses_annex_b(Codec::H264));
        assert!(codec_uses_annex_b(Codec::Hevc));
        assert!(!codec_uses_annex_b(Codec::Av1));
    }

    #[test]
    fn computes_even_target_dimensions_from_display_area_or_coded_size() {
        let mut fmt = CuvidVideoFormat {
            coded_width: 1920,
            coded_height: 1088,
            display_area: CuvidRectI32 {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            ..Default::default()
        };
        assert_eq!(fmt.target_dimensions(), (1920, 1080));

        fmt.display_area = CuvidRectI32::default();
        assert_eq!(fmt.target_dimensions(), (1920, 1088));
    }
}
