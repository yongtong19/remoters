//! AMD AMF 1.4.x / 1.5.x C ABI definitions, vtables, version negotiation,
//! UTF-16LE wide-string property tables, and pure rate-control / format-mapping
//! helpers.
//!
//! Kept completely free of Win32/D3D11 crate dependencies so ABI size/offset
//! assertions, version negotiation, and configuration unit tests run cleanly
//! cross-platform (including macOS/Linux via `rustc --edition 2024 --test -D
//! warnings crates/desktop/src/codec/windows/amf_ffi.rs`).

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::{c_char, c_void};

// ---------------------------------------------------------------------------
// Basic AMF Scalar Types (Windows x86_64 MSVC LLP64 ABI)
// ---------------------------------------------------------------------------

/// `amf_long` (`long` on Windows MSVC x86_64 LLP64 is 32-bit signed).
pub type AmfLong = i32;
pub type AmfBool = u8;
pub type AmfPts = i64;
pub type AmfResult = i32;

pub const AMF_FALSE: AmfBool = 0;
pub const AMF_TRUE: AmfBool = 1;

// ---------------------------------------------------------------------------
// AMF Version Encoding & Negotiation (core/Version.h)
// ---------------------------------------------------------------------------

pub const fn amf_make_full_version(major: u16, minor: u16, release: u16, build: u16) -> u64 {
    ((major as u64) << 48) | ((minor as u64) << 32) | ((release as u64) << 16) | (build as u64)
}

pub const fn amf_decode_version(packed: u64) -> (u16, u16, u16, u16) {
    (
        ((packed >> 48) & 0xffff) as u16,
        ((packed >> 32) & 0xffff) as u16,
        ((packed >> 16) & 0xffff) as u16,
        (packed & 0xffff) as u16,
    )
}

/// Minimum AMF runtime version supported by our 1.4.x C ABI bindings.
pub const AMF_MIN_REQUIRED_VERSION: u64 = amf_make_full_version(1, 4, 0, 0);
/// Minimum AMF runtime version with 10-bit P010 hardware encode support
/// (Adrenalin 23.30+ / AMF 1.4.32+).
pub const AMF_P010_MIN_VERSION: u64 = amf_make_full_version(1, 4, 32, 0);
/// Maximum AMF ABI version verified against official GPUOpen AMF headers
/// (1.4.x through 1.5.3 share identical vtables for all interfaces used here).
pub const AMF_MAX_TARGET_VERSION: u64 = amf_make_full_version(1, 5, 3, 0);

/// Negotiated AMF runtime version details returned by `AMFQueryVersion`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AmfApiVersion {
    pub major: u16,
    pub minor: u16,
    pub release: u16,
    pub build: u16,
    pub runtime_version: u64,
    pub init_version: u64,
    pub supports_p010: bool,
}

impl AmfApiVersion {
    /// Negotiates an ABI-compatible AMF initialization version from the packed
    /// 64-bit value reported by `AMFQueryVersion`.
    ///
    /// Requires major version 1 and minor >= 4 (AMF 1.4.0+). Clamps the version
    /// passed to `AMFInit` to `min(runtime_version, AMF_MAX_TARGET_VERSION)` so
    /// we never request a version newer than the installed `amfrt64.dll` nor an
    /// unverified future ABI.
    pub const fn negotiate(runtime_version: u64) -> Option<Self> {
        let (major, minor, release, build) = amf_decode_version(runtime_version);
        if major != 1 || minor < 4 {
            return None;
        }
        let init_version = if runtime_version <= AMF_MAX_TARGET_VERSION {
            runtime_version
        } else {
            AMF_MAX_TARGET_VERSION
        };
        Some(Self {
            major,
            minor,
            release,
            build,
            runtime_version,
            init_version,
            supports_p010: runtime_version >= AMF_P010_MIN_VERSION,
        })
    }

    pub fn display_string(&self) -> String {
        if self.build == 0 {
            format!("{}.{}.{}", self.major, self.minor, self.release)
        } else {
            format!(
                "{}.{}.{}.{}",
                self.major, self.minor, self.release, self.build
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Compile-Time UTF-16LE Null-Terminated Wide String Helper
// ---------------------------------------------------------------------------

/// Encodes an ASCII string literal into a fixed-size null-terminated UTF-16LE
/// array (`[u16; N]`) at compile time for zero-allocation AMF property calls.
pub const fn ascii_to_utf16_z<const N: usize>(s: &str) -> [u16; N] {
    let bytes = s.as_bytes();
    assert!(bytes.len() + 1 == N, "UTF-16 buffer length mismatch");
    let mut out = [0u16; N];
    let mut i = 0;
    while i < bytes.len() {
        assert!(bytes[i] < 0x80, "AMF property name must be ASCII");
        out[i] = bytes[i] as u16;
        i += 1;
    }
    out[bytes.len()] = 0;
    out
}

macro_rules! amf_wstr {
    ($name:ident, $lit:literal) => {
        pub const $name: [u16; $lit.len() + 1] = ascii_to_utf16_z::<{ $lit.len() + 1 }>($lit);
    };
}

// ---------------------------------------------------------------------------
// Per-Frame Telemetry & Encoder Configuration Helpers
// ---------------------------------------------------------------------------

/// Per-frame encoded output metadata captured from AMF output `AMFBuffer`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AmfFrameInfo {
    pub bytes: usize,
    pub is_keyframe: bool,
    pub output_data_type: i64,
    pub avg_qp: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AmfRateControlMode {
    Cbr,
    PeakVbr,
    LatencyVbr,
}

impl AmfRateControlMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cbr => "cbr",
            Self::PeakVbr => "vbr",
            Self::LatencyVbr => "lcvbr",
        }
    }

    pub const fn h264_enum(self) -> i64 {
        match self {
            Self::Cbr => AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR,
            Self::PeakVbr => AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_PEAK_CONSTRAINED_VBR,
            Self::LatencyVbr => AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_LATENCY_CONSTRAINED_VBR,
        }
    }

    pub const fn hevc_enum(self) -> i64 {
        match self {
            Self::Cbr => AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CBR,
            Self::PeakVbr => AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_PEAK_CONSTRAINED_VBR,
            Self::LatencyVbr => AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_LATENCY_CONSTRAINED_VBR,
        }
    }

    pub const fn av1_enum(self) -> i64 {
        match self {
            Self::Cbr => AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_CBR,
            Self::PeakVbr => AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_PEAK_CONSTRAINED_VBR,
            Self::LatencyVbr => AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_LATENCY_CONSTRAINED_VBR,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AmfQualityPreset {
    Speed,
    Balanced,
    Quality,
}

impl AmfQualityPreset {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Speed => "speed",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
        }
    }

    pub const fn h264_enum(self) -> i64 {
        match self {
            Self::Speed => AMF_VIDEO_ENCODER_QUALITY_PRESET_SPEED,
            Self::Balanced => AMF_VIDEO_ENCODER_QUALITY_PRESET_BALANCED,
            Self::Quality => AMF_VIDEO_ENCODER_QUALITY_PRESET_QUALITY,
        }
    }

    pub const fn hevc_enum(self) -> i64 {
        match self {
            Self::Speed => AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_SPEED,
            Self::Balanced => AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_BALANCED,
            Self::Quality => AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_QUALITY,
        }
    }

    pub const fn av1_enum(self) -> i64 {
        match self {
            Self::Speed => AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_SPEED,
            Self::Balanced => AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_BALANCED,
            Self::Quality => AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_QUALITY,
        }
    }
}

pub fn parse_amf_preset(value: Option<&str>) -> AmfQualityPreset {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("balanced") => AmfQualityPreset::Balanced,
        Some(v) if v.eq_ignore_ascii_case("quality") => AmfQualityPreset::Quality,
        _ => AmfQualityPreset::Speed,
    }
}

pub fn env_amf_preset() -> AmfQualityPreset {
    let val = std::env::var("REMOTERS_AMF_PRESET").ok();
    parse_amf_preset(val.as_deref())
}

pub fn parse_amf_rc_mode(value: Option<&str>) -> AmfRateControlMode {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("cbr") => AmfRateControlMode::Cbr,
        Some(v) if v.eq_ignore_ascii_case("lcvbr") => AmfRateControlMode::LatencyVbr,
        _ => AmfRateControlMode::PeakVbr,
    }
}

pub fn env_amf_rc_mode() -> AmfRateControlMode {
    let val = std::env::var("REMOTERS_AMF_RC").ok();
    parse_amf_rc_mode(val.as_deref())
}

pub fn parse_amf_vbv_kb(value: Option<&str>) -> Option<u32> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .and_then(|v| v.parse::<u32>().ok())
        .map(|kb| kb.clamp(64, 1024))
}

pub fn env_amf_vbv_kb() -> Option<u32> {
    let val = std::env::var("REMOTERS_AMF_VBV_KB").ok();
    parse_amf_vbv_kb(val.as_deref())
}

pub fn parse_amf_intra_refresh(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
            || v.eq_ignore_ascii_case("on")
    })
}

pub fn env_amf_intra_refresh() -> bool {
    let val = std::env::var("REMOTERS_AMF_INTRA_REFRESH").ok();
    parse_amf_intra_refresh(val.as_deref())
}

/// Multi-frame VBV buffer in bits matching our NVENC backend:
/// `max(bitrate / 12, 5 * frame_bits)` clamped to `64 KiB..=512 KiB`
/// (`524_288..=4_194_304` bits).
pub fn amf_vbv_buffer_bits(bitrate: u32, fps: u32) -> u32 {
    let fps = u64::from(fps.max(1));
    let br = u64::from(bitrate);
    let frame_bits = br / fps;
    let target = (br / 12).max(frame_bits.saturating_mul(5));
    let min_vbv = 64 * 1024 * 8u64;
    let max_vbv = 512 * 1024 * 8u64;
    target.clamp(min_vbv, max_vbv) as u32
}

pub fn amf_effective_vbv_bits(bitrate: u32, fps: u32, override_kb: Option<u32>) -> u32 {
    match override_kb {
        Some(kb) => kb.clamp(64, 1024).saturating_mul(1024 * 8),
        None => amf_vbv_buffer_bits(bitrate, fps),
    }
}

/// Peak bitrate ceiling for AMF rate control: 1.5x average bitrate (capped at
/// 150 Mbps) in VBR/LCVBR mode so transient popups and motion spikes keep sharp
/// edges, or 1.0x in strict CBR mode.
pub fn amf_max_bitrate(bitrate: u32, rc_mode: AmfRateControlMode) -> u32 {
    match rc_mode {
        AmfRateControlMode::Cbr => bitrate,
        AmfRateControlMode::PeakVbr | AmfRateControlMode::LatencyVbr => {
            (u64::from(bitrate).saturating_mul(3) / 2).min(150_000_000) as u32
        }
    }
}

