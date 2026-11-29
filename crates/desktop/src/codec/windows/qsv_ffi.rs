//! Intel oneVPL 2.x / Media SDK (MFX 1.x) C ABI definitions, version negotiation,
//! runtime DLL candidate ordering, and pure rate-control / surface-format helpers.
//!
//! Kept completely free of Win32/D3D11 crate dependencies so ABI size/offset
//! assertions, version negotiation, bitrate multiplier math, and configuration
//! unit tests run cleanly cross-platform (including macOS/Linux via
//! `rustc --edition 2024 --test -D warnings crates/desktop/src/codec/windows/qsv_ffi.rs`).

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::c_void;

// ---------------------------------------------------------------------------
// Basic MFX Scalar & Opaque Handle Types (Windows x86_64 MSVC LLP64 ABI)
// ---------------------------------------------------------------------------

pub type MfxStatus = i32;
pub type MfxImpl = i32;
pub type MfxHdl = *mut c_void;
pub type MfxMemId = *mut c_void;
pub type MfxSession = *mut c_void;
pub type MfxSyncPoint = *mut c_void;
pub type MfxLoader = *mut c_void;
pub type MfxConfig = *mut c_void;

// ---------------------------------------------------------------------------
// Runtime DLL Load Order (oneVPL 2.x dispatcher -> GPU RT -> legacy MSDK 1.x)
// ---------------------------------------------------------------------------

/// Candidate Intel oneVPL / Media SDK runtime DLLs probed via `LoadLibraryW`.
///
/// Ordered to prefer Intel's official oneVPL 2.x dispatcher (`libvpl.dll`),
/// followed by the direct Intel GPU runtime DLL installed by modern Arc/Iris Xe
/// drivers (`libmfx64-gen.dll`), and finally the legacy Media SDK hardware
/// runtime (`libmfxhw64.dll`) for older Gen9–Gen11 iGPUs.
pub const QSV_RUNTIME_DLLS: &[&str] = &["libvpl.dll", "libmfx64-gen.dll", "libmfxhw64.dll"];

// ---------------------------------------------------------------------------
// FourCC Helper & Codec / Pixel Format Identifiers
// ---------------------------------------------------------------------------

pub const fn mfx_makefourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const MFX_CODEC_AVC: u32 = mfx_makefourcc(b'A', b'V', b'C', b' ');
pub const MFX_CODEC_HEVC: u32 = mfx_makefourcc(b'H', b'E', b'V', b'C');
pub const MFX_CODEC_AV1: u32 = mfx_makefourcc(b'A', b'V', b'1', b' ');

pub const MFX_FOURCC_NV12: u32 = mfx_makefourcc(b'N', b'V', b'1', b'2');
pub const MFX_FOURCC_P010: u32 = mfx_makefourcc(b'P', b'0', b'1', b'0');
pub const MFX_FOURCC_P8: u32 = 41; // D3DFMT_P8 used for internal opaque allocs

/// Extension buffer IDs (`mfxstructures.h`).
pub const MFX_EXTBUFF_CODING_OPTION: u32 = mfx_makefourcc(b'C', b'D', b'O', b'P');
pub const MFX_EXTBUFF_CODING_OPTION2: u32 = mfx_makefourcc(b'C', b'D', b'O', b'2');
pub const MFX_EXTBUFF_CODING_OPTION3: u32 = mfx_makefourcc(b'C', b'D', b'O', b'3');
pub const MFX_EXTBUFF_VIDEO_SIGNAL_INFO: u32 = mfx_makefourcc(b'V', b'S', b'I', b'N');
pub const MFX_EXTBUFF_CODING_OPTION_SPSPPS: u32 = mfx_makefourcc(b'C', b'O', b'S', b'P');
pub const MFX_EXTBUFF_CODING_OPTION_VPS: u32 = mfx_makefourcc(b'C', b'O', b'V', b'P');

// ---------------------------------------------------------------------------
// MFX Status Codes (`mfxdefs.h`)
// ---------------------------------------------------------------------------

pub const MFX_ERR_NONE: MfxStatus = 0;
pub const MFX_ERR_UNKNOWN: MfxStatus = -1;
pub const MFX_ERR_NULL_PTR: MfxStatus = -2;
pub const MFX_ERR_UNSUPPORTED: MfxStatus = -3;
pub const MFX_ERR_MEMORY_ALLOC: MfxStatus = -4;
pub const MFX_ERR_NOT_ENOUGH_BUFFER: MfxStatus = -5;
pub const MFX_ERR_INVALID_HANDLE: MfxStatus = -6;
pub const MFX_ERR_LOCK_MEMORY: MfxStatus = -7;
pub const MFX_ERR_NOT_INITIALIZED: MfxStatus = -8;
pub const MFX_ERR_NOT_FOUND: MfxStatus = -9;
pub const MFX_ERR_MORE_DATA: MfxStatus = -10;
pub const MFX_ERR_MORE_SURFACE: MfxStatus = -11;
pub const MFX_ERR_ABORTED: MfxStatus = -12;
pub const MFX_ERR_DEVICE_LOST: MfxStatus = -13;
pub const MFX_ERR_INCOMPATIBLE_VIDEO_PARAM: MfxStatus = -14;
pub const MFX_ERR_INVALID_VIDEO_PARAM: MfxStatus = -15;
pub const MFX_ERR_UNDEFINED_BEHAVIOR: MfxStatus = -16;
pub const MFX_ERR_DEVICE_FAILED: MfxStatus = -17;
pub const MFX_ERR_MORE_BITSTREAM: MfxStatus = -18;
pub const MFX_ERR_GPU_HANG: MfxStatus = -21;
pub const MFX_ERR_REALLOC_SURFACE: MfxStatus = -22;

pub const MFX_WRN_IN_EXECUTION: MfxStatus = 1;
pub const MFX_WRN_DEVICE_BUSY: MfxStatus = 2;
pub const MFX_WRN_VIDEO_PARAM_CHANGED: MfxStatus = 3;
pub const MFX_WRN_PARTIAL_ACCELERATION: MfxStatus = 4;
pub const MFX_WRN_INCOMPATIBLE_VIDEO_PARAM: MfxStatus = 5;
pub const MFX_WRN_VALUE_NOT_CHANGED: MfxStatus = 6;
pub const MFX_WRN_OUT_OF_RANGE: MfxStatus = 7;
pub const MFX_WRN_FILTER_SKIPPED: MfxStatus = 12;