/// Builds the ordered rate-control fallback ladder tried during `AMFComponent::Init`
/// if an older VCN/driver rejects a specific rate control mode.
pub fn amf_init_rc_fallback_plan(initial: AmfRateControlMode) -> Vec<AmfRateControlMode> {
    match initial {
        AmfRateControlMode::PeakVbr => vec![
            AmfRateControlMode::PeakVbr,
            AmfRateControlMode::LatencyVbr,
            AmfRateControlMode::Cbr,
        ],
        AmfRateControlMode::LatencyVbr => {
            vec![AmfRateControlMode::LatencyVbr, AmfRateControlMode::Cbr]
        }
        AmfRateControlMode::Cbr => vec![AmfRateControlMode::Cbr],
    }
}

/// Computes rolling intra-refresh units per slot (16x16 MBs for H.264, 64x64
/// CTBs for HEVC) targeting a ~1/3-second refresh wave (`count = (fps / 3).clamp(10, 60)`).
pub fn amf_intra_refresh_units_per_slot(width: u32, height: u32, fps: u32, block_size: u32) -> u32 {
    let block = block_size.max(16);
    let cols = width.max(1).div_ceil(block);
    let rows = height.max(1).div_ceil(block);
    let total_units = cols.saturating_mul(rows).max(1);
    let wave_frames = (fps.max(1) / 3).clamp(10, 60);
    total_units.div_ceil(wave_frames).max(1)
}

/// Maps a WinSDK `DXGI_FORMAT` numeric discriminant to the matching
/// `AMF_SURFACE_FORMAT` enum value.
pub const fn dxgi_format_to_amf_surface_format(dxgi_format: i32) -> Option<i32> {
    match dxgi_format {
        // DXGI_FORMAT_NV12
        103 => Some(AMF_SURFACE_NV12),
        // DXGI_FORMAT_P010
        104 => Some(AMF_SURFACE_P010),
        // DXGI_FORMAT_B8G8R8A8_UNORM
        87 => Some(AMF_SURFACE_BGRA),
        // DXGI_FORMAT_R10G10B10A2_UNORM
        24 => Some(AMF_SURFACE_R10G10B10A2),
        // DXGI_FORMAT_R16G16B16A16_FLOAT
        10 => Some(AMF_SURFACE_RGBA_F16),
        _ => None,
    }
}

/// Converts an AV1 QIndex (0..=255) to an approximate 0..=63 quantizer scale
/// matching FFmpeg's `amfenc.c` mapping for consistent debug QP telemetry.
pub const fn av1_qindex_to_qp(qindex: i64) -> Option<u32> {
    if qindex < 0 {
        return None;
    }
    let qp = if qindex > 244 {
        if qindex <= 249 { 62 } else { 63 }
    } else {
        (qindex + 3) >> 2
    };
    Some(qp as u32)
}

// ---------------------------------------------------------------------------
// AMF_RESULT Codes (core/Result.h)
// ---------------------------------------------------------------------------

pub const AMF_OK: AmfResult = 0;
pub const AMF_FAIL: AmfResult = 1;
pub const AMF_UNEXPECTED: AmfResult = 2;
pub const AMF_ACCESS_DENIED: AmfResult = 3;
pub const AMF_INVALID_ARG: AmfResult = 4;
pub const AMF_OUT_OF_RANGE: AmfResult = 5;
pub const AMF_OUT_OF_MEMORY: AmfResult = 6;
pub const AMF_INVALID_POINTER: AmfResult = 7;
pub const AMF_NO_INTERFACE: AmfResult = 8;
pub const AMF_NOT_IMPLEMENTED: AmfResult = 9;
pub const AMF_NOT_SUPPORTED: AmfResult = 10;
pub const AMF_NOT_FOUND: AmfResult = 11;
pub const AMF_ALREADY_INITIALIZED: AmfResult = 12;
pub const AMF_NOT_INITIALIZED: AmfResult = 13;
pub const AMF_INVALID_FORMAT: AmfResult = 14;
pub const AMF_WRONG_STATE: AmfResult = 15;
pub const AMF_FILE_NOT_OPEN: AmfResult = 16;
pub const AMF_NO_DEVICE: AmfResult = 17;
pub const AMF_DIRECTX_FAILED: AmfResult = 18;
pub const AMF_OPENCL_FAILED: AmfResult = 19;
pub const AMF_GLX_FAILED: AmfResult = 20;
pub const AMF_XV_FAILED: AmfResult = 21;
pub const AMF_ALSA_FAILED: AmfResult = 22;
pub const AMF_EOF: AmfResult = 23;
pub const AMF_REPEAT: AmfResult = 24;
pub const AMF_INPUT_FULL: AmfResult = 25;
pub const AMF_RESOLUTION_CHANGED: AmfResult = 26;
pub const AMF_RESOLUTION_UPDATED: AmfResult = 27;
pub const AMF_INVALID_DATA_TYPE: AmfResult = 28;
pub const AMF_INVALID_RESOLUTION: AmfResult = 29;
pub const AMF_CODEC_NOT_SUPPORTED: AmfResult = 30;
pub const AMF_SURFACE_FORMAT_NOT_SUPPORTED: AmfResult = 31;
pub const AMF_SURFACE_MUST_BE_SHARED: AmfResult = 32;
pub const AMF_DECODER_NOT_PRESENT: AmfResult = 33;
pub const AMF_DECODER_SURFACE_ALLOCATION_FAILED: AmfResult = 34;
pub const AMF_DECODER_NO_FREE_SURFACES: AmfResult = 35;
pub const AMF_ENCODER_NOT_PRESENT: AmfResult = 36;
pub const AMF_DEM_ERROR: AmfResult = 37;
pub const AMF_DEM_PROPERTY_READONLY: AmfResult = 38;
pub const AMF_DEM_REMOTE_DISPLAY_CREATE_FAILED: AmfResult = 39;
pub const AMF_DEM_START_ENCODING_FAILED: AmfResult = 40;
pub const AMF_DEM_QUERY_OUTPUT_FAILED: AmfResult = 41;
pub const AMF_TAN_CLIPPING_WAS_REQUIRED: AmfResult = 42;
pub const AMF_TAN_UNSUPPORTED_VERSION: AmfResult = 43;
pub const AMF_NEED_MORE_INPUT: AmfResult = 44;
pub const AMF_VULKAN_FAILED: AmfResult = 45;

pub const fn amf_result_name(res: AmfResult) -> &'static str {
    match res {
        AMF_OK => "AMF_OK",
        AMF_FAIL => "AMF_FAIL",
        AMF_UNEXPECTED => "AMF_UNEXPECTED",
        AMF_ACCESS_DENIED => "AMF_ACCESS_DENIED",
        AMF_INVALID_ARG => "AMF_INVALID_ARG",
        AMF_OUT_OF_RANGE => "AMF_OUT_OF_RANGE",
        AMF_OUT_OF_MEMORY => "AMF_OUT_OF_MEMORY",
        AMF_INVALID_POINTER => "AMF_INVALID_POINTER",
        AMF_NO_INTERFACE => "AMF_NO_INTERFACE",
        AMF_NOT_IMPLEMENTED => "AMF_NOT_IMPLEMENTED",
        AMF_NOT_SUPPORTED => "AMF_NOT_SUPPORTED",
        AMF_NOT_FOUND => "AMF_NOT_FOUND",
        AMF_ALREADY_INITIALIZED => "AMF_ALREADY_INITIALIZED",
        AMF_NOT_INITIALIZED => "AMF_NOT_INITIALIZED",
        AMF_INVALID_FORMAT => "AMF_INVALID_FORMAT",
        AMF_WRONG_STATE => "AMF_WRONG_STATE",
        AMF_NO_DEVICE => "AMF_NO_DEVICE",
        AMF_DIRECTX_FAILED => "AMF_DIRECTX_FAILED",
        AMF_EOF => "AMF_EOF",
        AMF_REPEAT => "AMF_REPEAT",
        AMF_INPUT_FULL => "AMF_INPUT_FULL",
        AMF_INVALID_DATA_TYPE => "AMF_INVALID_DATA_TYPE",
        AMF_INVALID_RESOLUTION => "AMF_INVALID_RESOLUTION",
        AMF_CODEC_NOT_SUPPORTED => "AMF_CODEC_NOT_SUPPORTED",
        AMF_SURFACE_FORMAT_NOT_SUPPORTED => "AMF_SURFACE_FORMAT_NOT_SUPPORTED",
        AMF_SURFACE_MUST_BE_SHARED => "AMF_SURFACE_MUST_BE_SHARED",
        AMF_ENCODER_NOT_PRESENT => "AMF_ENCODER_NOT_PRESENT",
        AMF_NEED_MORE_INPUT => "AMF_NEED_MORE_INPUT",
        _ => "AMF_UNKNOWN_ERROR",
    }
}

// ---------------------------------------------------------------------------
// Core Enumerations (Data.h, Surface.h, ComponentCaps.h, ColorSpace.h)
// ---------------------------------------------------------------------------

// AMF_DATA_TYPE
pub const AMF_DATA_BUFFER: i32 = 0;
pub const AMF_DATA_SURFACE: i32 = 1;
pub const AMF_DATA_AUDIO_BUFFER: i32 = 2;

// AMF_MEMORY_TYPE
pub const AMF_MEMORY_UNKNOWN: i32 = 0;
pub const AMF_MEMORY_HOST: i32 = 1;
pub const AMF_MEMORY_DX9: i32 = 2;
pub const AMF_MEMORY_DX11: i32 = 3;
pub const AMF_MEMORY_OPENCL: i32 = 4;
pub const AMF_MEMORY_OPENGL: i32 = 5;
pub const AMF_MEMORY_VULKAN: i32 = 10;
pub const AMF_MEMORY_DX12: i32 = 11;

// AMF_DX_VERSION
pub const AMF_DX9: i32 = 90;
pub const AMF_DX9_EX: i32 = 91;
pub const AMF_DX11_0: i32 = 110;
pub const AMF_DX11_1: i32 = 111;
pub const AMF_DX12: i32 = 120;

// AMF_SURFACE_FORMAT
pub const AMF_SURFACE_UNKNOWN: i32 = 0;
pub const AMF_SURFACE_NV12: i32 = 1;
pub const AMF_SURFACE_YV12: i32 = 2;
pub const AMF_SURFACE_BGRA: i32 = 3;
pub const AMF_SURFACE_ARGB: i32 = 4;
pub const AMF_SURFACE_RGBA: i32 = 5;
pub const AMF_SURFACE_GRAY8: i32 = 6;
pub const AMF_SURFACE_YUV420P: i32 = 7;
pub const AMF_SURFACE_U8V8: i32 = 8;
pub const AMF_SURFACE_YUY2: i32 = 9;
pub const AMF_SURFACE_P010: i32 = 10;
pub const AMF_SURFACE_RGBA_F16: i32 = 11;
pub const AMF_SURFACE_UYVY: i32 = 12;
pub const AMF_SURFACE_R10G10B10A2: i32 = 13;