pub const fn mfx_status_name(status: MfxStatus) -> &'static str {
    match status {
        MFX_ERR_NONE => "MFX_ERR_NONE",
        MFX_ERR_UNKNOWN => "MFX_ERR_UNKNOWN",
        MFX_ERR_NULL_PTR => "MFX_ERR_NULL_PTR",
        MFX_ERR_UNSUPPORTED => "MFX_ERR_UNSUPPORTED",
        MFX_ERR_MEMORY_ALLOC => "MFX_ERR_MEMORY_ALLOC",
        MFX_ERR_NOT_ENOUGH_BUFFER => "MFX_ERR_NOT_ENOUGH_BUFFER",
        MFX_ERR_INVALID_HANDLE => "MFX_ERR_INVALID_HANDLE",
        MFX_ERR_LOCK_MEMORY => "MFX_ERR_LOCK_MEMORY",
        MFX_ERR_NOT_INITIALIZED => "MFX_ERR_NOT_INITIALIZED",
        MFX_ERR_NOT_FOUND => "MFX_ERR_NOT_FOUND",
        MFX_ERR_MORE_DATA => "MFX_ERR_MORE_DATA",
        MFX_ERR_MORE_SURFACE => "MFX_ERR_MORE_SURFACE",
        MFX_ERR_ABORTED => "MFX_ERR_ABORTED",
        MFX_ERR_DEVICE_LOST => "MFX_ERR_DEVICE_LOST",
        MFX_ERR_INCOMPATIBLE_VIDEO_PARAM => "MFX_ERR_INCOMPATIBLE_VIDEO_PARAM",
        MFX_ERR_INVALID_VIDEO_PARAM => "MFX_ERR_INVALID_VIDEO_PARAM",
        MFX_ERR_UNDEFINED_BEHAVIOR => "MFX_ERR_UNDEFINED_BEHAVIOR",
        MFX_ERR_DEVICE_FAILED => "MFX_ERR_DEVICE_FAILED",
        MFX_ERR_MORE_BITSTREAM => "MFX_ERR_MORE_BITSTREAM",
        MFX_ERR_GPU_HANG => "MFX_ERR_GPU_HANG",
        MFX_ERR_REALLOC_SURFACE => "MFX_ERR_REALLOC_SURFACE",
        MFX_WRN_IN_EXECUTION => "MFX_WRN_IN_EXECUTION",
        MFX_WRN_DEVICE_BUSY => "MFX_WRN_DEVICE_BUSY",
        MFX_WRN_VIDEO_PARAM_CHANGED => "MFX_WRN_VIDEO_PARAM_CHANGED",
        MFX_WRN_PARTIAL_ACCELERATION => "MFX_WRN_PARTIAL_ACCELERATION",
        MFX_WRN_INCOMPATIBLE_VIDEO_PARAM => "MFX_WRN_INCOMPATIBLE_VIDEO_PARAM",
        MFX_WRN_VALUE_NOT_CHANGED => "MFX_WRN_VALUE_NOT_CHANGED",
        MFX_WRN_OUT_OF_RANGE => "MFX_WRN_OUT_OF_RANGE",
        MFX_WRN_FILTER_SKIPPED => "MFX_WRN_FILTER_SKIPPED",
        _ if status > 0 => "MFX_WRN_UNKNOWN",
        _ => "MFX_ERR_OTHER",
    }
}

/// Returns `true` for non-negative MFX status values (`MFX_ERR_NONE` or benign warnings).
pub const fn mfx_succeeded(status: MfxStatus) -> bool {
    status >= MFX_ERR_NONE
}

// ---------------------------------------------------------------------------
// Implementation, Handle, Memory, Coding & Frame Constants
// ---------------------------------------------------------------------------

/// `mfxIMPL` flags (`mfxcommon.h`).
pub const MFX_IMPL_AUTO: MfxImpl = 0x0000;
pub const MFX_IMPL_SOFTWARE: MfxImpl = 0x0001;
pub const MFX_IMPL_HARDWARE: MfxImpl = 0x0002;
pub const MFX_IMPL_AUTO_ANY: MfxImpl = 0x0003;
pub const MFX_IMPL_HARDWARE_ANY: MfxImpl = 0x0004;
pub const MFX_IMPL_VIA_D3D11: MfxImpl = 0x0300;
pub const MFX_IMPL_BASE_MASK: MfxImpl = 0x00FF;

/// oneVPL 2.x dispatcher filter values (`mfxdefs.h`, `mfxcommon.h`).
pub const MFX_IMPL_TYPE_SOFTWARE: u32 = 0x0001;
pub const MFX_IMPL_TYPE_HARDWARE: u32 = 0x0002;
pub const MFX_ACCEL_MODE_VIA_D3D11: u32 = 0x0300;
pub const MFX_VARIANT_TYPE_UNSET: u32 = 0;
pub const MFX_VARIANT_TYPE_U32: u32 = 5;

/// `mfxHandleType` (`mfxstructures.h`).
pub const MFX_HANDLE_D3D9_DEVICE_MANAGER: i32 = 1;
pub const MFX_HANDLE_D3D11_DEVICE: i32 = 2;
pub const MFX_HANDLE_VA_DISPLAY: i32 = 3;

/// `mfxIOPattern` (`mfxstructures.h`).
pub const MFX_IOPATTERN_IN_VIDEO_MEMORY: u16 = 0x01;
pub const MFX_IOPATTERN_IN_SYSTEM_MEMORY: u16 = 0x02;

/// `mfxMemType` (`mfxstructures.h`).
pub const MFX_MEMTYPE_DXVA2_DECODER_TARGET: u16 = 0x0010;
pub const MFX_MEMTYPE_VIDEO_MEMORY_DECODER_TARGET: u16 = MFX_MEMTYPE_DXVA2_DECODER_TARGET;
pub const MFX_MEMTYPE_EXTERNAL_FRAME: u16 = 0x0002;
pub const MFX_MEMTYPE_INTERNAL_FRAME: u16 = 0x0004;
pub const MFX_MEMTYPE_FROM_ENCODE: u16 = 0x0100;

/// Chroma format & picture structure (`mfxstructures.h`).
pub const MFX_CHROMAFORMAT_YUV420: u16 = 1;
pub const MFX_PICSTRUCT_PROGRESSIVE: u16 = 1;

/// Tri-state coding options (`mfxstructures.h`).
pub const MFX_CODINGOPTION_UNKNOWN: u16 = 0x00;
pub const MFX_CODINGOPTION_ON: u16 = 0x10;
pub const MFX_CODINGOPTION_OFF: u16 = 0x20;

/// TargetUsage (`1` = best quality .. `7` = best speed).
pub const MFX_TARGETUSAGE_BEST_QUALITY: u16 = 1;
pub const MFX_TARGETUSAGE_BALANCED: u16 = 4;
pub const MFX_TARGETUSAGE_BEST_SPEED: u16 = 7;

/// GOP flags (`mfxstructures.h`).
pub const MFX_GOP_CLOSED: u16 = 1;
pub const MFX_GOP_STRICT: u16 = 2;

/// Rate control methods (`mfxstructures.h`).
pub const MFX_RATECONTROL_CBR: u16 = 1;
pub const MFX_RATECONTROL_VBR: u16 = 2;
pub const MFX_RATECONTROL_CQP: u16 = 3;
pub const MFX_RATECONTROL_AVBR: u16 = 4;
pub const MFX_RATECONTROL_VCM: u16 = 13;
pub const MFX_RATECONTROL_QVBR: u16 = 14;

/// Profiles (`mfxstructures.h`).
pub const MFX_PROFILE_AVC_MAIN: u16 = 77;
pub const MFX_PROFILE_AVC_HIGH: u16 = 100;
pub const MFX_PROFILE_HEVC_MAIN: u16 = 1;
pub const MFX_PROFILE_HEVC_MAIN10: u16 = 2;
pub const MFX_PROFILE_AV1_MAIN: u16 = 1;

/// Frame type flags (`mfxEncodeCtrl::FrameType` and `mfxBitstream::FrameType`).
pub const MFX_FRAMETYPE_UNKNOWN: u16 = 0x0000;
pub const MFX_FRAMETYPE_I: u16 = 0x0001;
pub const MFX_FRAMETYPE_P: u16 = 0x0002;
pub const MFX_FRAMETYPE_B: u16 = 0x0004;
pub const MFX_FRAMETYPE_REF: u16 = 0x0040;
pub const MFX_FRAMETYPE_IDR: u16 = 0x0080;
pub const MFX_FRAMETYPE_FORCE_IDR: u16 = MFX_FRAMETYPE_I | MFX_FRAMETYPE_REF | MFX_FRAMETYPE_IDR;

/// `mfxExtCodingOption3::ScenarioInfo` values.
pub const MFX_SCENARIO_UNKNOWN: u16 = 0;
pub const MFX_SCENARIO_DISPLAY_REMOTING: u16 = 1;
pub const MFX_SCENARIO_REMOTE_GAMING: u16 = 8;

/// `mfxExtCodingOption2::IntRefType` values.
pub const MFX_REFRESH_NO: u16 = 0;
pub const MFX_REFRESH_VERTICAL: u16 = 1;
pub const MFX_REFRESH_HORIZONTAL: u16 = 2;

/// `mfxExtCodingOption2::BRefType` values.
pub const MFX_B_REF_OFF: u16 = 1;

/// `mfxBitstream::DataFlag` values.
pub const MFX_BITSTREAM_COMPLETE_FRAME: u16 = 0x0001;

/// DXGI format numbers for pure-Rust mapping without Win32 crate deps.
pub const DXGI_FORMAT_NV12_RAW: i32 = 103;
pub const DXGI_FORMAT_P010_RAW: i32 = 104;

// ---------------------------------------------------------------------------
// Version Negotiation & Configuration Helpers
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct mfxVersion {
    pub Minor: u16,
    pub Major: u16,
}

impl mfxVersion {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self {
            Minor: minor,
            Major: major,
        }
    }

    pub const fn packed(self) -> u32 {
        ((self.Major as u32) << 16) | (self.Minor as u32)
    }

    /// True if this runtime supports Intel oneVPL 2.x APIs (including AV1 hardware encode).
    pub const fn is_vpl2(self) -> bool {
        self.Major >= 2
    }

    /// True if this runtime supports HEVC Main10 (P010) and `mfxExtCodingOption3` LowDelayBRC.
    pub const fn supports_p010(self) -> bool {
        self.Major >= 2 || (self.Major == 1 && self.Minor >= 19)
    }

    /// True if this runtime supports AV1 encoding (oneVPL 2.5+).
    pub const fn supports_av1(self) -> bool {
        self.Major > 2 || (self.Major == 2 && self.Minor >= 5)
    }

    pub fn display_string(self) -> String {
        format!("{}.{}", self.Major, self.Minor)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct mfxStructVersion {
    pub Minor: u8,
    pub Major: u8,
}

/// Minimum MFX API version accepted for hardware H.264/HEVC encoding (1.16+).
pub const MFX_MIN_API_VERSION: mfxVersion = mfxVersion::new(1, 16);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QsvApiVersion {
    pub version: mfxVersion,
    pub is_vpl2: bool,
    pub supports_p010: bool,
    pub supports_av1: bool,
}

impl QsvApiVersion {
    pub const fn negotiate(reported: mfxVersion) -> Option<Self> {
        if reported.Major == 0 || (reported.Major == 1 && reported.Minor < 16) {
            return None;
        }
        Some(Self {
            version: reported,
            is_vpl2: reported.is_vpl2(),
            supports_p010: reported.supports_p010(),
            supports_av1: reported.supports_av1(),
        })
    }

    pub fn display_string(self) -> String {
        if self.is_vpl2 {
            format!("oneVPL {}", self.version.display_string())
        } else {
            format!("MSDK {}", self.version.display_string())
        }
    }
}

/// Per-frame encoded output metadata returned by `QsvEncoder::encode_texture`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QsvFrameInfo {
    pub bytes: usize,
    pub is_keyframe: bool,
    pub frame_type: u16,
    pub avg_qp: Option<u32>,
}

/// Snapshot of active QSV encoder settings surfaced in debug telemetry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QsvConfigSummary {
    pub api_version: String,
    pub runtime_dll: &'static str,
    pub preset: &'static str,
    pub rc_mode: &'static str,
    pub multipass: &'static str,
    pub vbv_kb: u32,
    pub intra_refresh: bool,
    pub p010: bool,
    pub low_power: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QsvTargetUsage {
    Speed,
    Balanced,
    Quality,
}

impl QsvTargetUsage {
    pub const fn as_mfx(self) -> u16 {
        match self {
            Self::Speed => MFX_TARGETUSAGE_BEST_SPEED,
            Self::Balanced => MFX_TARGETUSAGE_BALANCED,
            Self::Quality => MFX_TARGETUSAGE_BEST_QUALITY,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Speed => "tu7-speed",
            Self::Balanced => "tu4-balanced",
            Self::Quality => "tu1-quality",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QsvRateControlMode {
    Cbr,
    Vbr,
}

impl QsvRateControlMode {
    pub const fn as_mfx(self) -> u16 {
        match self {
            Self::Cbr => MFX_RATECONTROL_CBR,
            Self::Vbr => MFX_RATECONTROL_VBR,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Cbr => "cbr",
            Self::Vbr => "vbr",
        }
    }
}

pub fn parse_qsv_preset(value: Option<&str>) -> QsvTargetUsage {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("balanced") || v.eq_ignore_ascii_case("tu4") => {
            QsvTargetUsage::Balanced
        }
        Some(v) if v.eq_ignore_ascii_case("quality") || v.eq_ignore_ascii_case("tu1") => {
            QsvTargetUsage::Quality
        }
        _ => QsvTargetUsage::Speed,
    }
}

pub fn env_qsv_preset() -> QsvTargetUsage {
    let val = std::env::var("REMOTERS_QSV_PRESET").ok();
    parse_qsv_preset(val.as_deref())
}

pub fn parse_qsv_rc_mode(value: Option<&str>) -> QsvRateControlMode {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("vbr") => QsvRateControlMode::Vbr,
        _ => QsvRateControlMode::Cbr,
    }
}

pub fn env_qsv_rc_mode() -> QsvRateControlMode {
    let val = std::env::var("REMOTERS_QSV_RC").ok();
    parse_qsv_rc_mode(val.as_deref())
}

pub fn parse_qsv_low_power(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no")
                || v.eq_ignore_ascii_case("off") =>
        {
            false
        }
        _ => true,
    }
}

pub fn env_qsv_low_power() -> bool {
    let val = std::env::var("REMOTERS_QSV_LOW_POWER").ok();
    parse_qsv_low_power(val.as_deref())
}

/// Computes QSV `BRCParamMultiplier`, `TargetKbps`, `MaxKbps`, `BufferSizeInKB`,
/// and `InitialDelayInKB` without overflowing `mfxU16` (even at 100+ Mbps).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QsvBrcParams {
    pub multiplier: u16,
    pub target_kbps: u16,
    pub max_kbps: u16,
    pub buffer_size_kb: u16,
    pub initial_delay_kb: u16,
    pub effective_vbv_kb: u32,
}