// AMF_ACCELERATION_TYPE
pub const AMF_ACCEL_NOT_SUPPORTED: i32 = -1;
pub const AMF_ACCEL_HARDWARE: i32 = 0;
pub const AMF_ACCEL_GPU: i32 = 1;
pub const AMF_ACCEL_SOFTWARE: i32 = 2;

// AMF_VARIANT_TYPE
pub const AMF_VARIANT_EMPTY: i32 = 0;
pub const AMF_VARIANT_BOOL: i32 = 1;
pub const AMF_VARIANT_INT64: i32 = 2;
pub const AMF_VARIANT_DOUBLE: i32 = 3;
pub const AMF_VARIANT_RECT: i32 = 4;
pub const AMF_VARIANT_SIZE: i32 = 5;
pub const AMF_VARIANT_POINT: i32 = 6;
pub const AMF_VARIANT_RATE: i32 = 7;
pub const AMF_VARIANT_RATIO: i32 = 8;
pub const AMF_VARIANT_COLOR: i32 = 9;
pub const AMF_VARIANT_STRING: i32 = 10;
pub const AMF_VARIANT_WSTRING: i32 = 11;
pub const AMF_VARIANT_INTERFACE: i32 = 12;
pub const AMF_VARIANT_FLOAT: i32 = 13;
pub const AMF_VARIANT_FLOAT_SIZE: i32 = 14;
pub const AMF_VARIANT_FLOAT_POINT2D: i32 = 15;
pub const AMF_VARIANT_FLOAT_POINT3D: i32 = 16;
pub const AMF_VARIANT_FLOAT_VECTOR4D: i32 = 17;

// ColorSpace.h enums
pub const AMF_VIDEO_CONVERTER_COLOR_PROFILE_UNKNOWN: i64 = -1;
pub const AMF_VIDEO_CONVERTER_COLOR_PROFILE_601: i64 = 0;
pub const AMF_VIDEO_CONVERTER_COLOR_PROFILE_709: i64 = 1;
pub const AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020: i64 = 2;
pub const AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_601: i64 = 3;
pub const AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_709: i64 = 7;
pub const AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_2020: i64 = 8;

pub const AMF_COLOR_PRIMARIES_BT709: i64 = 1;
pub const AMF_COLOR_PRIMARIES_BT2020: i64 = 9;

pub const AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709: i64 = 1;
pub const AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084: i64 = 16;

pub const AMF_COLOR_MATRIX_COEFF_BT_709: i64 = 1;
pub const AMF_COLOR_MATRIX_COEFF_BT_2020_NCL: i64 = 9;

pub const AMF_COLOR_BIT_DEPTH_8: i64 = 8;
pub const AMF_COLOR_BIT_DEPTH_10: i64 = 10;

// ---------------------------------------------------------------------------
// Codec Component IDs & Enumerations
// (VideoEncoderVCE.h, VideoEncoderHEVC.h, VideoEncoderAV1.h)
// ---------------------------------------------------------------------------

amf_wstr!(AMF_VIDEO_ENCODER_VCE_AVC, "AMFVideoEncoderVCE_AVC");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC, "AMFVideoEncoderHW_HEVC");
amf_wstr!(AMF_VIDEO_ENCODER_AV1, "AMFVideoEncoderHW_AV1");

// Custom surface->output-buffer roundtrip property for exact PTS correlation
amf_wstr!(AMF_REMOTERS_PTS_PROP, "RemotersPts100ns");

// ---- H.264 (VideoEncoderVCE.h) ----

pub const AMF_VIDEO_ENCODER_USAGE_TRANSCODING: i64 = 0;
pub const AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY: i64 = 1;
pub const AMF_VIDEO_ENCODER_USAGE_LOW_LATENCY: i64 = 2;
pub const AMF_VIDEO_ENCODER_USAGE_WEBCAM: i64 = 3;
pub const AMF_VIDEO_ENCODER_USAGE_HIGH_QUALITY: i64 = 4;
pub const AMF_VIDEO_ENCODER_USAGE_LOW_LATENCY_HIGH_QUALITY: i64 = 5;

pub const AMF_VIDEO_ENCODER_PROFILE_BASELINE: i64 = 66;
pub const AMF_VIDEO_ENCODER_PROFILE_MAIN: i64 = 77;
pub const AMF_VIDEO_ENCODER_PROFILE_HIGH: i64 = 100;

pub const AMF_VIDEO_ENCODER_SCANTYPE_PROGRESSIVE: i64 = 0;

pub const AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_UNKNOWN: i64 = -1;
pub const AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CONSTANT_QP: i64 = 0;
pub const AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR: i64 = 1;
pub const AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_PEAK_CONSTRAINED_VBR: i64 = 2;
pub const AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_LATENCY_CONSTRAINED_VBR: i64 = 3;

pub const AMF_VIDEO_ENCODER_QUALITY_PRESET_BALANCED: i64 = 0;
pub const AMF_VIDEO_ENCODER_QUALITY_PRESET_SPEED: i64 = 1;
pub const AMF_VIDEO_ENCODER_QUALITY_PRESET_QUALITY: i64 = 2;
pub const AMF_VIDEO_ENCODER_QUALITY_PRESET_HIGH_QUALITY: i64 = 3;

pub const AMF_VIDEO_ENCODER_PICTURE_TYPE_NONE: i64 = 0;
pub const AMF_VIDEO_ENCODER_PICTURE_TYPE_SKIP: i64 = 1;
pub const AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR: i64 = 2;
pub const AMF_VIDEO_ENCODER_PICTURE_TYPE_I: i64 = 3;
pub const AMF_VIDEO_ENCODER_PICTURE_TYPE_P: i64 = 4;
pub const AMF_VIDEO_ENCODER_PICTURE_TYPE_B: i64 = 5;

pub const AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_IDR: i64 = 0;
pub const AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_I: i64 = 1;
pub const AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_P: i64 = 2;
pub const AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_B: i64 = 3;

pub const AMF_VIDEO_ENCODER_PREENCODE_DISABLED: i64 = 0;

amf_wstr!(AMF_VIDEO_ENCODER_FRAMESIZE, "FrameSize");
amf_wstr!(AMF_VIDEO_ENCODER_EXTRADATA, "ExtraData");
amf_wstr!(AMF_VIDEO_ENCODER_USAGE, "Usage");
amf_wstr!(AMF_VIDEO_ENCODER_PROFILE, "Profile");
amf_wstr!(AMF_VIDEO_ENCODER_SCANTYPE, "ScanType");
amf_wstr!(
    AMF_VIDEO_ENCODER_MAX_CONSECUTIVE_BPICTURES,
    "MaxConsecutiveBPictures"
);
amf_wstr!(AMF_VIDEO_ENCODER_ADAPTIVE_MINIGOP, "AdaptiveMiniGOP");
amf_wstr!(
    AMF_VIDEO_ENCODER_INPUT_FULL_RANGE_COLOR,
    "InputFullRangeColor"
);
amf_wstr!(AMF_VIDEO_ENCODER_OUTPUT_FULL_RANGE_COLOR, "FullRangeColor");
amf_wstr!(AMF_VIDEO_ENCODER_LOWLATENCY_MODE, "LowLatencyInternal");
amf_wstr!(AMF_VIDEO_ENCODER_PRE_ANALYSIS_ENABLE, "EnablePreAnalysis");
amf_wstr!(
    AMF_VIDEO_ENCODER_PREENCODE_ENABLE,
    "RateControlPreanalysisEnable"
);
amf_wstr!(AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD, "RateControlMethod");
amf_wstr!(AMF_VIDEO_ENCODER_QUALITY_PRESET, "QualityPreset");
amf_wstr!(AMF_VIDEO_ENCODER_COLOR_BIT_DEPTH, "ColorBitDepth");
amf_wstr!(AMF_VIDEO_ENCODER_OUTPUT_COLOR_PROFILE, "OutColorProfile");
amf_wstr!(
    AMF_VIDEO_ENCODER_OUTPUT_TRANSFER_CHARACTERISTIC,
    "OutColorTransferChar"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_OUTPUT_COLOR_PRIMARIES,
    "OutColorPrimaries"
);
amf_wstr!(AMF_VIDEO_ENCODER_OUTPUT_MATRIX_COEFF, "OutMatrixCoeff");
amf_wstr!(AMF_VIDEO_ENCODER_FRAMERATE, "FrameRate");
amf_wstr!(AMF_VIDEO_ENCODER_ENFORCE_HRD, "EnforceHRD");
amf_wstr!(AMF_VIDEO_ENCODER_FILLER_DATA_ENABLE, "FillerDataEnable");
amf_wstr!(AMF_VIDEO_ENCODER_ENABLE_VBAQ, "EnableVBAQ");
amf_wstr!(AMF_VIDEO_ENCODER_VBV_BUFFER_SIZE, "VBVBufferSize");
amf_wstr!(
    AMF_VIDEO_ENCODER_INITIAL_VBV_BUFFER_FULLNESS,
    "InitialVBVBufferFullness"
);
amf_wstr!(AMF_VIDEO_ENCODER_TARGET_BITRATE, "TargetBitrate");
amf_wstr!(AMF_VIDEO_ENCODER_PEAK_BITRATE, "PeakBitrate");
amf_wstr!(
    AMF_VIDEO_ENCODER_RATE_CONTROL_SKIP_FRAME_ENABLE,
    "RateControlSkipFrameEnable"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEADER_INSERTION_SPACING,
    "HeaderInsertionSpacing"
);
amf_wstr!(AMF_VIDEO_ENCODER_B_PIC_PATTERN, "BPicturesPattern");
amf_wstr!(AMF_VIDEO_ENCODER_DE_BLOCKING_FILTER, "DeBlockingFilter");
amf_wstr!(AMF_VIDEO_ENCODER_IDR_PERIOD, "IDRPeriod");
amf_wstr!(AMF_VIDEO_ENCODER_INTRA_PERIOD, "IntraPeriod");
amf_wstr!(
    AMF_VIDEO_ENCODER_INTRA_REFRESH_NUM_MBS_PER_SLOT,
    "IntraRefreshMBsNumberPerSlot"
);
amf_wstr!(AMF_VIDEO_ENCODER_SLICES_PER_FRAME, "SlicesPerFrame");
amf_wstr!(AMF_VIDEO_ENCODER_QUERY_TIMEOUT, "QueryTimeout");
amf_wstr!(AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE, "ForcePictureType");
amf_wstr!(AMF_VIDEO_ENCODER_INSERT_AUD, "InsertAUD");
amf_wstr!(AMF_VIDEO_ENCODER_INSERT_SPS, "InsertSPS");
amf_wstr!(AMF_VIDEO_ENCODER_INSERT_PPS, "InsertPPS");
amf_wstr!(AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE, "OutputDataType");
amf_wstr!(
    AMF_VIDEO_ENCODER_STATISTIC_AVERAGE_QP,
    "StatisticsFeedbackAvgQP"
);
amf_wstr!(AMF_VIDEO_ENCODER_CAP_BFRAMES, "BFrames");

// ---- HEVC (VideoEncoderHEVC.h) ----

pub const AMF_VIDEO_ENCODER_HEVC_USAGE_TRANSCODING: i64 = 0;
pub const AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY: i64 = 1;
pub const AMF_VIDEO_ENCODER_HEVC_USAGE_LOW_LATENCY: i64 = 2;
pub const AMF_VIDEO_ENCODER_HEVC_USAGE_WEBCAM: i64 = 3;
pub const AMF_VIDEO_ENCODER_HEVC_USAGE_HIGH_QUALITY: i64 = 4;
pub const AMF_VIDEO_ENCODER_HEVC_USAGE_LOW_LATENCY_HIGH_QUALITY: i64 = 5;

pub const AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN: i64 = 1;
pub const AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN_10: i64 = 2;

pub const AMF_VIDEO_ENCODER_HEVC_TIER_MAIN: i64 = 0;
pub const AMF_VIDEO_ENCODER_HEVC_TIER_HIGH: i64 = 1;

// NOTE: HEVC enum order differs from H.264! (LCVBR = 1, CBR = 3)
pub const AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_UNKNOWN: i64 = -1;
pub const AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CONSTANT_QP: i64 = 0;
pub const AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_LATENCY_CONSTRAINED_VBR: i64 = 1;
pub const AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_PEAK_CONSTRAINED_VBR: i64 = 2;
pub const AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CBR: i64 = 3;

pub const AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_NONE: i64 = 0;
pub const AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_SKIP: i64 = 1;
pub const AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR: i64 = 2;
pub const AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_I: i64 = 3;
pub const AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_P: i64 = 4;

pub const AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_IDR: i64 = 0;
pub const AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_I: i64 = 1;
pub const AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_P: i64 = 2;

pub const AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_QUALITY: i64 = 0;
pub const AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_BALANCED: i64 = 5;
pub const AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_SPEED: i64 = 10;
pub const AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_HIGH_QUALITY: i64 = 15;

pub const AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_NONE: i64 = 0;
pub const AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_GOP_ALIGNED: i64 = 1;
pub const AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED: i64 = 2;

amf_wstr!(AMF_VIDEO_ENCODER_HEVC_FRAMESIZE, "HevcFrameSize");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_USAGE, "HevcUsage");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_PROFILE, "HevcProfile");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_TIER, "HevcTier");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET, "HevcQualityPreset");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_EXTRADATA, "HevcExtraData");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_LOWLATENCY_MODE, "LowLatencyInternal");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_PRE_ANALYSIS_ENABLE,
    "HevcEnablePreAnalysis"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_INPUT_FULL_RANGE_COLOR,
    "HevcInputFullRangeColor"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR,
    "HevcNominalRange"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_NUM_GOPS_PER_IDR, "HevcGOPSPerIDR");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, "HevcGOPSize");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_DE_BLOCKING_FILTER_DISABLE,
    "HevcDeBlockingFilter"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_SLICES_PER_FRAME,
    "HevcSlicesPerFrame"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE,
    "HevcHeaderInsertionMode"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_INTRA_REFRESH_NUM_CTBS_PER_SLOT,
    "HevcIntraRefreshCTBsNumberPerSlot"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD,
    "HevcRateControlMethod"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_VBV_BUFFER_SIZE, "HevcVBVBufferSize");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_INITIAL_VBV_BUFFER_FULLNESS,
    "HevcInitialVBVBufferFullness"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_ENABLE_VBAQ, "HevcEnableVBAQ");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_PREENCODE_ENABLE,
    "HevcRateControlPreAnalysisEnable"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_COLOR_BIT_DEPTH, "HevcColorBitDepth");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE,
    "HevcOutColorProfile"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC,
    "HevcOutColorTransferChar"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES,
    "HevcOutColorPrimaries"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_MATRIX_COEFF,
    "HevcOutMatrixCoeff"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_FRAMERATE, "HevcFrameRate");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_ENFORCE_HRD, "HevcEnforceHRD");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_FILLER_DATA_ENABLE,
    "HevcFillerDataEnable"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE, "HevcTargetBitrate");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE, "HevcPeakBitrate");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_SKIP_FRAME_ENABLE,
    "HevcRateControlSkipFrameEnable"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_QUERY_TIMEOUT, "HevcQueryTimeout");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE,
    "HevcForcePictureType"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_INSERT_AUD, "HevcInsertAUD");
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_INSERT_HEADER, "HevcInsertHeader");
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE,
    "HevcOutputDataType"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_HEVC_STATISTIC_AVERAGE_QP,
    "HevcStatisticsFeedbackAvgQP"
);
amf_wstr!(AMF_VIDEO_ENCODER_HEVC_CAP_MAX_PROFILE, "HevcMaxProfile");

// ---- AV1 (VideoEncoderAV1.h) ----

pub const AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_NONE: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_POWER_SAVING_REAL_TIME: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_REAL_TIME: i64 = 2;
pub const AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_LOWEST_LATENCY: i64 = 3;

// NOTE: AV1 swaps LOW_LATENCY (1) and ULTRA_LOW_LATENCY (2) vs H.264/HEVC!
pub const AMF_VIDEO_ENCODER_AV1_USAGE_TRANSCODING: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_USAGE_LOW_LATENCY: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_USAGE_ULTRA_LOW_LATENCY: i64 = 2;
pub const AMF_VIDEO_ENCODER_AV1_USAGE_WEBCAM: i64 = 3;
pub const AMF_VIDEO_ENCODER_AV1_USAGE_HIGH_QUALITY: i64 = 4;
pub const AMF_VIDEO_ENCODER_AV1_USAGE_LOW_LATENCY_HIGH_QUALITY: i64 = 5;

pub const AMF_VIDEO_ENCODER_AV1_PROFILE_MAIN: i64 = 1;

pub const AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_UNKNOWN: i64 = -1;
pub const AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_CONSTANT_QP: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_LATENCY_CONSTRAINED_VBR: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_PEAK_CONSTRAINED_VBR: i64 = 2;
pub const AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_CBR: i64 = 3;

pub const AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_64X16_ONLY: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_64X16_1080P_CODED_1082: i64 = 2;
pub const AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_NO_RESTRICTIONS: i64 = 3;
pub const AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_8X2_ONLY: i64 = 4;

pub const AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_NONE: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_KEY: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_INTRA_ONLY: i64 = 2;
pub const AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_SWITCH: i64 = 3;
pub const AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_SHOW_EXISTING: i64 = 4;

pub const AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_KEY: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_INTRA_ONLY: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_INTER: i64 = 2;
pub const AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_SWITCH: i64 = 3;
pub const AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_SHOW_EXISTING: i64 = 4;

pub const AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_HIGH_QUALITY: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_QUALITY: i64 = 30;
pub const AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_BALANCED: i64 = 70;
pub const AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_SPEED: i64 = 100;

pub const AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_NONE: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_GOP_ALIGNED: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_KEY_FRAME_ALIGNED: i64 = 2;

pub const AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE_DISABLED: i64 = 0;
pub const AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE_GOP_ALIGNED: i64 = 1;
pub const AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE_CONTINUOUS: i64 = 2;

amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE,
    "Av1EncodingLatencyMode"
);
amf_wstr!(AMF_VIDEO_ENCODER_AV1_QUERY_TIMEOUT, "Av1QueryTimeout");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_USAGE, "Av1Usage");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_FRAMESIZE, "Av1FrameSize");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_COLOR_BIT_DEPTH, "Av1ColorBitDepth");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_PROFILE, "Av1Profile");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET, "Av1QualityPreset");
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_SCREEN_CONTENT_TOOLS,
    "Av1ScreenContentTools"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD,
    "Av1RateControlMethod"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_INITIAL_VBV_BUFFER_FULLNESS,
    "Av1InitialVBVBufferFullness"
);
amf_wstr!(AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE, "Av1AlignmentMode");
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_PRE_ANALYSIS_ENABLE,
    "Av1EnablePreAnalysis"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_PREENCODE,
    "Av1RateControlPreEncode"
);
amf_wstr!(AMF_VIDEO_ENCODER_AV1_EXTRA_DATA, "Av1ExtraData");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_VBV_BUFFER_SIZE, "Av1VBVBufferSize");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_FRAMERATE, "Av1FrameRate");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_ENFORCE_HRD, "Av1EnforceHRD");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_FILLER_DATA, "Av1FillerData");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_TARGET_BITRATE, "Av1TargetBitrate");
amf_wstr!(AMF_VIDEO_ENCODER_AV1_PEAK_BITRATE, "Av1PeakBitrate");
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_SKIP_FRAME,
    "Av1RateControlSkipFrameEnable"
);
amf_wstr!(AMF_VIDEO_ENCODER_AV1_GOP_SIZE, "Av1GOPSize");
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE,
    "Av1HeaderInsertionMode"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE,
    "Av1IntraRefreshMode"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_INTRAREFRESH_STRIPES,
    "Av1IntraRefreshNumOfStripes"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PROFILE,
    "Av1OutputColorProfile"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_OUTPUT_TRANSFER_CHARACTERISTIC,
    "Av1OutputColorTransferChar"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PRIMARIES,
    "Av1OutputColorPrimaries"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_OUTPUT_MATRIX_COEFF,
    "Av1OutMatrixCoeff"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_INPUT_FULL_RANGE_COLOR,
    "Av1InputFullRangeColor"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_OUTPUT_FULL_RANGE_COLOR,
    "Av1NominalRange"
);
amf_wstr!(AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE, "Av1ForceFrameType");
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_FORCE_INSERT_SEQUENCE_HEADER,
    "Av1ForceInsertSequenceHeader"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE,
    "Av1OutputFrameType"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_STATISTIC_AVERAGE_Q_INDEX,
    "Av1StatisticsFeedbackAvgQIndex"
);
amf_wstr!(
    AMF_VIDEO_ENCODER_AV1_MAX_CONSECUTIVE_BPICTURES,
    "Av1MaxConsecutiveBPictures"
);
amf_wstr!(AMF_VIDEO_ENCODER_AV1_B_PIC_PATTERN, "Av1BPicturesPattern");

// ---------------------------------------------------------------------------
// Core Geometry & GUID Structs (core/Platform.h)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AMFGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

pub const IID_AMF_INTERFACE: AMFGuid = AMFGuid {
    data1: 0x9d87_2f34,
    data2: 0x90dc,
    data3: 0x4b93,
    data4: [0xb6, 0xb2, 0x6c, 0xa3, 0x7c, 0x85, 0x25, 0xdb],
};

pub const IID_AMF_PROPERTY_STORAGE: AMFGuid = AMFGuid {
    data1: 0xc7ce_c05b,
    data2: 0xcfb9,
    data3: 0x48af,
    data4: [0xac, 0xe3, 0xf6, 0x8d, 0xf8, 0x39, 0x5f, 0xe3],
};