pub fn compute_qsv_brc_params(
    bitrate_bps: u32,
    fps: u32,
    rc_mode: QsvRateControlMode,
) -> QsvBrcParams {
    let fps = fps.max(1);
    let target_kbps_u32 = (bitrate_bps / 1_000).clamp(500, 200_000);
    let max_kbps_u32 = match rc_mode {
        QsvRateControlMode::Cbr => target_kbps_u32,
        QsvRateControlMode::Vbr => target_kbps_u32
            .saturating_mul(3)
            .saturating_div(2)
            .min(200_000),
    };
    // Low-latency VBV: ~5 frames of bitrate clamped to [64 KiB, 512 KiB], matching NVENC/AMF.
    let frame_bits = u64::from(bitrate_bps) / u64::from(fps);
    let vbv_bits = (frame_bits * 5).clamp(64 * 1024 * 8, 512 * 1024 * 8);
    let vbv_kb_u32 = ((vbv_bits / (8 * 1024)) as u32).max(64);
    let init_delay_kb_u32 = (vbv_kb_u32 / 2).max(32);

    let max_val = max_kbps_u32.max(vbv_kb_u32);
    let multiplier = if max_val > u32::from(u16::MAX) {
        max_val.div_ceil(u32::from(u16::MAX)) as u16
    } else {
        1
    };
    let mult = u32::from(multiplier);
    QsvBrcParams {
        multiplier,
        target_kbps: (target_kbps_u32 / mult).max(1) as u16,
        max_kbps: (max_kbps_u32 / mult).max(1) as u16,
        buffer_size_kb: (vbv_kb_u32 / mult).max(1) as u16,
        initial_delay_kb: (init_delay_kb_u32 / mult).max(1) as u16,
        effective_vbv_kb: vbv_kb_u32,
    }
}

/// Aligns coded surface width/height to 16 pixels as required by Intel QSV (`mfxFrameInfo`).
pub const fn qsv_align16(dim: u32) -> u16 {
    let aligned = (dim + 15) & !15;
    if aligned > u16::MAX as u32 {
        u16::MAX & !15
    } else {
        aligned as u16
    }
}

/// Maps DXGI format raw integer (`DXGI_FORMAT_NV12 = 103`, `DXGI_FORMAT_P010 = 104`)
/// to Intel MFX FourCC.
pub const fn dxgi_format_to_mfx_fourcc(dxgi_format: i32) -> Option<u32> {
    match dxgi_format {
        DXGI_FORMAT_NV12_RAW => Some(MFX_FOURCC_NV12),
        DXGI_FORMAT_P010_RAW => Some(MFX_FOURCC_P010),
        _ => None,
    }
}

/// Converts 100ns presentation timestamps (Windows QPC/MF) to 90kHz MFX timestamps.
pub const fn pts_100ns_to_90khz(pts_100ns: i64) -> u64 {
    if pts_100ns <= 0 {
        return 0;
    }
    ((pts_100ns as u128 * 9) / 1_000) as u64
}

/// Converts 90kHz MFX timestamps back to 100ns presentation timestamps.
pub const fn pts_90khz_to_100ns(pts_90khz: u64) -> i64 {
    ((pts_90khz as u128 * 1_000) / 9) as i64
}

// ---------------------------------------------------------------------------
// Intel oneVPL / MFX C ABI Structs (exact 64-bit Windows/LP64 layout)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct mfxExtBuffer {
    pub BufferId: u32,
    pub BufferSz: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxVariant {
    pub Version: mfxStructVersion,
    pub _pad: u16,
    pub Type: u32,
    pub Data: u64,
}