pub const IID_AMF_DATA: AMFGuid = AMFGuid {
    data1: 0xa115_9bf6,
    data2: 0x9104,
    data3: 0x4107,
    data4: [0x8e, 0xaa, 0xc5, 0x3d, 0x5d, 0xba, 0xc5, 0x11],
};

pub const IID_AMF_BUFFER: AMFGuid = AMFGuid {
    data1: 0xb04b_7248,
    data2: 0xb6f0,
    data3: 0x4321,
    data4: [0xb6, 0x91, 0xba, 0xa4, 0x74, 0x0f, 0x9f, 0xcb],
};

pub const IID_AMF_SURFACE: AMFGuid = AMFGuid {
    data1: 0x3075_dbe3,
    data2: 0x8718,
    data3: 0x4cfa,
    data4: [0x86, 0xfb, 0x21, 0x14, 0xc0, 0xa5, 0xa4, 0x51],
};

pub const IID_AMF_COMPONENT: AMFGuid = AMFGuid {
    data1: 0x8b51_e5e4,
    data2: 0x455d,
    data3: 0x4034,
    data4: [0xa7, 0x46, 0xde, 0x1b, 0xed, 0xc3, 0xc4, 0x06],
};

pub const IID_AMF_CONTEXT: AMFGuid = AMFGuid {
    data1: 0xa76a_13f0,
    data2: 0xd80e,
    data3: 0x4fcc,
    data4: [0xb5, 0x08, 0x65, 0xd0, 0xb5, 0x2e, 0xd9, 0xee],
};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AMFRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AMFSize {
    pub width: i32,
    pub height: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AMFPoint {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AMFFloatSize {
    pub width: f32,
    pub height: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AMFFloatPoint2D {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AMFFloatPoint3D {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AMFFloatVector4D {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AMFRate {
    pub num: u32,
    pub den: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AMFRatio {
    pub num: u32,
    pub den: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AMFColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

// ---------------------------------------------------------------------------
// AMFVariantStruct (core/Variant.h — 24 bytes, align 8 on x86_64)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub union AMFVariantUnion {
    pub boolValue: AmfBool,
    pub int64Value: i64,
    pub doubleValue: f64,
    pub stringValue: *mut c_char,
    pub wstringValue: *mut u16,
    pub pInterface: *mut AMFInterface,
    pub rectValue: AMFRect,
    pub sizeValue: AMFSize,
    pub pointValue: AMFPoint,
    pub rateValue: AMFRate,
    pub ratioValue: AMFRatio,
    pub colorValue: AMFColor,
    pub floatValue: f32,
    pub floatSizeValue: AMFFloatSize,
    pub floatPoint2DValue: AMFFloatPoint2D,
    pub floatPoint3DValue: AMFFloatPoint3D,
    pub floatVector4DValue: AMFFloatVector4D,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AMFVariantStruct {
    pub type_: i32,
    pub data: AMFVariantUnion,
}

impl Default for AMFVariantStruct {
    fn default() -> Self {
        Self::empty()
    }
}

impl AMFVariantStruct {
    pub const fn empty() -> Self {
        Self {
            type_: AMF_VARIANT_EMPTY,
            data: AMFVariantUnion {
                rectValue: AMFRect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                },
            },
        }
    }

    pub const fn from_bool(value: bool) -> Self {
        let mut v = Self::empty();
        v.type_ = AMF_VARIANT_BOOL;
        v.data = AMFVariantUnion {
            boolValue: if value { AMF_TRUE } else { AMF_FALSE },
        };
        v
    }

    pub const fn from_i64(value: i64) -> Self {
        let mut v = Self::empty();
        v.type_ = AMF_VARIANT_INT64;
        v.data = AMFVariantUnion { int64Value: value };
        v
    }

    pub const fn from_size(width: i32, height: i32) -> Self {
        let mut v = Self::empty();
        v.type_ = AMF_VARIANT_SIZE;
        v.data = AMFVariantUnion {
            sizeValue: AMFSize { width, height },
        };
        v
    }

    pub const fn from_rate(num: u32, den: u32) -> Self {
        let mut v = Self::empty();
        v.type_ = AMF_VARIANT_RATE;
        v.data = AMFVariantUnion {
            rateValue: AMFRate { num, den },
        };
        v
    }

    pub const fn from_ratio(num: u32, den: u32) -> Self {
        let mut v = Self::empty();
        v.type_ = AMF_VARIANT_RATIO;
        v.data = AMFVariantUnion {
            ratioValue: AMFRatio { num, den },
        };
        v
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self.type_ {
            AMF_VARIANT_INT64 => Some(unsafe { self.data.int64Value }),
            AMF_VARIANT_BOOL => Some(i64::from(unsafe { self.data.boolValue } != 0)),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.type_ {
            AMF_VARIANT_BOOL => Some(unsafe { self.data.boolValue } != 0),
            AMF_VARIANT_INT64 => Some(unsafe { self.data.int64Value } != 0),
            _ => None,
        }
    }

    pub fn as_interface(&self) -> Option<*mut AMFInterface> {
        if self.type_ == AMF_VARIANT_INTERFACE {
            let ptr = unsafe { self.data.pInterface };
            (!ptr.is_null()).then_some(ptr)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// AMF DLL Entry Points (core/Factory.h)
// ---------------------------------------------------------------------------

pub type AMFInitFn =
    unsafe extern "C" fn(version: u64, ppFactory: *mut *mut AMFFactory) -> AmfResult;
pub type AMFQueryVersionFn = unsafe extern "C" fn(pVersion: *mut u64) -> AmfResult;

// ---------------------------------------------------------------------------
// AMF C Interface Vtables (Windows x86_64 MSVC ABI)
// ---------------------------------------------------------------------------

// ---- AMFFactory (singleton; does NOT inherit AMFInterface) ----

#[repr(C)]
pub struct AMFFactory {
    pub pVtbl: *const AMFFactoryVtbl,
}

#[repr(C)]
pub struct AMFFactoryVtbl {
    pub CreateContext: unsafe extern "system" fn(
        pThis: *mut AMFFactory,
        ppContext: *mut *mut AMFContext,
    ) -> AmfResult,
    pub CreateComponent: unsafe extern "system" fn(
        pThis: *mut AMFFactory,
        pContext: *mut AMFContext,
        id: *const u16,
        ppComponent: *mut *mut AMFComponent,
    ) -> AmfResult,
    pub SetCacheFolder:
        unsafe extern "system" fn(pThis: *mut AMFFactory, path: *const u16) -> AmfResult,
    pub GetCacheFolder: unsafe extern "system" fn(pThis: *mut AMFFactory) -> *const u16,
    pub GetDebug:
        unsafe extern "system" fn(pThis: *mut AMFFactory, ppDebug: *mut *mut c_void) -> AmfResult,
    pub GetTrace:
        unsafe extern "system" fn(pThis: *mut AMFFactory, ppTrace: *mut *mut c_void) -> AmfResult,
    pub GetPrograms: unsafe extern "system" fn(
        pThis: *mut AMFFactory,
        ppPrograms: *mut *mut c_void,
    ) -> AmfResult,
}

// ---- AMFInterface ----

#[repr(C)]
pub struct AMFInterface {
    pub pVtbl: *const AMFInterfaceVtbl,
}

#[repr(C)]
pub struct AMFInterfaceVtbl {
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFInterface) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFInterface) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFInterface,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,
}

// ---- AMFPropertyStorage ----

#[repr(C)]
pub struct AMFPropertyStorage {
    pub pVtbl: *const AMFPropertyStorageVtbl,
}

#[repr(C)]
pub struct AMFPropertyStorageVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFPropertyStorage) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFPropertyStorage) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFPropertyStorage,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFPropertyStorage (3..13)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFPropertyStorage,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AmfResult,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFPropertyStorage,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub HasProperty:
        unsafe extern "system" fn(pThis: *mut AMFPropertyStorage, name: *const u16) -> AmfBool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFPropertyStorage) -> usize,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFPropertyStorage,
        index: usize,
        name: *mut u16,
        nameSize: usize,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFPropertyStorage) -> AmfResult,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFPropertyStorage,
        pDest: *mut AMFPropertyStorage,
        overwrite: AmfBool,
        deep: AmfBool,
    ) -> AmfResult,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFPropertyStorage,
        pDest: *mut AMFPropertyStorage,
        deep: AmfBool,
    ) -> AmfResult,
    pub AddObserver:
        unsafe extern "system" fn(pThis: *mut AMFPropertyStorage, pObserver: *mut c_void),
    pub RemoveObserver:
        unsafe extern "system" fn(pThis: *mut AMFPropertyStorage, pObserver: *mut c_void),
}

// ---- AMFData ----

#[repr(C)]
pub struct AMFData {
    pub pVtbl: *const AMFDataVtbl,
}

#[repr(C)]
pub struct AMFDataVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFData) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFData) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFData,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFPropertyStorage (3..13)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFData,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AmfResult,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFData,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub HasProperty: unsafe extern "system" fn(pThis: *mut AMFData, name: *const u16) -> AmfBool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFData) -> usize,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFData,
        index: usize,
        name: *mut u16,
        nameSize: usize,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFData) -> AmfResult,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFData,
        pDest: *mut AMFPropertyStorage,
        overwrite: AmfBool,
        deep: AmfBool,
    ) -> AmfResult,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFData,
        pDest: *mut AMFPropertyStorage,
        deep: AmfBool,
    ) -> AmfResult,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFData, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFData, pObserver: *mut c_void),

    // AMFData (13..23)
    pub GetMemoryType: unsafe extern "system" fn(pThis: *mut AMFData) -> i32,
    pub Duplicate: unsafe extern "system" fn(
        pThis: *mut AMFData,
        memType: i32,
        ppData: *mut *mut AMFData,
    ) -> AmfResult,
    pub Convert: unsafe extern "system" fn(pThis: *mut AMFData, memType: i32) -> AmfResult,
    pub Interop: unsafe extern "system" fn(pThis: *mut AMFData, memType: i32) -> AmfResult,
    pub GetDataType: unsafe extern "system" fn(pThis: *mut AMFData) -> i32,
    pub IsReusable: unsafe extern "system" fn(pThis: *mut AMFData) -> AmfBool,
    pub SetPts: unsafe extern "system" fn(pThis: *mut AMFData, pts: AmfPts),
    pub GetPts: unsafe extern "system" fn(pThis: *mut AMFData) -> AmfPts,
    pub SetDuration: unsafe extern "system" fn(pThis: *mut AMFData, duration: AmfPts),
    pub GetDuration: unsafe extern "system" fn(pThis: *mut AMFData) -> AmfPts,
}

// ---- AMFBuffer ----

#[repr(C)]
pub struct AMFBuffer {
    pub pVtbl: *const AMFBufferVtbl,
}

#[repr(C)]
pub struct AMFBufferVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFBuffer,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFPropertyStorage (3..13)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFBuffer,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AmfResult,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFBuffer,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub HasProperty: unsafe extern "system" fn(pThis: *mut AMFBuffer, name: *const u16) -> AmfBool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> usize,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFBuffer,
        index: usize,
        name: *mut u16,
        nameSize: usize,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> AmfResult,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFBuffer,
        pDest: *mut AMFPropertyStorage,
        overwrite: AmfBool,
        deep: AmfBool,
    ) -> AmfResult,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFBuffer,
        pDest: *mut AMFPropertyStorage,
        deep: AmfBool,
    ) -> AmfResult,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFBuffer, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFBuffer, pObserver: *mut c_void),

    // AMFData (13..23)
    pub GetMemoryType: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> i32,
    pub Duplicate: unsafe extern "system" fn(
        pThis: *mut AMFBuffer,
        memType: i32,
        ppData: *mut *mut AMFData,
    ) -> AmfResult,
    pub Convert: unsafe extern "system" fn(pThis: *mut AMFBuffer, memType: i32) -> AmfResult,
    pub Interop: unsafe extern "system" fn(pThis: *mut AMFBuffer, memType: i32) -> AmfResult,
    pub GetDataType: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> i32,
    pub IsReusable: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> AmfBool,
    pub SetPts: unsafe extern "system" fn(pThis: *mut AMFBuffer, pts: AmfPts),
    pub GetPts: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> AmfPts,
    pub SetDuration: unsafe extern "system" fn(pThis: *mut AMFBuffer, duration: AmfPts),
    pub GetDuration: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> AmfPts,

    // AMFBuffer (23..28)
    pub SetSize: unsafe extern "system" fn(pThis: *mut AMFBuffer, newSize: usize) -> AmfResult,
    pub GetSize: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> usize,
    pub GetNative: unsafe extern "system" fn(pThis: *mut AMFBuffer) -> *mut c_void,
    pub AddObserver_Buffer:
        unsafe extern "system" fn(pThis: *mut AMFBuffer, pObserver: *mut c_void),
    pub RemoveObserver_Buffer:
        unsafe extern "system" fn(pThis: *mut AMFBuffer, pObserver: *mut c_void),
}

// ---- AMFSurface ----

#[repr(C)]
pub struct AMFSurface {
    pub pVtbl: *const AMFSurfaceVtbl,
}

#[repr(C)]
pub struct AMFSurfaceVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFSurface) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFSurface) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFPropertyStorage (3..13)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AmfResult,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub HasProperty: unsafe extern "system" fn(pThis: *mut AMFSurface, name: *const u16) -> AmfBool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFSurface) -> usize,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        index: usize,
        name: *mut u16,
        nameSize: usize,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFSurface) -> AmfResult,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        pDest: *mut AMFPropertyStorage,
        overwrite: AmfBool,
        deep: AmfBool,
    ) -> AmfResult,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        pDest: *mut AMFPropertyStorage,
        deep: AmfBool,
    ) -> AmfResult,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFSurface, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFSurface, pObserver: *mut c_void),

    // AMFData (13..23)
    pub GetMemoryType: unsafe extern "system" fn(pThis: *mut AMFSurface) -> i32,
    pub Duplicate: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        memType: i32,
        ppData: *mut *mut AMFData,
    ) -> AmfResult,
    pub Convert: unsafe extern "system" fn(pThis: *mut AMFSurface, memType: i32) -> AmfResult,
    pub Interop: unsafe extern "system" fn(pThis: *mut AMFSurface, memType: i32) -> AmfResult,
    pub GetDataType: unsafe extern "system" fn(pThis: *mut AMFSurface) -> i32,
    pub IsReusable: unsafe extern "system" fn(pThis: *mut AMFSurface) -> AmfBool,
    pub SetPts: unsafe extern "system" fn(pThis: *mut AMFSurface, pts: AmfPts),
    pub GetPts: unsafe extern "system" fn(pThis: *mut AMFSurface) -> AmfPts,
    pub SetDuration: unsafe extern "system" fn(pThis: *mut AMFSurface, duration: AmfPts),
    pub GetDuration: unsafe extern "system" fn(pThis: *mut AMFSurface) -> AmfPts,

    // AMFSurface (23..33)
    pub GetFormat: unsafe extern "system" fn(pThis: *mut AMFSurface) -> i32,
    pub GetPlanesCount: unsafe extern "system" fn(pThis: *mut AMFSurface) -> usize,
    pub GetPlaneAt: unsafe extern "system" fn(pThis: *mut AMFSurface, index: usize) -> *mut c_void,
    pub GetPlane: unsafe extern "system" fn(pThis: *mut AMFSurface, planeType: i32) -> *mut c_void,
    pub GetFrameType: unsafe extern "system" fn(pThis: *mut AMFSurface) -> i32,
    pub SetFrameType: unsafe extern "system" fn(pThis: *mut AMFSurface, frameType: i32),
    pub SetCrop: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> AmfResult,
    pub CopySurfaceRegion: unsafe extern "system" fn(
        pThis: *mut AMFSurface,
        pDest: *mut AMFSurface,
        dstX: i32,
        dstY: i32,
        srcX: i32,
        srcY: i32,
        width: i32,
        height: i32,
    ) -> AmfResult,
    pub AddObserver_Surface:
        unsafe extern "system" fn(pThis: *mut AMFSurface, pObserver: *mut c_void),
    pub RemoveObserver_Surface:
        unsafe extern "system" fn(pThis: *mut AMFSurface, pObserver: *mut c_void),
}

// ---- AMFIOCaps ----

#[repr(C)]
pub struct AMFIOCaps {
    pub pVtbl: *const AMFIOCapsVtbl,
}

#[repr(C)]
pub struct AMFIOCapsVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFIOCaps) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFIOCaps) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFIOCaps,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFIOCaps (3..11)
    pub GetWidthRange:
        unsafe extern "system" fn(pThis: *mut AMFIOCaps, minWidth: *mut i32, maxWidth: *mut i32),
    pub GetHeightRange:
        unsafe extern "system" fn(pThis: *mut AMFIOCaps, minHeight: *mut i32, maxHeight: *mut i32),
    pub GetVertAlign: unsafe extern "system" fn(pThis: *mut AMFIOCaps) -> i32,
    pub GetNumOfFormats: unsafe extern "system" fn(pThis: *mut AMFIOCaps) -> i32,
    pub GetFormatAt: unsafe extern "system" fn(
        pThis: *mut AMFIOCaps,
        index: i32,
        format: *mut i32,
        native: *mut AmfBool,
    ) -> AmfResult,
    pub GetNumOfMemoryTypes: unsafe extern "system" fn(pThis: *mut AMFIOCaps) -> i32,
    pub GetMemoryTypeAt: unsafe extern "system" fn(
        pThis: *mut AMFIOCaps,
        index: i32,
        memType: *mut i32,
        native: *mut AmfBool,
    ) -> AmfResult,
    pub IsInterlacedSupported: unsafe extern "system" fn(pThis: *mut AMFIOCaps) -> AmfBool,
}

// ---- AMFCaps ----

#[repr(C)]
pub struct AMFCaps {
    pub pVtbl: *const AMFCapsVtbl,
}

#[repr(C)]
pub struct AMFCapsVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFCaps) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFCaps) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFCaps,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFPropertyStorage (3..13)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFCaps,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AmfResult,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFCaps,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub HasProperty: unsafe extern "system" fn(pThis: *mut AMFCaps, name: *const u16) -> AmfBool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFCaps) -> usize,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFCaps,
        index: usize,
        name: *mut u16,
        nameSize: usize,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFCaps) -> AmfResult,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFCaps,
        pDest: *mut AMFPropertyStorage,
        overwrite: AmfBool,
        deep: AmfBool,
    ) -> AmfResult,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFCaps,
        pDest: *mut AMFPropertyStorage,
        deep: AmfBool,
    ) -> AmfResult,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFCaps, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFCaps, pObserver: *mut c_void),

    // AMFCaps (13..16)
    pub GetAccelerationType: unsafe extern "system" fn(pThis: *mut AMFCaps) -> i32,
    pub GetInputCaps:
        unsafe extern "system" fn(pThis: *mut AMFCaps, input: *mut *mut AMFIOCaps) -> AmfResult,
    pub GetOutputCaps:
        unsafe extern "system" fn(pThis: *mut AMFCaps, output: *mut *mut AMFIOCaps) -> AmfResult,
}

// ---- AMFComponent (Windows MSVC vtable layout) ----

#[repr(C)]
pub struct AMFComponent {
    pub pVtbl: *const AMFComponentVtbl,
}

#[repr(C)]
pub struct AMFComponentVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFPropertyStorage (3..13)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AmfResult,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub HasProperty:
        unsafe extern "system" fn(pThis: *mut AMFComponent, name: *const u16) -> AmfBool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFComponent) -> usize,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        index: usize,
        name: *mut u16,
        nameSize: usize,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AmfResult,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        pDest: *mut AMFPropertyStorage,
        overwrite: AmfBool,
        deep: AmfBool,
    ) -> AmfResult,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        pDest: *mut AMFPropertyStorage,
        deep: AmfBool,
    ) -> AmfResult,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFComponent, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFComponent, pObserver: *mut c_void),

    // AMFPropertyStorageEx (13..17) — Windows MSVC reverses overloaded GetPropertyInfo slots!
    pub GetPropertiesInfoCount: unsafe extern "system" fn(pThis: *mut AMFComponent) -> usize,
    pub GetPropertyInfo: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        ppInfo: *mut *const c_void,
    ) -> AmfResult,
    pub GetPropertyInfoAt: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        index: usize,
        ppInfo: *mut *const c_void,
    ) -> AmfResult,
    pub ValidateProperty: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        name: *const u16,
        value: AMFVariantStruct,
        pOutValidated: *mut AMFVariantStruct,
    ) -> AmfResult,

    // AMFComponent (17..28)
    pub Init: unsafe extern "system" fn(
        pThis: *mut AMFComponent,
        format: i32,
        width: i32,
        height: i32,
    ) -> AmfResult,
    pub ReInit:
        unsafe extern "system" fn(pThis: *mut AMFComponent, width: i32, height: i32) -> AmfResult,
    pub Terminate: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AmfResult,
    pub Drain: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AmfResult,
    pub Flush: unsafe extern "system" fn(pThis: *mut AMFComponent) -> AmfResult,
    pub SubmitInput:
        unsafe extern "system" fn(pThis: *mut AMFComponent, pData: *mut AMFData) -> AmfResult,
    pub QueryOutput:
        unsafe extern "system" fn(pThis: *mut AMFComponent, ppData: *mut *mut AMFData) -> AmfResult,
    pub GetContext: unsafe extern "system" fn(pThis: *mut AMFComponent) -> *mut AMFContext,
    pub SetOutputDataAllocatorCB:
        unsafe extern "system" fn(pThis: *mut AMFComponent, callback: *mut c_void) -> AmfResult,
    pub GetCaps:
        unsafe extern "system" fn(pThis: *mut AMFComponent, ppCaps: *mut *mut AMFCaps) -> AmfResult,
    pub Optimize:
        unsafe extern "system" fn(pThis: *mut AMFComponent, pCallback: *mut c_void) -> AmfResult,
}