impl mfxVariant {
    pub const fn from_u32(val: u32) -> Self {
        Self {
            Version: mfxStructVersion { Minor: 0, Major: 1 },
            _pad: 0,
            Type: MFX_VARIANT_TYPE_U32,
            Data: val as u64,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxInitParam {
    pub Implementation: MfxImpl,
    pub Version: mfxVersion,
    pub ExternalThreads: u16,
    pub _pad0: [u16; 3],
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: u16,
    pub _pad1: [u16; 3],
    pub GPUCopy: u16,
    pub reserved: [u16; 21],
    pub _pad2: [u16; 2],
}

impl Default for mfxInitParam {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct mfxFrameId {
    pub TemporalId: u16,
    pub PriorityId: u16,
    pub DependencyId: u16,
    pub reserved: u16,
}

/// `mfxFrameInfo` (`MFX_PACK_BEGIN_USUAL_STRUCT` -> 4-byte aligned, size = 68).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct mfxFrameInfo {
    pub reserved: [u32; 4],
    pub reserved4: u16,
    pub BitDepthLuma: u16,
    pub BitDepthChroma: u16,
    pub Shift: u16,
    pub FrameId: mfxFrameId,
    pub FourCC: u32,
    pub Width: u16,
    pub Height: u16,
    pub CropX: u16,
    pub CropY: u16,
    pub CropW: u16,
    pub CropH: u16,
    pub FrameRateExtN: u32,
    pub FrameRateExtD: u32,
    pub reserved3: u16,
    pub AspectRatioW: u16,
    pub AspectRatioH: u16,
    pub PicStruct: u16,
    pub ChromaFormat: u16,
    pub reserved2: u16,
}

/// `mfxInfoMFX` (`MFX_PACK_BEGIN_USUAL_STRUCT` -> 4-byte aligned, size = 136).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct mfxInfoMFX {
    pub reserved: [u32; 7],
    pub LowPower: u16,
    pub BRCParamMultiplier: u16,
    pub FrameInfo: mfxFrameInfo,
    pub CodecId: u32,
    pub CodecProfile: u16,
    pub CodecLevel: u16,
    pub NumThread: u16,
    pub TargetUsage: u16,
    pub GopPicSize: u16,
    pub GopRefDist: u16,
    pub GopOptFlag: u16,
    pub IdrInterval: u16,
    pub RateControlMethod: u16,
    pub InitialDelayInKB: u16,
    pub BufferSizeInKB: u16,
    pub TargetKbps: u16,
    pub MaxKbps: u16,
    pub NumSlice: u16,
    pub NumRefFrame: u16,
    pub EncodedOrder: u16,
}

/// `mfxVideoParam` (`MFX_PACK_BEGIN_STRUCT_W_PTR` -> 8-byte aligned, size = 208).
///
/// The C definition places `union { mfxInfoMFX mfx; mfxInfoVPP vpp; }` at offset 16.
/// `sizeof(mfxInfoVPP) == 168` while `sizeof(mfxInfoMFX) == 136`, so `_vpp_union_pad`
/// supplies the exact 32-byte difference.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxVideoParam {
    pub AllocId: u32,
    pub reserved: [u32; 2],
    pub reserved3: u16,
    pub AsyncDepth: u16,
    pub mfx: mfxInfoMFX,
    pub _vpp_union_pad: [u32; 8],
    pub Protected: u16,
    pub IOPattern: u16,
    pub _pad0: u32,
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: u16,
    pub reserved2: u16,
    pub _pad1: u32,
}

impl Default for mfxVideoParam {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `mfxFrameData` (`MFX_PACK_BEGIN_STRUCT_W_PTR` -> 8-byte aligned, size = 96).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxFrameData {
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: u16,
    pub reserved: [u16; 9],
    pub MemType: u16,
    pub PitchHigh: u16,
    pub TimeStamp: u64,
    pub FrameOrder: u32,
    pub Locked: u16,
    pub Pitch: u16,
    pub Y: *mut u8,
    pub UV: *mut u8,
    pub V: *mut u8,
    pub A: *mut u8,
    pub MemId: MfxMemId,
    pub Corrupted: u16,
    pub DataFlag: u16,
    pub _pad: u32,
}

impl Default for mfxFrameData {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `mfxFrameSurface1` (`MFX_PACK_BEGIN_STRUCT_W_PTR` -> 8-byte aligned, size = 184).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxFrameSurface1 {
    pub FrameInterface: *mut c_void,
    pub reserved: [u32; 2],
    pub Info: mfxFrameInfo,
    pub _pad: u32,
    pub Data: mfxFrameData,
}

impl Default for mfxFrameSurface1 {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `mfxBitstream` (`MFX_PACK_BEGIN_STRUCT_W_PTR` -> 8-byte aligned, size = 72).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxBitstream {
    pub EncryptedData: *mut c_void,
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub NumExtParam: u16,
    pub reserved: u16,
    pub CodecId: u32,
    pub DecodeTimeStamp: i64,
    pub TimeStamp: u64,
    pub Data: *mut u8,
    pub DataOffset: u32,
    pub DataLength: u32,
    pub MaxLength: u32,
    pub PicStruct: u16,
    pub FrameType: u16,
    pub DataFlag: u16,
    pub reserved2: [u16; 3],
}

impl Default for mfxBitstream {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `mfxEncodeCtrl` (`MFX_PACK_BEGIN_STRUCT_W_PTR` -> 8-byte aligned, size = 56).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxEncodeCtrl {
    pub Header: mfxExtBuffer,
    pub reserved: [u32; 4],
    pub MfxFlag: u16,
    pub reserved1: u16,
    pub SkipFrame: u16,
    pub QP: u16,
    pub FrameType: u16,
    pub NumExtParam: u16,
    pub NumPayload: u16,
    pub reserved2: u16,
    pub ExtParam: *mut *mut mfxExtBuffer,
    pub Payload: *mut *mut c_void,
}

impl Default for mfxEncodeCtrl {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `mfxHDLPair` returned by `mfxFrameAllocator::GetHDL` for D3D11 textures.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxHDLPair {
    pub first: MfxHdl,
    pub second: MfxHdl,
}

/// `mfxFrameAllocRequest` (`MFX_PACK_BEGIN_USUAL_STRUCT` -> 4-byte aligned, size = 92).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct mfxFrameAllocRequest {
    pub AllocId: u32,
    pub reserved: [u32; 3],
    pub Info: mfxFrameInfo,
    pub Type: u16,
    pub NumFrameMin: u16,
    pub NumFrameSuggested: u16,
    pub reserved2: u16,
}

/// `mfxFrameAllocResponse` (`MFX_PACK_BEGIN_STRUCT_W_PTR` -> 8-byte aligned, size = 32).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxFrameAllocResponse {
    pub AllocId: u32,
    pub reserved: [u32; 3],
    pub mids: *mut MfxMemId,
    pub NumFrameActual: u16,
    pub reserved2: [u16; 3],
}

impl Default for mfxFrameAllocResponse {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

pub type MfxAllocFn = unsafe extern "C" fn(
    pthis: MfxHdl,
    request: *mut mfxFrameAllocRequest,
    response: *mut mfxFrameAllocResponse,
) -> MfxStatus;
pub type MfxLockFn =
    unsafe extern "C" fn(pthis: MfxHdl, mid: MfxMemId, ptr: *mut mfxFrameData) -> MfxStatus;
pub type MfxUnlockFn =
    unsafe extern "C" fn(pthis: MfxHdl, mid: MfxMemId, ptr: *mut mfxFrameData) -> MfxStatus;
pub type MfxGetHdlFn =
    unsafe extern "C" fn(pthis: MfxHdl, mid: MfxMemId, handle: *mut MfxHdl) -> MfxStatus;
pub type MfxFreeFn =
    unsafe extern "C" fn(pthis: MfxHdl, response: *mut mfxFrameAllocResponse) -> MfxStatus;

/// `mfxFrameAllocator` (`MFX_PACK_BEGIN_STRUCT_W_PTR` -> 8-byte aligned, size = 64).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct mfxFrameAllocator {
    pub reserved: [u32; 4],
    pub pthis: MfxHdl,
    pub Alloc: Option<MfxAllocFn>,
    pub Lock: Option<MfxLockFn>,
    pub Unlock: Option<MfxUnlockFn>,
    pub GetHDL: Option<MfxGetHdlFn>,
    pub Free: Option<MfxFreeFn>,
}

impl Default for mfxFrameAllocator {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

/// `mfxExtCodingOption` (4-byte aligned, size = 64).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxExtCodingOption {
    pub Header: mfxExtBuffer,
    pub reserved_before_hrd: [u16; 13],
    pub NalHrdConformance: u16,
    pub reserved_mid: [u16; 9],
    pub MaxDecFrameBuffering: u16,
    pub AUDelimiter: u16,
    pub SingleSeiNalUnit: u16,
    pub PicTimingSEI: u16,
    pub VuiNalHrdParameters: u16,
}

impl Default for mfxExtCodingOption {
    fn default() -> Self {
        let mut s: Self = unsafe { std::mem::zeroed() };
        s.Header = mfxExtBuffer {
            BufferId: MFX_EXTBUFF_CODING_OPTION,
            BufferSz: std::mem::size_of::<Self>() as u32,
        };
        s
    }
}

/// `mfxExtCodingOption2` (4-byte aligned, size = 68).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxExtCodingOption2 {
    pub Header: mfxExtBuffer,
    pub IntRefType: u16,
    pub IntRefCycleSize: u16,
    pub IntRefQPDelta: i16,
    pub reserved0: u16,
    pub MaxFrameSize: u32,
    pub reserved1: [u16; 5],
    pub LookAheadDepth: u16,
    pub Trellis: u16,
    pub RepeatPPS: u16,
    pub BRefType: u16,
    pub reserved2: [u16; 15],
}

impl Default for mfxExtCodingOption2 {
    fn default() -> Self {
        let mut s: Self = unsafe { std::mem::zeroed() };
        s.Header = mfxExtBuffer {
            BufferId: MFX_EXTBUFF_CODING_OPTION2,
            BufferSz: std::mem::size_of::<Self>() as u32,
        };
        s
    }
}

/// `mfxExtCodingOption3` (4-byte aligned, size = 512).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxExtCodingOption3 {
    pub Header: mfxExtBuffer,
    pub reserved0: [u16; 23],
    pub ScenarioInfo: u16,
    pub reserved1: [u16; 5],
    pub GPB: u16,
    pub reserved2: [u16; 45],
    pub TargetChromaFormatPlus1: u16,
    pub TargetBitDepthLuma: u16,
    pub TargetBitDepthChroma: u16,
    pub QPOffset: u16,
    pub LowDelayBRC: u16,
    pub reserved3: [u16; 172],
}

impl Default for mfxExtCodingOption3 {
    fn default() -> Self {
        let mut s: Self = unsafe { std::mem::zeroed() };
        s.Header = mfxExtBuffer {
            BufferId: MFX_EXTBUFF_CODING_OPTION3,
            BufferSz: std::mem::size_of::<Self>() as u32,
        };
        s
    }
}

/// `mfxExtVideoSignalInfo` (4-byte aligned, size = 20).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxExtVideoSignalInfo {
    pub Header: mfxExtBuffer,
    pub VideoFormat: u16,
    pub VideoFullRange: u16,
    pub ColourDescriptionPresent: u16,
    pub ColourPrimaries: u16,
    pub TransferCharacteristics: u16,
    pub MatrixCoefficients: u16,
}

impl Default for mfxExtVideoSignalInfo {
    fn default() -> Self {
        let mut s: Self = unsafe { std::mem::zeroed() };
        s.Header = mfxExtBuffer {
            BufferId: MFX_EXTBUFF_VIDEO_SIGNAL_INFO,
            BufferSz: std::mem::size_of::<Self>() as u32,
        };
        s
    }
}

/// `mfxExtCodingOptionSPSPPS` (8-byte aligned, size = 32).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxExtCodingOptionSPSPPS {
    pub Header: mfxExtBuffer,
    pub SPSBuffer: *mut u8,
    pub PPSBuffer: *mut u8,
    pub SPSBufSize: u16,
    pub PPSBufSize: u16,
    pub SPSId: u16,
    pub PPSId: u16,
}