// ---- AMFContext ----

#[repr(C)]
pub struct AMFContext {
    pub pVtbl: *const AMFContextVtbl,
}

#[repr(C)]
pub struct AMFContextVtbl {
    // AMFInterface (0..3)
    pub Acquire: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfLong,
    pub Release: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfLong,
    pub QueryInterface: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        interfaceID: *const AMFGuid,
        ppInterface: *mut *mut c_void,
    ) -> AmfResult,

    // AMFPropertyStorage (3..13)
    pub SetProperty: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        name: *const u16,
        value: AMFVariantStruct,
    ) -> AmfResult,
    pub GetProperty: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        name: *const u16,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub HasProperty: unsafe extern "system" fn(pThis: *mut AMFContext, name: *const u16) -> AmfBool,
    pub GetPropertyCount: unsafe extern "system" fn(pThis: *mut AMFContext) -> usize,
    pub GetPropertyAt: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        index: usize,
        name: *mut u16,
        nameSize: usize,
        pValue: *mut AMFVariantStruct,
    ) -> AmfResult,
    pub Clear: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,
    pub AddTo: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDest: *mut AMFPropertyStorage,
        overwrite: AmfBool,
        deep: AmfBool,
    ) -> AmfResult,
    pub CopyTo: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDest: *mut AMFPropertyStorage,
        deep: AmfBool,
    ) -> AmfResult,
    pub AddObserver: unsafe extern "system" fn(pThis: *mut AMFContext, pObserver: *mut c_void),
    pub RemoveObserver: unsafe extern "system" fn(pThis: *mut AMFContext, pObserver: *mut c_void),

    // AMFContext (13..55)
    pub Terminate: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,

    // DX9 (14..18)
    pub InitDX9:
        unsafe extern "system" fn(pThis: *mut AMFContext, pDX9Device: *mut c_void) -> AmfResult,
    pub GetDX9Device:
        unsafe extern "system" fn(pThis: *mut AMFContext, dxVersionRequired: i32) -> *mut c_void,
    pub LockDX9: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,
    pub UnlockDX9: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,

    // DX11 (18..22)
    pub InitDX11: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDX11Device: *mut c_void,
        dxVersionRequired: i32,
    ) -> AmfResult,
    pub GetDX11Device:
        unsafe extern "system" fn(pThis: *mut AMFContext, dxVersionRequired: i32) -> *mut c_void,
    pub LockDX11: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,
    pub UnlockDX11: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,

    // OpenCL (22..30)
    pub InitOpenCL:
        unsafe extern "system" fn(pThis: *mut AMFContext, pCommandQueue: *mut c_void) -> AmfResult,
    pub GetOpenCLContext: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub GetOpenCLCommandQueue: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub GetOpenCLDeviceID: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub GetOpenCLComputeFactory:
        unsafe extern "system" fn(pThis: *mut AMFContext, ppFactory: *mut *mut c_void) -> AmfResult,
    pub InitOpenCLEx:
        unsafe extern "system" fn(pThis: *mut AMFContext, pDevice: *mut c_void) -> AmfResult,
    pub LockOpenCL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,
    pub UnlockOpenCL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,

    // OpenGL (30..35)
    pub InitOpenGL: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        hOpenGLContext: *mut c_void,
        hWindow: *mut c_void,
        hDC: *mut c_void,
    ) -> AmfResult,
    pub GetOpenGLContext: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub GetOpenGLDrawable: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub LockOpenGL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,
    pub UnlockOpenGL: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,

    // XV - Linux (35..39)
    pub InitXV:
        unsafe extern "system" fn(pThis: *mut AMFContext, pXVDevice: *mut c_void) -> AmfResult,
    pub GetXVDevice: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub LockXV: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,
    pub UnlockXV: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,

    // Gralloc - Android (39..43)
    pub InitGralloc:
        unsafe extern "system" fn(pThis: *mut AMFContext, pGrallocDevice: *mut c_void) -> AmfResult,
    pub GetGrallocDevice: unsafe extern "system" fn(pThis: *mut AMFContext) -> *mut c_void,
    pub LockGralloc: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,
    pub UnlockGralloc: unsafe extern "system" fn(pThis: *mut AMFContext) -> AmfResult,

    // Allocation (43..46)
    pub AllocBuffer: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        memType: i32,
        size: usize,
        ppBuffer: *mut *mut AMFBuffer,
    ) -> AmfResult,
    pub AllocSurface: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        memType: i32,
        format: i32,
        width: i32,
        height: i32,
        ppSurface: *mut *mut AMFSurface,
    ) -> AmfResult,
    pub AllocAudioBuffer: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        memType: i32,
        format: i32,
        samples: i32,
        sampleRate: i32,
        channels: i32,
        ppAudioBuffer: *mut *mut c_void,
    ) -> AmfResult,

    // Wrap existing native objects (46..54)
    pub CreateBufferFromHostNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pHostBuffer: *mut c_void,
        size: usize,
        ppBuffer: *mut *mut AMFBuffer,
        pObserver: *mut c_void,
    ) -> AmfResult,
    pub CreateSurfaceFromHostNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        format: i32,
        width: i32,
        height: i32,
        hPitch: i32,
        vPitch: i32,
        pData: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AmfResult,
    pub CreateSurfaceFromDX9Native: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDX9Surface: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AmfResult,
    pub CreateSurfaceFromDX11Native: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pDX11Surface: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AmfResult,
    pub CreateSurfaceFromOpenGLNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        format: i32,
        hGLTextureID: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AmfResult,
    pub CreateSurfaceFromGrallocNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        hGrallocSurface: *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AmfResult,
    pub CreateSurfaceFromOpenCLNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        format: i32,
        width: i32,
        height: i32,
        pClPlanes: *mut *mut c_void,
        ppSurface: *mut *mut AMFSurface,
        pObserver: *mut c_void,
    ) -> AmfResult,
    pub CreateBufferFromOpenCLNative: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        pCLBuffer: *mut c_void,
        size: usize,
        ppBuffer: *mut *mut AMFBuffer,
    ) -> AmfResult,

    // Compute (54)
    pub GetCompute: unsafe extern "system" fn(
        pThis: *mut AMFContext,
        eMemType: i32,
        ppCompute: *mut *mut c_void,
    ) -> AmfResult,
}

// ---------------------------------------------------------------------------
// Cross-Platform Pure-Rust ABI & Configuration Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::mem::{align_of, offset_of, size_of};

    use super::*;

    #[test]
    fn amf_struct_sizes_and_offsets_match_x64_c_abi() {
        let ptr = size_of::<*const c_void>();
        assert_eq!(ptr, 8, "AMF x64 ABI assertions assume 64-bit pointers");

        // Core scalar & geometry types
        assert_eq!(size_of::<AmfLong>(), 4);
        assert_eq!(size_of::<AmfBool>(), 1);
        assert_eq!(size_of::<AmfResult>(), 4);
        assert_eq!(size_of::<AMFGuid>(), 16);
        assert_eq!(size_of::<AMFSize>(), 8);
        assert_eq!(size_of::<AMFPoint>(), 8);
        assert_eq!(size_of::<AMFRate>(), 8);
        assert_eq!(size_of::<AMFRatio>(), 8);
        assert_eq!(size_of::<AMFRect>(), 16);
        assert_eq!(size_of::<AMFFloatVector4D>(), 16);
        assert_eq!(size_of::<AMFColor>(), 4);
        assert_eq!(align_of::<AMFColor>(), 1);

        // AMFVariantStruct: 4-byte enum + 4-byte pad + 16-byte 8-aligned union = 24 bytes
        assert_eq!(size_of::<AMFVariantUnion>(), 16);
        assert_eq!(align_of::<AMFVariantUnion>(), 8);
        assert_eq!(size_of::<AMFVariantStruct>(), 24);
        assert_eq!(align_of::<AMFVariantStruct>(), 8);
        assert_eq!(offset_of!(AMFVariantStruct, type_), 0);
        assert_eq!(offset_of!(AMFVariantStruct, data), 8);

        // Exact vtable slot counts matching GPUOpen AMF 1.4.x / 1.5.x C headers
        assert_eq!(size_of::<AMFFactoryVtbl>(), 7 * ptr);
        assert_eq!(size_of::<AMFInterfaceVtbl>(), 3 * ptr);
        assert_eq!(size_of::<AMFPropertyStorageVtbl>(), 13 * ptr);
        assert_eq!(size_of::<AMFDataVtbl>(), 23 * ptr);
        assert_eq!(size_of::<AMFBufferVtbl>(), 28 * ptr);
        assert_eq!(size_of::<AMFSurfaceVtbl>(), 33 * ptr);
        assert_eq!(size_of::<AMFIOCapsVtbl>(), 11 * ptr);
        assert_eq!(size_of::<AMFCapsVtbl>(), 16 * ptr);
        assert_eq!(size_of::<AMFComponentVtbl>(), 28 * ptr);
        assert_eq!(size_of::<AMFContextVtbl>(), 55 * ptr);

        // Critical vtable slot indices
        assert_eq!(offset_of!(AMFFactoryVtbl, CreateContext), 0 * ptr);
        assert_eq!(offset_of!(AMFFactoryVtbl, CreateComponent), 1 * ptr);
        assert_eq!(offset_of!(AMFFactoryVtbl, GetTrace), 5 * ptr);

        assert_eq!(offset_of!(AMFContextVtbl, Release), 1 * ptr);
        assert_eq!(offset_of!(AMFContextVtbl, SetProperty), 3 * ptr);
        assert_eq!(offset_of!(AMFContextVtbl, Terminate), 13 * ptr);
        assert_eq!(offset_of!(AMFContextVtbl, InitDX11), 18 * ptr);
        assert_eq!(offset_of!(AMFContextVtbl, UnlockDX11), 21 * ptr);
        assert_eq!(offset_of!(AMFContextVtbl, AllocBuffer), 43 * ptr);
        assert_eq!(
            offset_of!(AMFContextVtbl, CreateSurfaceFromDX11Native),
            49 * ptr
        );
        assert_eq!(offset_of!(AMFContextVtbl, GetCompute), 54 * ptr);

        // AMFComponentVtbl (Windows MSVC reverses overloaded GetPropertyInfo slots)
        assert_eq!(offset_of!(AMFComponentVtbl, SetProperty), 3 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, GetProperty), 4 * ptr);
        assert_eq!(
            offset_of!(AMFComponentVtbl, GetPropertiesInfoCount),
            13 * ptr
        );
        assert_eq!(offset_of!(AMFComponentVtbl, GetPropertyInfo), 14 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, GetPropertyInfoAt), 15 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, ValidateProperty), 16 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, Init), 17 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, ReInit), 18 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, Terminate), 19 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, Drain), 20 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, Flush), 21 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, SubmitInput), 22 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, QueryOutput), 23 * ptr);
        assert_eq!(offset_of!(AMFComponentVtbl, GetCaps), 26 * ptr);

        assert_eq!(offset_of!(AMFDataVtbl, SetPts), 19 * ptr);
        assert_eq!(offset_of!(AMFDataVtbl, GetPts), 20 * ptr);
        assert_eq!(offset_of!(AMFDataVtbl, SetDuration), 21 * ptr);

        assert_eq!(offset_of!(AMFBufferVtbl, SetSize), 23 * ptr);
        assert_eq!(offset_of!(AMFBufferVtbl, GetSize), 24 * ptr);
        assert_eq!(offset_of!(AMFBufferVtbl, GetNative), 25 * ptr);

        assert_eq!(offset_of!(AMFSurfaceVtbl, GetFormat), 23 * ptr);
        assert_eq!(offset_of!(AMFSurfaceVtbl, SetCrop), 29 * ptr);

        assert_eq!(offset_of!(AMFCapsVtbl, GetAccelerationType), 13 * ptr);
        assert_eq!(offset_of!(AMFCapsVtbl, GetInputCaps), 14 * ptr);
        assert_eq!(offset_of!(AMFCapsVtbl, GetOutputCaps), 15 * ptr);

        assert_eq!(offset_of!(AMFIOCapsVtbl, GetNumOfFormats), 6 * ptr);
        assert_eq!(offset_of!(AMFIOCapsVtbl, GetFormatAt), 7 * ptr);
    }

    #[test]
    fn amf_version_negotiation_handles_1_4_and_1_5_runtimes() {
        // Test box runtime: amfrt64.dll 1.4.37.0
        let v1437 = amf_make_full_version(1, 4, 37, 0);
        assert_eq!(amf_decode_version(v1437), (1, 4, 37, 0));
        let neg = AmfApiVersion::negotiate(v1437).expect("1.4.37.0 should negotiate");
        assert_eq!(neg.init_version, v1437);
        assert!(neg.supports_p010);
        assert_eq!(neg.display_string(), "1.4.37");

        // Older 1.4.29.0: accepted for 8-bit NV12, P010 disabled (< 1.4.32.0)
        let v1429 = amf_make_full_version(1, 4, 29, 0);
        let neg_old = AmfApiVersion::negotiate(v1429).expect("1.4.29.0 should negotiate");
        assert_eq!(neg_old.init_version, v1429);
        assert!(!neg_old.supports_p010);

        // Exact P010 boundary 1.4.32.0
        let v1432 = amf_make_full_version(1, 4, 32, 0);
        assert!(AmfApiVersion::negotiate(v1432).unwrap().supports_p010);

        // Newer 1.5.9.0 clamps init_version to AMF_MAX_TARGET_VERSION (1.5.3.0)
        let v159 = amf_make_full_version(1, 5, 9, 4);
        let neg_future = AmfApiVersion::negotiate(v159).expect("1.5.x should negotiate");
        assert_eq!(neg_future.init_version, AMF_MAX_TARGET_VERSION);
        assert!(neg_future.supports_p010);
        assert_eq!(neg_future.display_string(), "1.5.9.4");

        // Too old (1.3.x) or incompatible major (2.0.0) rejected
        assert_eq!(
            AmfApiVersion::negotiate(amf_make_full_version(1, 3, 9, 0)),
            None
        );
        assert_eq!(
            AmfApiVersion::negotiate(amf_make_full_version(2, 0, 0, 0)),
            None
        );
        assert_eq!(AmfApiVersion::negotiate(0), None);
    }

    #[test]
    fn amf_wide_strings_and_variants_encode_cleanly() {
        let decode_z = |w: &[u16]| -> String {
            assert_eq!(*w.last().unwrap(), 0);
            String::from_utf16(&w[..w.len() - 1]).unwrap()
        };
        assert_eq!(
            decode_z(&AMF_VIDEO_ENCODER_VCE_AVC),
            "AMFVideoEncoderVCE_AVC"
        );
        assert_eq!(decode_z(&AMF_VIDEO_ENCODER_HEVC), "AMFVideoEncoderHW_HEVC");
        assert_eq!(decode_z(&AMF_VIDEO_ENCODER_AV1), "AMFVideoEncoderHW_AV1");
        assert_eq!(
            decode_z(&AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE),
            "ForcePictureType"
        );
        assert_eq!(
            decode_z(&AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE),
            "HevcForcePictureType"
        );
        assert_eq!(
            decode_z(&AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE),
            "Av1ForceFrameType"
        );

        let v_bool = AMFVariantStruct::from_bool(true);
        assert_eq!(v_bool.type_, AMF_VARIANT_BOOL);
        assert_eq!(v_bool.as_bool(), Some(true));
        assert_eq!(v_bool.as_i64(), Some(1));

        let v_i64 = AMFVariantStruct::from_i64(25_000_000);
        assert_eq!(v_i64.type_, AMF_VARIANT_INT64);
        assert_eq!(v_i64.as_i64(), Some(25_000_000));
        assert_eq!(v_i64.as_interface(), None);

        let v_size = AMFVariantStruct::from_size(1920, 1080);
        assert_eq!(v_size.type_, AMF_VARIANT_SIZE);
        assert_eq!(
            unsafe { v_size.data.sizeValue },
            AMFSize {
                width: 1920,
                height: 1080
            }
        );

        let v_rate = AMFVariantStruct::from_rate(120, 1);
        assert_eq!(v_rate.type_, AMF_VARIANT_RATE);
        assert_eq!(
            unsafe { v_rate.data.rateValue },
            AMFRate { num: 120, den: 1 }
        );
    }

    #[test]
    fn amf_codec_enums_respect_h264_hevc_av1_divergences() {
        // AV1 swaps LOW_LATENCY (1) and ULTRA_LOW_LATENCY (2) compared to H.264/HEVC
        assert_eq!(AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY, 1);
        assert_eq!(AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY, 1);
        assert_eq!(AMF_VIDEO_ENCODER_AV1_USAGE_ULTRA_LOW_LATENCY, 2);

        // H.264 has CBR=1, LCVBR=3; HEVC and AV1 have LCVBR=1, CBR=3
        assert_eq!(AmfRateControlMode::Cbr.h264_enum(), 1);
        assert_eq!(AmfRateControlMode::LatencyVbr.h264_enum(), 3);
        assert_eq!(AmfRateControlMode::Cbr.hevc_enum(), 3);
        assert_eq!(AmfRateControlMode::LatencyVbr.hevc_enum(), 1);
        assert_eq!(AmfRateControlMode::Cbr.av1_enum(), 3);
        assert_eq!(AmfRateControlMode::LatencyVbr.av1_enum(), 1);

        // Quality preset numerical values differ across all 3 codecs
        assert_eq!(AmfQualityPreset::Speed.h264_enum(), 1);
        assert_eq!(AmfQualityPreset::Speed.hevc_enum(), 10);
        assert_eq!(AmfQualityPreset::Speed.av1_enum(), 100);
    }

    #[test]
    fn amf_config_parsers_vbv_and_fallback_plans() {
        assert_eq!(parse_amf_preset(None), AmfQualityPreset::Speed);
        assert_eq!(
            parse_amf_preset(Some("balanced")),
            AmfQualityPreset::Balanced
        );
        assert_eq!(parse_amf_preset(Some("QUALITY")), AmfQualityPreset::Quality);

        assert_eq!(parse_amf_rc_mode(None), AmfRateControlMode::PeakVbr);
        assert_eq!(parse_amf_rc_mode(Some("cbr")), AmfRateControlMode::Cbr);
        assert_eq!(
            parse_amf_rc_mode(Some("LCVBR")),
            AmfRateControlMode::LatencyVbr
        );

        assert_eq!(parse_amf_vbv_kb(None), None);
        assert_eq!(parse_amf_vbv_kb(Some("16")), Some(64));
        assert_eq!(parse_amf_vbv_kb(Some("256")), Some(256));
        assert_eq!(parse_amf_vbv_kb(Some("4096")), Some(1024));

        assert!(!parse_amf_intra_refresh(None));
        assert!(parse_amf_intra_refresh(Some("1")));
        assert!(parse_amf_intra_refresh(Some("true")));

        // VBV parity with NVENC: 20 Mbps @ 60 fps => 5 * (20M / 60) = 1,666,665 bits
        assert_eq!(amf_vbv_buffer_bits(20_000_000, 60), 1_666_666);
        assert_eq!(amf_vbv_buffer_bits(5_000_000, 120), 64 * 1024 * 8);
        assert_eq!(amf_vbv_buffer_bits(150_000_000, 60), 512 * 1024 * 8);
        assert_eq!(
            amf_effective_vbv_bits(20_000_000, 60, Some(300)),
            300 * 1024 * 8
        );

        // Peak bitrate ceiling
        assert_eq!(
            amf_max_bitrate(20_000_000, AmfRateControlMode::PeakVbr),
            30_000_000
        );
        assert_eq!(
            amf_max_bitrate(120_000_000, AmfRateControlMode::LatencyVbr),
            150_000_000
        );
        assert_eq!(
            amf_max_bitrate(20_000_000, AmfRateControlMode::Cbr),
            20_000_000
        );

        // RC fallback ladder
        assert_eq!(
            amf_init_rc_fallback_plan(AmfRateControlMode::PeakVbr),
            vec![
                AmfRateControlMode::PeakVbr,
                AmfRateControlMode::LatencyVbr,
                AmfRateControlMode::Cbr
            ]
        );
        assert_eq!(
            amf_init_rc_fallback_plan(AmfRateControlMode::Cbr),
            vec![AmfRateControlMode::Cbr]
        );

        // Intra-refresh units per slot: 1080p @ 60 fps => 120*68 = 8160 MBs / 20 frames = 408
        assert_eq!(amf_intra_refresh_units_per_slot(1920, 1080, 60, 16), 408);
        // 1080p HEVC 64x64 CTBs: 30*17 = 510 CTBs / 20 frames = 26
        assert_eq!(amf_intra_refresh_units_per_slot(1920, 1080, 60, 64), 26);

        // DXGI -> AMF surface format mapping
        assert_eq!(
            dxgi_format_to_amf_surface_format(103),
            Some(AMF_SURFACE_NV12)
        );
        assert_eq!(
            dxgi_format_to_amf_surface_format(104),
            Some(AMF_SURFACE_P010)
        );
        assert_eq!(
            dxgi_format_to_amf_surface_format(87),
            Some(AMF_SURFACE_BGRA)
        );
        assert_eq!(dxgi_format_to_amf_surface_format(999), None);

        // AV1 QIndex -> QP mapping
        assert_eq!(av1_qindex_to_qp(-1), None);
        assert_eq!(av1_qindex_to_qp(0), Some(0));
        assert_eq!(av1_qindex_to_qp(100), Some(25));
        assert_eq!(av1_qindex_to_qp(255), Some(63));
    }
}