impl Default for mfxExtCodingOptionSPSPPS {
    fn default() -> Self {
        let mut s: Self = unsafe { std::mem::zeroed() };
        s.Header = mfxExtBuffer {
            BufferId: MFX_EXTBUFF_CODING_OPTION_SPSPPS,
            BufferSz: std::mem::size_of::<Self>() as u32,
        };
        s
    }
}

/// `mfxExtCodingOptionVPS` (8-byte aligned, size = 32).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct mfxExtCodingOptionVPS {
    pub Header: mfxExtBuffer,
    pub VPSBuffer: *mut u8,
    pub VPSBufSize: u16,
    pub VPSId: u16,
    pub reserved: [u16; 6],
}

impl Default for mfxExtCodingOptionVPS {
    fn default() -> Self {
        let mut s: Self = unsafe { std::mem::zeroed() };
        s.Header = mfxExtBuffer {
            BufferId: MFX_EXTBUFF_CODING_OPTION_VPS,
            BufferSz: std::mem::size_of::<Self>() as u32,
        };
        s
    }
}

// ---------------------------------------------------------------------------
// Function Pointer Typedefs (oneVPL 2.x + Media SDK 1.x)
// ---------------------------------------------------------------------------

pub type MFXLoadFn = unsafe extern "C" fn() -> MfxLoader;
pub type MFXUnloadFn = unsafe extern "C" fn(loader: MfxLoader);
pub type MFXCreateConfigFn = unsafe extern "C" fn(loader: MfxLoader) -> MfxConfig;
pub type MFXSetConfigFilterPropertyFn =
    unsafe extern "C" fn(config: MfxConfig, name: *const u8, value: mfxVariant) -> MfxStatus;
pub type MFXCreateSessionFn =
    unsafe extern "C" fn(loader: MfxLoader, i: u32, session: *mut MfxSession) -> MfxStatus;

pub type MFXInitExFn =
    unsafe extern "C" fn(par: mfxInitParam, session: *mut MfxSession) -> MfxStatus;
pub type MFXCloseFn = unsafe extern "C" fn(session: MfxSession) -> MfxStatus;
pub type MFXQueryIMPLFn =
    unsafe extern "C" fn(session: MfxSession, impl_: *mut MfxImpl) -> MfxStatus;
pub type MFXQueryVersionFn =
    unsafe extern "C" fn(session: MfxSession, version: *mut mfxVersion) -> MfxStatus;

pub type MFXVideoCORE_SetHandleFn =
    unsafe extern "C" fn(session: MfxSession, handle_type: i32, hdl: MfxHdl) -> MfxStatus;
pub type MFXVideoCORE_SetFrameAllocatorFn =
    unsafe extern "C" fn(session: MfxSession, allocator: *mut mfxFrameAllocator) -> MfxStatus;
pub type MFXVideoCORE_SyncOperationFn =
    unsafe extern "C" fn(session: MfxSession, syncp: MfxSyncPoint, wait: u32) -> MfxStatus;

pub type MFXVideoENCODE_QueryFn = unsafe extern "C" fn(
    session: MfxSession,
    in_par: *mut mfxVideoParam,
    out_par: *mut mfxVideoParam,
) -> MfxStatus;
pub type MFXVideoENCODE_QueryIOSurfFn = unsafe extern "C" fn(
    session: MfxSession,
    par: *mut mfxVideoParam,
    request: *mut mfxFrameAllocRequest,
) -> MfxStatus;
pub type MFXVideoENCODE_InitFn =
    unsafe extern "C" fn(session: MfxSession, par: *mut mfxVideoParam) -> MfxStatus;
pub type MFXVideoENCODE_ResetFn =
    unsafe extern "C" fn(session: MfxSession, par: *mut mfxVideoParam) -> MfxStatus;
pub type MFXVideoENCODE_CloseFn = unsafe extern "C" fn(session: MfxSession) -> MfxStatus;
pub type MFXVideoENCODE_GetVideoParamFn =
    unsafe extern "C" fn(session: MfxSession, par: *mut mfxVideoParam) -> MfxStatus;
pub type MFXVideoENCODE_EncodeFrameAsyncFn = unsafe extern "C" fn(
    session: MfxSession,
    ctrl: *mut mfxEncodeCtrl,
    surface: *mut mfxFrameSurface1,
    bs: *mut mfxBitstream,
    syncp: *mut MfxSyncPoint,
) -> MfxStatus;

// ---------------------------------------------------------------------------
// Cross-Platform Unit Tests (runnable on macOS/Linux/Windows)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::mem::{align_of, offset_of, size_of};

    use super::*;

    #[test]
    fn qsv_onevpl_and_mfx_abi_struct_layouts_match_official_headers() {
        assert_eq!(size_of::<mfxVersion>(), 4);
        assert_eq!(size_of::<mfxExtBuffer>(), 8);
        assert_eq!(size_of::<mfxVariant>(), 16);
        assert_eq!(offset_of!(mfxVariant, Version), 0);
        assert_eq!(offset_of!(mfxVariant, Type), 4);
        assert_eq!(offset_of!(mfxVariant, Data), 8);

        assert_eq!(size_of::<mfxInitParam>(), 80);
        assert_eq!(align_of::<mfxInitParam>(), 8);
        assert_eq!(offset_of!(mfxInitParam, Implementation), 0);
        assert_eq!(offset_of!(mfxInitParam, Version), 4);
        assert_eq!(offset_of!(mfxInitParam, ExternalThreads), 8);
        assert_eq!(offset_of!(mfxInitParam, ExtParam), 16);
        assert_eq!(offset_of!(mfxInitParam, NumExtParam), 24);
        assert_eq!(offset_of!(mfxInitParam, GPUCopy), 32);

        assert_eq!(size_of::<mfxFrameId>(), 8);
        assert_eq!(size_of::<mfxFrameInfo>(), 68);
        assert_eq!(align_of::<mfxFrameInfo>(), 4);
        assert_eq!(offset_of!(mfxFrameInfo, BitDepthLuma), 18);
        assert_eq!(offset_of!(mfxFrameInfo, BitDepthChroma), 20);
        assert_eq!(offset_of!(mfxFrameInfo, Shift), 22);
        assert_eq!(offset_of!(mfxFrameInfo, FrameId), 24);
        assert_eq!(offset_of!(mfxFrameInfo, FourCC), 32);
        assert_eq!(offset_of!(mfxFrameInfo, Width), 36);
        assert_eq!(offset_of!(mfxFrameInfo, Height), 38);
        assert_eq!(offset_of!(mfxFrameInfo, CropX), 40);
        assert_eq!(offset_of!(mfxFrameInfo, CropY), 42);
        assert_eq!(offset_of!(mfxFrameInfo, CropW), 44);
        assert_eq!(offset_of!(mfxFrameInfo, CropH), 46);
        assert_eq!(offset_of!(mfxFrameInfo, FrameRateExtN), 48);
        assert_eq!(offset_of!(mfxFrameInfo, FrameRateExtD), 52);
        assert_eq!(offset_of!(mfxFrameInfo, AspectRatioW), 58);
        assert_eq!(offset_of!(mfxFrameInfo, AspectRatioH), 60);
        assert_eq!(offset_of!(mfxFrameInfo, PicStruct), 62);
        assert_eq!(offset_of!(mfxFrameInfo, ChromaFormat), 64);

        assert_eq!(size_of::<mfxInfoMFX>(), 136);
        assert_eq!(align_of::<mfxInfoMFX>(), 4);
        assert_eq!(offset_of!(mfxInfoMFX, LowPower), 28);
        assert_eq!(offset_of!(mfxInfoMFX, BRCParamMultiplier), 30);
        assert_eq!(offset_of!(mfxInfoMFX, FrameInfo), 32);
        assert_eq!(offset_of!(mfxInfoMFX, CodecId), 100);
        assert_eq!(offset_of!(mfxInfoMFX, CodecProfile), 104);
        assert_eq!(offset_of!(mfxInfoMFX, TargetUsage), 110);
        assert_eq!(offset_of!(mfxInfoMFX, GopPicSize), 112);
        assert_eq!(offset_of!(mfxInfoMFX, GopRefDist), 114);
        assert_eq!(offset_of!(mfxInfoMFX, RateControlMethod), 120);
        assert_eq!(offset_of!(mfxInfoMFX, BufferSizeInKB), 124);
        assert_eq!(offset_of!(mfxInfoMFX, TargetKbps), 126);
        assert_eq!(offset_of!(mfxInfoMFX, MaxKbps), 128);
        assert_eq!(offset_of!(mfxInfoMFX, NumRefFrame), 132);

        assert_eq!(size_of::<mfxVideoParam>(), 208);
        assert_eq!(align_of::<mfxVideoParam>(), 8);
        assert_eq!(offset_of!(mfxVideoParam, AsyncDepth), 14);
        assert_eq!(offset_of!(mfxVideoParam, mfx), 16);
        assert_eq!(offset_of!(mfxVideoParam, Protected), 184);
        assert_eq!(offset_of!(mfxVideoParam, IOPattern), 186);
        assert_eq!(offset_of!(mfxVideoParam, ExtParam), 192);
        assert_eq!(offset_of!(mfxVideoParam, NumExtParam), 200);

        assert_eq!(size_of::<mfxFrameData>(), 96);
        assert_eq!(offset_of!(mfxFrameData, MemType), 28);
        assert_eq!(offset_of!(mfxFrameData, TimeStamp), 32);
        assert_eq!(offset_of!(mfxFrameData, Locked), 44);
        assert_eq!(offset_of!(mfxFrameData, Pitch), 46);
        assert_eq!(offset_of!(mfxFrameData, MemId), 80);

        assert_eq!(size_of::<mfxFrameSurface1>(), 184);
        assert_eq!(offset_of!(mfxFrameSurface1, Info), 16);
        assert_eq!(offset_of!(mfxFrameSurface1, Data), 88);

        assert_eq!(size_of::<mfxBitstream>(), 72);
        assert_eq!(offset_of!(mfxBitstream, CodecId), 20);
        assert_eq!(offset_of!(mfxBitstream, DecodeTimeStamp), 24);
        assert_eq!(offset_of!(mfxBitstream, TimeStamp), 32);
        assert_eq!(offset_of!(mfxBitstream, Data), 40);
        assert_eq!(offset_of!(mfxBitstream, DataOffset), 48);
        assert_eq!(offset_of!(mfxBitstream, DataLength), 52);
        assert_eq!(offset_of!(mfxBitstream, MaxLength), 56);
        assert_eq!(offset_of!(mfxBitstream, FrameType), 62);
        assert_eq!(offset_of!(mfxBitstream, DataFlag), 64);

        assert_eq!(size_of::<mfxEncodeCtrl>(), 56);
        assert_eq!(offset_of!(mfxEncodeCtrl, SkipFrame), 28);
        assert_eq!(offset_of!(mfxEncodeCtrl, QP), 30);
        assert_eq!(offset_of!(mfxEncodeCtrl, FrameType), 32);
        assert_eq!(offset_of!(mfxEncodeCtrl, ExtParam), 40);
        assert_eq!(offset_of!(mfxEncodeCtrl, Payload), 48);

        assert_eq!(size_of::<mfxHDLPair>(), 16);
        assert_eq!(size_of::<mfxFrameAllocRequest>(), 92);
        assert_eq!(offset_of!(mfxFrameAllocRequest, Info), 16);
        assert_eq!(offset_of!(mfxFrameAllocRequest, Type), 84);
        assert_eq!(offset_of!(mfxFrameAllocRequest, NumFrameSuggested), 88);

        assert_eq!(size_of::<mfxFrameAllocResponse>(), 32);
        assert_eq!(offset_of!(mfxFrameAllocResponse, mids), 16);
        assert_eq!(offset_of!(mfxFrameAllocResponse, NumFrameActual), 24);

        assert_eq!(size_of::<mfxFrameAllocator>(), 64);
        assert_eq!(offset_of!(mfxFrameAllocator, pthis), 16);
        assert_eq!(offset_of!(mfxFrameAllocator, Alloc), 24);
        assert_eq!(offset_of!(mfxFrameAllocator, Lock), 32);
        assert_eq!(offset_of!(mfxFrameAllocator, Unlock), 40);
        assert_eq!(offset_of!(mfxFrameAllocator, GetHDL), 48);
        assert_eq!(offset_of!(mfxFrameAllocator, Free), 56);

        assert_eq!(size_of::<mfxExtCodingOption>(), 64);
        assert_eq!(offset_of!(mfxExtCodingOption, NalHrdConformance), 34);
        assert_eq!(offset_of!(mfxExtCodingOption, MaxDecFrameBuffering), 54);
        assert_eq!(offset_of!(mfxExtCodingOption, AUDelimiter), 56);
        assert_eq!(offset_of!(mfxExtCodingOption, PicTimingSEI), 60);
        assert_eq!(offset_of!(mfxExtCodingOption, VuiNalHrdParameters), 62);

        assert_eq!(size_of::<mfxExtCodingOption2>(), 68);
        assert_eq!(offset_of!(mfxExtCodingOption2, IntRefType), 8);
        assert_eq!(offset_of!(mfxExtCodingOption2, MaxFrameSize), 16);
        assert_eq!(offset_of!(mfxExtCodingOption2, LookAheadDepth), 30);
        assert_eq!(offset_of!(mfxExtCodingOption2, RepeatPPS), 34);
        assert_eq!(offset_of!(mfxExtCodingOption2, BRefType), 36);

        assert_eq!(size_of::<mfxExtCodingOption3>(), 512);
        assert_eq!(offset_of!(mfxExtCodingOption3, ScenarioInfo), 54);
        assert_eq!(offset_of!(mfxExtCodingOption3, GPB), 66);
        assert_eq!(
            offset_of!(mfxExtCodingOption3, TargetChromaFormatPlus1),
            158
        );
        assert_eq!(offset_of!(mfxExtCodingOption3, TargetBitDepthLuma), 160);
        assert_eq!(offset_of!(mfxExtCodingOption3, TargetBitDepthChroma), 162);
        assert_eq!(offset_of!(mfxExtCodingOption3, LowDelayBRC), 166);

        assert_eq!(size_of::<mfxExtVideoSignalInfo>(), 20);
        assert_eq!(offset_of!(mfxExtVideoSignalInfo, ColourPrimaries), 14);
        assert_eq!(offset_of!(mfxExtVideoSignalInfo, MatrixCoefficients), 18);

        assert_eq!(size_of::<mfxExtCodingOptionSPSPPS>(), 32);
        assert_eq!(offset_of!(mfxExtCodingOptionSPSPPS, SPSBuffer), 8);
        assert_eq!(offset_of!(mfxExtCodingOptionSPSPPS, PPSBuffer), 16);
        assert_eq!(offset_of!(mfxExtCodingOptionSPSPPS, SPSBufSize), 24);
        assert_eq!(offset_of!(mfxExtCodingOptionSPSPPS, PPSBufSize), 26);

        assert_eq!(size_of::<mfxExtCodingOptionVPS>(), 32);
        assert_eq!(offset_of!(mfxExtCodingOptionVPS, VPSBuffer), 8);
        assert_eq!(offset_of!(mfxExtCodingOptionVPS, VPSBufSize), 16);
    }

    #[test]
    fn qsv_version_negotiation_and_feature_gates() {
        assert!(QsvApiVersion::negotiate(mfxVersion::new(1, 15)).is_none());
        assert!(QsvApiVersion::negotiate(mfxVersion::new(0, 0)).is_none());

        let msdk_119 = QsvApiVersion::negotiate(mfxVersion::new(1, 19)).unwrap();
        assert!(!msdk_119.is_vpl2);
        assert!(msdk_119.supports_p010);
        assert!(!msdk_119.supports_av1);
        assert_eq!(msdk_119.display_string(), "MSDK 1.19");

        let vpl_29 = QsvApiVersion::negotiate(mfxVersion::new(2, 9)).unwrap();
        assert!(vpl_29.is_vpl2);
        assert!(vpl_29.supports_p010);
        assert!(vpl_29.supports_av1);
        assert_eq!(vpl_29.display_string(), "oneVPL 2.9");
    }

    #[test]
    fn qsv_brc_multiplier_and_low_latency_vbv_math() {
        let hd = compute_qsv_brc_params(20_000_000, 60, QsvRateControlMode::Cbr);
        assert_eq!(hd.multiplier, 1);
        assert_eq!(hd.target_kbps, 20_000);
        assert_eq!(hd.max_kbps, 20_000);
        assert!(hd.effective_vbv_kb >= 64 && hd.effective_vbv_kb <= 512);

        // High-bitrate 4K120 VBR (> 65535 kbps peak) engages BRCParamMultiplier cleanly.
        let uhd = compute_qsv_brc_params(80_000_000, 120, QsvRateControlMode::Vbr);
        assert_eq!(uhd.multiplier, 2);
        assert_eq!(
            u32::from(uhd.target_kbps) * u32::from(uhd.multiplier),
            80_000
        );
        assert_eq!(u32::from(uhd.max_kbps) * u32::from(uhd.multiplier), 120_000);
        assert!(uhd.buffer_size_kb >= 1);
    }

    #[test]
    fn qsv_config_parsers_fourcc_and_timestamp_conversions() {
        assert_eq!(parse_qsv_preset(None), QsvTargetUsage::Speed);
        assert_eq!(parse_qsv_preset(Some("balanced")), QsvTargetUsage::Balanced);
        assert_eq!(parse_qsv_preset(Some("QUALITY")), QsvTargetUsage::Quality);

        assert_eq!(parse_qsv_rc_mode(None), QsvRateControlMode::Cbr);
        assert_eq!(parse_qsv_rc_mode(Some("vbr")), QsvRateControlMode::Vbr);

        assert!(parse_qsv_low_power(None));
        assert!(!parse_qsv_low_power(Some("0")));
        assert!(!parse_qsv_low_power(Some("off")));

        assert_eq!(qsv_align16(1080), 1088);
        assert_eq!(qsv_align16(1920), 1920);
        assert_eq!(
            dxgi_format_to_mfx_fourcc(DXGI_FORMAT_NV12_RAW),
            Some(MFX_FOURCC_NV12)
        );
        assert_eq!(
            dxgi_format_to_mfx_fourcc(DXGI_FORMAT_P010_RAW),
            Some(MFX_FOURCC_P010)
        );
        assert_eq!(dxgi_format_to_mfx_fourcc(87), None);

        // 1 second = 10_000_000 (100ns) == 90_000 (90kHz)
        assert_eq!(pts_100ns_to_90khz(10_000_000), 90_000);
        assert_eq!(pts_90khz_to_100ns(90_000), 10_000_000);
        assert_eq!(pts_100ns_to_90khz(-100), 0);

        assert_eq!(MFX_EXTBUFF_CODING_OPTION, 0x504f_4443);
        assert_eq!(MFX_EXTBUFF_CODING_OPTION2, 0x324f_4443);
        assert_eq!(MFX_EXTBUFF_CODING_OPTION3, 0x334f_4443);
        assert_eq!(MFX_EXTBUFF_VIDEO_SIGNAL_INFO, 0x4e49_5356);
        assert_eq!(MFX_EXTBUFF_CODING_OPTION_SPSPPS, 0x5053_4f43);
        assert_eq!(MFX_EXTBUFF_CODING_OPTION_VPS, 0x5056_4f43);
        assert!(mfx_succeeded(MFX_ERR_NONE));
        assert!(mfx_succeeded(MFX_WRN_VIDEO_PARAM_CHANGED));
        assert!(!mfx_succeeded(MFX_ERR_UNSUPPORTED));
    }
}
