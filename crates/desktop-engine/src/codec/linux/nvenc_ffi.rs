//! Official NVENC 12.0 / 12.1 & CUDA Driver API C ABI definitions, GUIDs, version
//! macros, Reference Frame Invalidation (RFI) DPB tracking, and Sunshine-grade
//! ultra-low-latency configuration helpers.
//!
//! Deliberately dependency-free (std only) so the ABI layout assertions and pure
//! RFI / intra-refresh unit tests also run standalone via
//! `rustc --edition 2024 --test -D warnings crates/desktop/src/codec/linux/nvenc_ffi.rs`.

#![cfg_attr(any(not(target_os = "linux"), test), allow(dead_code))]

use core::ffi::c_void;
use std::collections::VecDeque;

/// NVENC codec selector mirrored from `remoters_core::video::Codec` so this ABI
/// module stays crate-independent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NvCodec {
    H264,
    Hevc,
    Av1,
}

pub const NVENC_TARGET_MAJOR: u32 = 12;
pub const NVENC_TARGET_MINOR: u32 = 0;
pub const NVENCAPI_VERSION: u32 = NVENC_TARGET_MAJOR | (NVENC_TARGET_MINOR << 24);
pub const NVENC_INFINITE_GOPLENGTH: u32 = 0xffff_ffff;

pub const fn nvenc_struct_version(ver: u32) -> u32 {
    NVENCAPI_VERSION | (ver << 16) | (0x7 << 28)
}

pub const fn nvenc_struct_version_v2(ver: u32) -> u32 {
    nvenc_struct_version(ver) | (1u32 << 31)
}

pub const NV_ENCODE_API_FUNCTION_LIST_VER: u32 = nvenc_struct_version(2);
pub const NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER: u32 = nvenc_struct_version(1);
pub const NV_ENC_PRESET_CONFIG_VER: u32 = nvenc_struct_version_v2(4);
pub const NV_ENC_CONFIG_VER: u32 = nvenc_struct_version_v2(8);
pub const NV_ENC_RC_PARAMS_VER: u32 = nvenc_struct_version(1);
pub const NV_ENC_INITIALIZE_PARAMS_VER: u32 = nvenc_struct_version_v2(5);
pub const NV_ENC_RECONFIGURE_PARAMS_VER: u32 = nvenc_struct_version_v2(1);
pub const NV_ENC_REGISTER_RESOURCE_VER: u32 = nvenc_struct_version(4);
pub const NV_ENC_MAP_INPUT_RESOURCE_VER: u32 = nvenc_struct_version(4);
pub const NV_ENC_CREATE_BITSTREAM_BUFFER_VER: u32 = nvenc_struct_version(1);
pub const NV_ENC_PIC_PARAMS_VER: u32 = nvenc_struct_version_v2(6);
pub const NV_ENC_LOCK_BITSTREAM_VER: u32 = nvenc_struct_version(2);
pub const NV_ENC_CAPS_PARAM_VER: u32 = nvenc_struct_version(1);

// Status codes
pub const NV_ENC_SUCCESS: u32 = 0;

// Device / resource / usage enums
pub const NV_ENC_DEVICE_TYPE_CUDA: u32 = 0x1;
pub const NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR: u32 = 0x1;
pub const NV_ENC_INPUT_IMAGE: u32 = 0x0;

// Buffer formats (little-endian word order in nvEncodeAPI.h):
// ARGB = bytes [B, G, R, A] (matches PipeWire/X11 bgr0/bgra)
// ABGR = bytes [R, G, B, A] (matches PipeWire/xcap rgb0/rgba)
pub const NV_ENC_BUFFER_FORMAT_ARGB: u32 = 0x0100_0000;
pub const NV_ENC_BUFFER_FORMAT_ABGR: u32 = 0x1000_0000;

// Tuning / rate-control / picture enums
pub const NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY: u32 = 3;
pub const NV_ENC_PARAMS_RC_CBR: u32 = 0x2;
pub const NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME: u32 = 0x1;
pub const NV_ENC_PIC_STRUCT_FRAME: u32 = 0x1;
pub const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 0x2;
pub const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;
pub const NV_ENC_PIC_FLAG_EOS: u32 = 0x8;
pub const NV_ENC_PIC_TYPE_IDR: u32 = 3;
pub const NV_ENC_PIC_TYPE_UNKNOWN: u32 = 0xff;
pub const NV_ENC_CAPS_SUPPORT_INTRA_REFRESH: u32 = 25;
pub const NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION: u32 = 28;
pub const NV_ENC_CAPS_SUPPORT_MULTIPLE_REF_FRAMES: u32 = 47;

/// Number of registered CUDA input surfaces + bitstream buffers cycled per frame.
///
/// Linux NVENC only supports synchronous encode (`enableEncodeAsync` is a
/// Windows-only completion-event feature and MUST stay `0` on Linux), so the
/// ring alternates slots: the next frame's host->VRAM upload never targets the
/// surface or bitstream buffer that NVENC last mapped/locked.
pub const NVENC_RING_LEN: usize = 2;
/// Linux NVENC requires synchronous mode (`NV_ENC_INITIALIZE_PARAMS::enableEncodeAsync = 0`).
pub const NVENC_LINUX_ENABLE_ENCODE_ASYNC: u32 = 0;
/// Default DPB reference frame capacity configured when NVENC Reference Frame
/// Invalidation (RFI) is enabled for H.264/HEVC (`usable_dpb_window = 11`).
pub const NVENC_RFI_MAX_REF_FRAMES: u32 = 12;
/// AV1 NVENC retains fewer short-term reference slots; cap AV1 RFI DPB at 6
/// (`usable_dpb_window = 5`) with direct fallback `6 -> disabled`.
pub const NVENC_RFI_AV1_MAX_REF_FRAMES: u32 = 6;
/// Conservative DPB depth retried before disabling RFI when the driver rejects
/// the default 12-frame H.264/HEVC DPB allocation.
pub const NVENC_RFI_FALLBACK_MAX_REF_FRAMES: u32 = 6;
/// Number of recent encoded `(seq, nvenc_timestamp)` entries tracked by `RfiTracker`.
pub const NVENC_RFI_HISTORY_CAPACITY: usize = 24;

// VUI BT.709 color constants
pub const NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED: u32 = 5;
pub const NV_ENC_VUI_COLOR_PRIMARIES_BT709: u32 = 1;
pub const NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709: u32 = 1;
pub const NV_ENC_VUI_MATRIX_COEFFS_BT709: u32 = 1;

// Bitfield masks verified against official nvEncodeAPI.h v12.0
pub const RC_FLAG_ENABLE_LOOKAHEAD: u32 = 1 << 5;
pub const RC_FLAG_ZERO_REORDER_DELAY: u32 = 1 << 9;

pub const H264_FLAG_OUTPUT_AUD: u32 = 1 << 6;
pub const H264_FLAG_ENABLE_INTRA_REFRESH: u32 = 1 << 10;
pub const H264_FLAG_REPEAT_SPSPPS: u32 = 1 << 12;
pub const H264_FLAG_ENABLE_FILLER_DATA: u32 = 1 << 17;

pub const HEVC_FLAG_OUTPUT_AUD: u32 = 1 << 4;
pub const HEVC_FLAG_REPEAT_SPSPPS: u32 = 1 << 7;
pub const HEVC_FLAG_ENABLE_INTRA_REFRESH: u32 = 1 << 8;
pub const HEVC_CHROMA_FORMAT_SHIFT: u32 = 9;
pub const HEVC_CHROMA_FORMAT_MASK: u32 = 0x3 << HEVC_CHROMA_FORMAT_SHIFT;
pub const HEVC_BIT_DEPTH_MINUS8_MASK: u32 = 0x7 << 11;
pub const HEVC_FLAG_ENABLE_FILLER_DATA: u32 = 1 << 14;

pub const AV1_FLAG_OUTPUT_ANNEX_B: u32 = 1 << 0;
pub const AV1_FLAG_REPEAT_SEQ_HDR: u32 = 1 << 5;
pub const AV1_FLAG_ENABLE_INTRA_REFRESH: u32 = 1 << 6;
pub const AV1_CHROMA_FORMAT_SHIFT: u32 = 7;
pub const AV1_CHROMA_FORMAT_MASK: u32 = 0x3 << AV1_CHROMA_FORMAT_SHIFT;
pub const AV1_INPUT_BIT_DEPTH_MINUS8_MASK: u32 = 0x7 << 12;
pub const AV1_PIXEL_BIT_DEPTH_MINUS8_MASK: u32 = 0x7 << 15;

pub const RECONFIG_FLAG_RESET_ENCODER: u32 = 1 << 0;
pub const RECONFIG_FLAG_FORCE_IDR: u32 = 1 << 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NvEncGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

pub const NV_ENC_CODEC_H264_GUID: NvEncGuid = NvEncGuid {
    data1: 0x6bc8_2762,
    data2: 0x4e63,
    data3: 0x4ca4,
    data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
};

pub const NV_ENC_CODEC_HEVC_GUID: NvEncGuid = NvEncGuid {
    data1: 0x790c_dc88,
    data2: 0x4522,
    data3: 0x4d7b,
    data4: [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
};

pub const NV_ENC_CODEC_AV1_GUID: NvEncGuid = NvEncGuid {
    data1: 0x0a35_2289,
    data2: 0x0aa7,
    data3: 0x4759,
    data4: [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54],
};

pub const NV_ENC_H264_PROFILE_HIGH_GUID: NvEncGuid = NvEncGuid {
    data1: 0xe7cb_c309,
    data2: 0x4f7a,
    data3: 0x4b89,
    data4: [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
};

pub const NV_ENC_HEVC_PROFILE_MAIN_GUID: NvEncGuid = NvEncGuid {
    data1: 0xb514_c39a,
    data2: 0xb55b,
    data3: 0x40fa,
    data4: [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
};

pub const NV_ENC_AV1_PROFILE_MAIN_GUID: NvEncGuid = NvEncGuid {
    data1: 0x5f2a_39f5,
    data2: 0xf14e,
    data3: 0x4f95,
    data4: [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97],
};

pub const NV_ENC_PRESET_P1_GUID: NvEncGuid = NvEncGuid {
    data1: 0xfc0a_8d3e,
    data2: 0x45f8,
    data3: 0x4cf8,
    data4: [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
};

pub fn codec_guid(codec: NvCodec) -> NvEncGuid {
    match codec {
        NvCodec::H264 => NV_ENC_CODEC_H264_GUID,
        NvCodec::Hevc => NV_ENC_CODEC_HEVC_GUID,
        NvCodec::Av1 => NV_ENC_CODEC_AV1_GUID,
    }
}

pub fn profile_guid(codec: NvCodec) -> NvEncGuid {
    match codec {
        NvCodec::H264 => NV_ENC_H264_PROFILE_HIGH_GUID,
        NvCodec::Hevc => NV_ENC_HEVC_PROFILE_MAIN_GUID,
        NvCodec::Av1 => NV_ENC_AV1_PROFILE_MAIN_GUID,
    }
}

/// Decodes `(major, minor)` from `NvEncodeAPIGetMaxSupportedVersion`.
pub const fn parse_driver_nvenc_version(raw: u32) -> (u32, u32) {
    (raw >> 4, raw & 0x0f)
}

/// Returns true when the installed NVIDIA driver supports NVENC API >= 12.0.
pub const fn driver_supports_nvenc_12(raw: u32) -> bool {
    let (major, minor) = parse_driver_nvenc_version(raw);
    major > NVENC_TARGET_MAJOR || (major == NVENC_TARGET_MAJOR && minor >= NVENC_TARGET_MINOR)
}

/// Maps a desktop pixel format name to NVENC's native 32-bit packed RGB format.
pub fn pixel_format_to_nvenc(pix_fmt: &str) -> Option<u32> {
    match pix_fmt {
        "bgr0" | "bgra" => Some(NV_ENC_BUFFER_FORMAT_ARGB),
        "rgb0" | "rgba" => Some(NV_ENC_BUFFER_FORMAT_ABGR),
        _ => None,
    }
}

/// Computes Sunshine-style single-frame VBV size in bits: `(bitrate / fps) * 1.25`,
/// clamped to a safe lower floor so NVENC never rejects extreme low-bitrate edge cases.
pub fn single_frame_vbv_bits(bitrate_bps: u32, fps: u16) -> u32 {
    let fps = u64::from(fps.max(1));
    let bitrate = u64::from(bitrate_bps.max(500_000));
    let bits_per_frame = bitrate / fps;
    let vbv = (bits_per_frame * 5) / 4;
    vbv.clamp(65_536, bitrate) as u32
}

/// Computes periodic intra-refresh `(period_frames, count_frames)` matching the
/// Windows NVENC tuning: a ~3-second refresh cycle (`period = 3 * fps`, floor 60)
/// with a smooth ~1/3-second rolling intra wave (`count = fps / 3`, clamped
/// `10..=60`), always guaranteeing `0 < count < period`.
pub fn nvenc_intra_refresh_params(fps: u32) -> (u32, u32) {
    let fps = fps.max(1);
    let period = fps.saturating_mul(3).max(60);
    let count = (fps / 3).clamp(10, 60).min(period.saturating_sub(1));
    (period, count)
}

fn is_true_token(v: &str) -> bool {
    v == "1"
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
        || v.eq_ignore_ascii_case("on")
}

fn is_false_token(v: &str) -> bool {
    v == "0"
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
        || v.eq_ignore_ascii_case("off")
}

/// `REMOTERS_NVENC_INTRA_REFRESH` is opt-in (default off), identical to Windows:
/// infinite-GOP + RFI/IDR-on-request is the default loss-recovery strategy.
pub fn parse_nvenc_intra_refresh(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(is_true_token)
}

pub fn env_nvenc_intra_refresh() -> bool {
    let val = std::env::var("REMOTERS_NVENC_INTRA_REFRESH").ok();
    parse_nvenc_intra_refresh(val.as_deref())
}

/// `REMOTERS_NVENC_RFI` defaults to enabled and accepts standard false tokens.
pub fn parse_nvenc_rfi(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(is_false_token)
}

pub fn env_nvenc_rfi() -> bool {
    let val = std::env::var("REMOTERS_NVENC_RFI").ok();
    parse_nvenc_rfi(val.as_deref())
}

/// Resolved periodic intra-refresh configuration applied to H.264/HEVC/AV1.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NvencIntraRefreshConfig {
    pub enabled: bool,
    pub period: u32,
    pub count: u32,
}

impl NvencIntraRefreshConfig {
    pub fn resolve(requested: bool, caps_intra_refresh: bool, fps: u32) -> Self {
        if !(requested && caps_intra_refresh) {
            return Self::default();
        }
        let (period, count) = nvenc_intra_refresh_params(fps);
        Self {
            enabled: true,
            period,
            count,
        }
    }
}

/// Resolved Reference Frame Invalidation (RFI) DPB configuration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NvencRfiConfig {
    pub enabled: bool,
    pub max_ref_frames: u32,
}

impl NvencRfiConfig {
    pub fn resolve(requested: bool, caps_rfi: bool, max_ref_frames: u32) -> Self {
        if !(requested && caps_rfi) {
            return Self::default();
        }
        Self {
            enabled: true,
            max_ref_frames: max_ref_frames.clamp(2, 16),
        }
    }

    /// Resolves RFI DPB depth for `codec`, capping AV1 at
    /// `NVENC_RFI_AV1_MAX_REF_FRAMES` (6) so the NVENC codec struct and
    /// `RfiTracker` agree on the exact DPB capacity.
    pub fn resolve_for_codec(
        requested: bool,
        caps_rfi: bool,
        codec: NvCodec,
        max_ref_frames: u32,
    ) -> Self {
        let codec_cap = if codec == NvCodec::Av1 {
            NVENC_RFI_AV1_MAX_REF_FRAMES
        } else {
            16
        };
        Self::resolve(requested, caps_rfi, max_ref_frames.min(codec_cap))
    }

    /// Next more conservative configuration to retry when
    /// `nvEncInitializeEncoder` rejects the current DPB depth:
    /// `12 -> 6 -> disabled` for H.264/HEVC, `<=6 -> disabled` (including AV1).
    pub const fn fallback(self) -> Option<Self> {
        if !self.enabled {
            return None;
        }
        if self.max_ref_frames > NVENC_RFI_FALLBACK_MAX_REF_FRAMES {
            Some(Self {
                enabled: true,
                max_ref_frames: NVENC_RFI_FALLBACK_MAX_REF_FRAMES,
            })
        } else {
            Some(Self {
                enabled: false,
                max_ref_frames: 0,
            })
        }
    }
}

/// Ordered `nvEncInitializeEncoder` RFI attempt schedule: the initial config
/// followed by every `fallback()` step, always ending with RFI disabled
/// (`12 -> 6 -> disabled`, `6 -> disabled`, or just `disabled`).
pub fn nvenc_rfi_init_plan(initial: NvencRfiConfig) -> Vec<NvencRfiConfig> {
    let mut plan = Vec::with_capacity(3);
    let mut next = Some(initial);
    while let Some(cfg) = next {
        plan.push(cfg);
        next = cfg.fallback();
    }
    plan
}

/// Outcome of attempting NVENC Reference Frame Invalidation for a viewer loss
/// report (`last_good_seq`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RfiOutcome {
    /// Reference frames after `last_good_seq` were invalidated in NVENC's DPB;
    /// the next encoded P-frame recovers cleanly without an IDR spike.
    Invalidated { count: usize },
    /// RFI cannot satisfy `last_good_seq` (disabled/unsupported, outside DPB
    /// window, already invalidated, or driver error); caller must force an IDR.
    FallbackKeyframe,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RfiFrameEntry {
    pub seq: Option<u64>,
    pub nvenc_timestamp: u64,
    pub invalidated: bool,
}

/// Pure DPB reference-frame history tracker mapping the last
/// `NVENC_RFI_HISTORY_CAPACITY` (24) encoded frames to their exact NVENC
/// `inputTimeStamp` values (identical semantics to the Windows tracker).
#[derive(Clone, Debug)]
pub struct RfiTracker {
    enabled: bool,
    dpb_depth: usize,
    history: VecDeque<RfiFrameEntry>,
}

impl RfiTracker {
    pub fn new(enabled: bool, dpb_depth: u32) -> Self {
        let dpb_depth = if enabled { dpb_depth as usize } else { 0 };
        Self {
            enabled: enabled && dpb_depth >= 2,
            dpb_depth,
            history: VecDeque::with_capacity(NVENC_RFI_HISTORY_CAPACITY),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn dpb_depth(&self) -> usize {
        self.dpb_depth
    }

    /// Maximum number of stored reference frames guaranteed present in NVENC's
    /// DPB when the next frame is encoded (reserves 1 slot for the current picture).
    pub fn usable_dpb_window(&self) -> usize {
        if !self.enabled {
            return 0;
        }
        self.dpb_depth.saturating_sub(1).max(1)
    }

    pub fn len(&self) -> usize {
        self.history.len()
    }

    pub fn is_empty(&self) -> bool {
        self.history.is_empty()
    }

    pub fn clear(&mut self) {
        self.history.clear();
    }

    /// Records an emitted frame `(seq, nvenc_timestamp)`. An IDR flushes all prior
    /// history because neither encoder nor decoder retains pre-IDR references.
    pub fn record_frame(&mut self, seq: u64, nvenc_timestamp: u64, is_idr: bool) {
        self.push_entry(Some(seq), nvenc_timestamp, is_idr);
    }

    /// Records a frame NVENC encoded into its DPB but whose bitstream was never
    /// emitted. It still occupies a DPB slot and must be invalidated if an
    /// earlier `last_good_seq` is requested.
    pub fn record_unemitted_frame(&mut self, nvenc_timestamp: u64, is_idr: bool) {
        self.push_entry(None, nvenc_timestamp, is_idr);
    }

    fn push_entry(&mut self, seq: Option<u64>, nvenc_timestamp: u64, is_idr: bool) {
        if is_idr {
            self.history.clear();
        }
        if self.history.len() >= NVENC_RFI_HISTORY_CAPACITY {
            self.history.pop_front();
        }
        self.history.push_back(RfiFrameEntry {
            seq,
            nvenc_timestamp,
            invalidated: false,
        });
    }

    /// Validates that `last_good_seq` is still inside NVENC's DPB window and
    /// invokes `invalidate_ts(nvenc_timestamp)` in chronological order for every
    /// non-invalidated frame encoded after `last_good_seq`.
    pub fn invalidate_after<F>(&mut self, last_good_seq: u64, mut invalidate_ts: F) -> RfiOutcome
    where
        F: FnMut(u64) -> bool,
    {
        if !self.enabled || self.dpb_depth < 2 {
            return RfiOutcome::FallbackKeyframe;
        }
        let Some(good_idx) = self
            .history
            .iter()
            .position(|entry| entry.seq == Some(last_good_seq))
        else {
            return RfiOutcome::FallbackKeyframe;
        };
        if self.history[good_idx].invalidated {
            return RfiOutcome::FallbackKeyframe;
        }
        let entries_from_good = self.history.len() - good_idx;
        if entries_from_good > self.usable_dpb_window() {
            return RfiOutcome::FallbackKeyframe;
        }

        let mut count = 0usize;
        for idx in (good_idx + 1)..self.history.len() {
            if self.history[idx].invalidated {
                continue;
            }
            let ts = self.history[idx].nvenc_timestamp;
            if !invalidate_ts(ts) {
                return RfiOutcome::FallbackKeyframe;
            }
            self.history[idx].invalidated = true;
            count += 1;
        }
        RfiOutcome::Invalidated { count }
    }
}

// ---------------------------------------------------------------------------
// NVENC 12.0 & CUDA Driver API C ABI structs
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CudaMemcpy2d {
    pub src_x_in_bytes: usize,
    pub src_y: usize,
    pub src_memory_type: u32,
    pub src_host: *const c_void,
    pub src_device: u64,
    pub src_array: *mut c_void,
    pub src_pitch: usize,
    pub dst_x_in_bytes: usize,
    pub dst_y: usize,
    pub dst_memory_type: u32,
    pub dst_host: *mut c_void,
    pub dst_device: u64,
    pub dst_array: *mut c_void,
    pub dst_pitch: usize,
    pub width_in_bytes: usize,
    pub height: usize,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NvEncQp {
    pub qp_inter_p: u32,
    pub qp_inter_b: u32,
    pub qp_intra: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncRcParams {
    pub version: u32,
    pub rate_control_mode: u32,
    pub const_qp: NvEncQp,
    pub average_bit_rate: u32,
    pub max_bit_rate: u32,
    pub vbv_buffer_size: u32,
    pub vbv_initial_delay: u32,
    pub flags: u32,
    pub min_qp: NvEncQp,
    pub max_qp: NvEncQp,
    pub initial_rc_qp: NvEncQp,
    pub temporal_layer_idx_mask: u32,
    pub temporal_layer_qp: [u8; 8],
    pub target_quality: u8,
    pub target_quality_lsb: u8,
    pub lookahead_depth: u16,
    pub low_delay_key_frame_scale: u8,
    pub y_dc_qp_index_offset: i8,
    pub u_dc_qp_index_offset: i8,
    pub v_dc_qp_index_offset: i8,
    pub qp_map_mode: u32,
    pub multi_pass: u32,
    pub alpha_layer_bitrate_ratio: u32,
    pub cb_qp_index_offset: i8,
    pub cr_qp_index_offset: i8,
    pub reserved2: u16,
    pub reserved: [u32; 4],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncConfigVuiParameters {
    pub overscan_info_present_flag: u32,
    pub overscan_info: u32,
    pub video_signal_type_present_flag: u32,
    pub video_format: u32,
    pub video_full_range_flag: u32,
    pub colour_description_present_flag: u32,
    pub colour_primaries: u32,
    pub transfer_characteristics: u32,
    pub colour_matrix: u32,
    pub chroma_sample_location_flag: u32,
    pub chroma_sample_location_top: u32,
    pub chroma_sample_location_bot: u32,
    pub bitstream_restriction_flag: u32,
    pub timing_info_present_flag: u32,
    pub num_unit_in_ticks: u32,
    pub time_scale: u32,
    pub reserved: [u32; 12],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncConfigH264 {
    pub flags: u32,
    pub level: u32,
    pub idr_period: u32,
    pub separate_colour_plane_flag: u32,
    pub disable_deblocking_filter_idc: u32,
    pub num_temporal_layers: u32,
    pub sps_id: u32,
    pub pps_id: u32,
    pub adaptive_transform_mode: u32,
    pub fmo_mode: u32,
    pub bdirect_mode: u32,
    pub entropy_coding_mode: u32,
    pub stereo_mode: u32,
    pub intra_refresh_period: u32,
    pub intra_refresh_cnt: u32,
    pub max_num_ref_frames: u32,
    pub slice_mode: u32,
    pub slice_mode_data: u32,
    pub h264_vui_parameters: NvEncConfigVuiParameters,
    pub ltr_num_frames: u32,
    pub ltr_trust_mode: u32,
    pub chroma_format_idc: u32,
    pub max_temporal_layers: u32,
    pub use_b_frames_as_ref: u32,
    pub num_ref_l0: u32,
    pub num_ref_l1: u32,
    pub reserved1: [u32; 267],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncConfigHevc {
    pub level: u32,
    pub tier: u32,
    pub min_cu_size: u32,
    pub max_cu_size: u32,
    pub flags: u32,
    pub idr_period: u32,
    pub intra_refresh_period: u32,
    pub intra_refresh_cnt: u32,
    pub max_num_ref_frames_in_dpb: u32,
    pub ltr_num_frames: u32,
    pub vps_id: u32,
    pub sps_id: u32,
    pub pps_id: u32,
    pub slice_mode: u32,
    pub slice_mode_data: u32,
    pub max_temporal_layers_minus1: u32,
    pub hevc_vui_parameters: NvEncConfigVuiParameters,
    pub ltr_trust_mode: u32,
    pub use_b_frames_as_ref: u32,
    pub num_ref_l0: u32,
    pub num_ref_l1: u32,
    pub reserved1: [u32; 214],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncConfigAv1 {
    pub level: u32,
    pub tier: u32,
    pub min_part_size: u32,
    pub max_part_size: u32,
    pub flags: u32,
    pub idr_period: u32,
    pub intra_refresh_period: u32,
    pub intra_refresh_cnt: u32,
    pub max_num_ref_frames_in_dpb: u32,
    pub num_tile_columns: u32,
    pub num_tile_rows: u32,
    pub tile_widths: *mut u32,
    pub tile_heights: *mut u32,
    pub max_temporal_layers_minus1: u32,
    pub color_primaries: u32,
    pub transfer_characteristics: u32,
    pub matrix_coefficients: u32,
    pub color_range: u32,
    pub chroma_sample_position: u32,
    pub use_b_frames_as_ref: u32,
    pub film_grain_params: *mut c_void,
    pub num_fwd_refs: u32,
    pub num_bwd_refs: u32,
    pub reserved1: [u32; 235],
    pub reserved2: [*mut c_void; 62],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub union NvEncCodecConfig {
    pub h264: NvEncConfigH264,
    pub hevc: NvEncConfigHevc,
    pub av1: NvEncConfigAv1,
    pub reserved: [u32; 320],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncConfig {
    pub version: u32,
    pub profile_guid: NvEncGuid,
    pub gop_length: u32,
    pub frame_interval_p: i32,
    pub mono_chrome_encoding: u32,
    pub frame_field_mode: u32,
    pub mv_precision: u32,
    pub rc_params: NvEncRcParams,
    pub encode_codec_config: NvEncCodecConfig,
    pub reserved: [u32; 278],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncPresetConfig {
    pub version: u32,
    pub preset_cfg: NvEncConfig,
    pub reserved1: [u32; 255],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncInitializeParams {
    pub version: u32,
    pub encode_guid: NvEncGuid,
    pub preset_guid: NvEncGuid,
    pub encode_width: u32,
    pub encode_height: u32,
    pub dar_width: u32,
    pub dar_height: u32,
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub enable_encode_async: u32,
    pub enable_ptd: u32,
    pub flags: u32,
    pub priv_data_size: u32,
    pub priv_data: *mut c_void,
    pub encode_config: *mut NvEncConfig,
    pub max_encode_width: u32,
    pub max_encode_height: u32,
    pub max_me_hint_counts_per_block: [[u32; 4]; 2],
    pub tuning_info: u32,
    pub buffer_format: u32,
    pub reserved: [u32; 287],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncReconfigureParams {
    pub version: u32,
    pub re_init_encode_params: NvEncInitializeParams,
    pub flags: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncOpenEncodeSessionExParams {
    pub version: u32,
    pub device_type: u32,
    pub device: *mut c_void,
    pub reserved: *mut c_void,
    pub api_version: u32,
    pub reserved1: [u32; 253],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncRegisterResource {
    pub version: u32,
    pub resource_type: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub sub_resource_index: u32,
    pub resource_to_register: *mut c_void,
    pub registered_resource: *mut c_void,
    pub buffer_format: u32,
    pub buffer_usage: u32,
    pub p_input_fence_point: *mut c_void,
    pub reserved1: [u32; 247],
    pub reserved2: [*mut c_void; 61],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncMapInputResource {
    pub version: u32,
    pub sub_resource_index: u32,
    pub input_resource: *mut c_void,
    pub registered_resource: *mut c_void,
    pub mapped_resource: *mut c_void,
    pub mapped_buffer_fmt: u32,
    pub reserved1: [u32; 251],
    pub reserved2: [*mut c_void; 63],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncCreateBitstreamBuffer {
    pub version: u32,
    pub size: u32,
    pub memory_heap: u32,
    pub reserved: u32,
    pub bitstream_buffer: *mut c_void,
    pub bitstream_buffer_ptr: *mut c_void,
    pub reserved1: [u32; 58],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncPicParams {
    pub version: u32,
    pub input_width: u32,
    pub input_height: u32,
    pub input_pitch: u32,
    pub encode_pic_flags: u32,
    pub frame_idx: u32,
    pub input_timestamp: u64,
    pub input_duration: u64,
    pub input_buffer: *mut c_void,
    pub output_bitstream: *mut c_void,
    pub completion_event: *mut c_void,
    pub buffer_fmt: u32,
    pub picture_struct: u32,
    pub picture_type: u32,
    pub _pad_after_pic_type: u32,
    pub _codec_and_tail: [u64; 410],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncLockBitstream {
    pub version: u32,
    pub flags: u32,
    pub output_bitstream: *mut c_void,
    pub slice_offsets: *mut u32,
    pub frame_idx: u32,
    pub hw_encode_status: u32,
    pub num_slices: u32,
    pub bitstream_size_in_bytes: u32,
    pub output_timestamp: u64,
    pub output_duration: u64,
    pub bitstream_buffer_ptr: *mut c_void,
    pub picture_type: u32,
    pub picture_struct: u32,
    pub frame_avg_qp: u32,
    pub frame_satd: u32,
    pub ltr_frame_idx: u32,
    pub ltr_frame_bitmap: u32,
    pub temporal_id: u32,
    pub reserved: [u32; 12],
    pub intra_mb_count: u32,
    pub inter_mb_count: u32,
    pub average_mvx: i32,
    pub average_mvy: i32,
    pub alpha_layer_size_in_bytes: u32,
    pub reserved1: [u32; 218],
    pub reserved2: [*mut c_void; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NvEncCapsParam {
    pub version: u32,
    pub caps_to_query: u32,
    pub reserved: [u32; 62],
}

#[allow(dead_code)]
#[repr(C)]
pub struct NvEncodeApiFunctionList {
    pub version: u32,
    pub reserved: u32,
    pub nv_enc_open_encode_session: *mut c_void,
    pub nv_enc_get_encode_guid_count: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> u32>,
    pub nv_enc_get_encode_profile_guid_count: *mut c_void,
    pub nv_enc_get_encode_profile_guids: *mut c_void,
    pub nv_enc_get_encode_guids:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncGuid, u32, *mut u32) -> u32>,
    pub nv_enc_get_input_format_count:
        Option<unsafe extern "C" fn(*mut c_void, NvEncGuid, *mut u32) -> u32>,
    pub nv_enc_get_input_formats:
        Option<unsafe extern "C" fn(*mut c_void, NvEncGuid, *mut u32, u32, *mut u32) -> u32>,
    pub nv_enc_get_encode_caps:
        Option<unsafe extern "C" fn(*mut c_void, NvEncGuid, *mut NvEncCapsParam, *mut i32) -> u32>,
    pub nv_enc_get_encode_preset_count: *mut c_void,
    pub nv_enc_get_encode_preset_guids: *mut c_void,
    pub nv_enc_get_encode_preset_config: *mut c_void,
    pub nv_enc_initialize_encoder:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncInitializeParams) -> u32>,
    pub nv_enc_create_input_buffer: *mut c_void,
    pub nv_enc_destroy_input_buffer: *mut c_void,
    pub nv_enc_create_bitstream_buffer:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncCreateBitstreamBuffer) -> u32>,
    pub nv_enc_destroy_bitstream_buffer:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32>,
    pub nv_enc_encode_picture:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncPicParams) -> u32>,
    pub nv_enc_lock_bitstream:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncLockBitstream) -> u32>,
    pub nv_enc_unlock_bitstream: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32>,
    pub nv_enc_lock_input_buffer: *mut c_void,
    pub nv_enc_unlock_input_buffer: *mut c_void,
    pub nv_enc_get_encode_stats: *mut c_void,
    pub nv_enc_get_sequence_params: *mut c_void,
    pub nv_enc_register_async_event: *mut c_void,
    pub nv_enc_unregister_async_event: *mut c_void,
    pub nv_enc_map_input_resource:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncMapInputResource) -> u32>,
    pub nv_enc_unmap_input_resource: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32>,
    pub nv_enc_destroy_encoder: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub nv_enc_invalidate_ref_frames: PNvEncInvalidateRefFrames,
    pub nv_enc_open_encode_session_ex:
        Option<unsafe extern "C" fn(*mut NvEncOpenEncodeSessionExParams, *mut *mut c_void) -> u32>,
    pub nv_enc_register_resource:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncRegisterResource) -> u32>,
    pub nv_enc_unregister_resource: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32>,
    pub nv_enc_reconfigure_encoder:
        Option<unsafe extern "C" fn(*mut c_void, *mut NvEncReconfigureParams) -> u32>,
    pub reserved1: *mut c_void,
    pub nv_enc_create_mv_buffer: *mut c_void,
    pub nv_enc_destroy_mv_buffer: *mut c_void,
    pub nv_enc_run_motion_estimation_only: *mut c_void,
    pub nv_enc_get_last_error_string:
        Option<unsafe extern "C" fn(*mut c_void) -> *const core::ffi::c_char>,
    pub nv_enc_set_io_cuda_streams: *mut c_void,
    pub nv_enc_get_encode_preset_config_ex: Option<
        unsafe extern "C" fn(*mut c_void, NvEncGuid, NvEncGuid, u32, *mut NvEncPresetConfig) -> u32,
    >,
    pub nv_enc_get_sequence_param_ex: *mut c_void,
    pub nv_enc_restore_encoder_state: *mut c_void,
    pub nv_enc_lookahead_picture: *mut c_void,
    pub reserved2: [*mut c_void; 275],
}

/// `NVENCSTATUS NvEncInvalidateRefFrames(void* encoder, uint64_t invalidRefFrameTimeStamp)`.
pub type PNvEncInvalidateRefFrames = Option<unsafe extern "C" fn(*mut c_void, u64) -> u32>;

// Compile-time ABI layout assertions for the NVENC RFI FFI slot, DPB fields, and
// synchronous-mode init field (Video Codec SDK 12.0 / 12.1 `nvEncodeAPI.h`, LP64).
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(NV_ENC_CAPS_SUPPORT_INTRA_REFRESH == 25);
    assert!(NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION == 28);
    assert!(NV_ENC_CAPS_SUPPORT_MULTIPLE_REF_FRAMES == 47);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_destroy_encoder) == 224);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_invalidate_ref_frames) == 232);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_open_encode_session_ex) == 240);
    assert!(offset_of!(NvEncodeApiFunctionList, nv_enc_reconfigure_encoder) == 264);
    assert!(size_of::<NvEncodeApiFunctionList>() == 2552);
    assert!(offset_of!(NvEncConfigH264, max_num_ref_frames) == 60);
    assert!(offset_of!(NvEncConfigHevc, max_num_ref_frames_in_dpb) == 32);
    assert!(offset_of!(NvEncConfigAv1, max_num_ref_frames_in_dpb) == 32);
    assert!(offset_of!(NvEncInitializeParams, enable_encode_async) == 60);
    assert!(offset_of!(NvEncInitializeParams, enable_ptd) == 64);
    assert!(offset_of!(NvEncLockBitstream, picture_type) == 64);
    assert!(NVENC_LINUX_ENABLE_ENCODE_ASYNC == 0);
    assert!(NVENC_RING_LEN == 2);
};

/// Applies Sunshine-grade ultra-low-latency CBR + single-frame VBV, infinite GOP,
/// optional periodic intra-refresh, and the RFI DPB depth onto a preset `NvEncConfig`.
///
/// Mirrors the Windows NVENC policy: the GOP/IDR period is always infinite, so
/// keyframes are only emitted on the first frame or on explicit request
/// (viewer recovery when RFI cannot satisfy the loss report).
pub fn configure_ultra_low_latency(
    cfg: &mut NvEncConfig,
    codec: NvCodec,
    fps: u16,
    bitrate_bps: u32,
    intra_refresh: NvencIntraRefreshConfig,
    rfi: NvencRfiConfig,
) {
    let fps = fps.max(1);
    let vbv_bits = single_frame_vbv_bits(bitrate_bps, fps);

    cfg.version = NV_ENC_CONFIG_VER;
    cfg.profile_guid = profile_guid(codec);
    cfg.gop_length = NVENC_INFINITE_GOPLENGTH;
    cfg.frame_interval_p = 1; // 0 B-frames (IPPP...)
    cfg.frame_field_mode = NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME;

    cfg.rc_params.version = NV_ENC_RC_PARAMS_VER;
    cfg.rc_params.rate_control_mode = NV_ENC_PARAMS_RC_CBR;
    cfg.rc_params.average_bit_rate = bitrate_bps;
    cfg.rc_params.max_bit_rate = bitrate_bps;
    cfg.rc_params.vbv_buffer_size = vbv_bits;
    cfg.rc_params.vbv_initial_delay = vbv_bits;
    cfg.rc_params.flags =
        (cfg.rc_params.flags & !RC_FLAG_ENABLE_LOOKAHEAD) | RC_FLAG_ZERO_REORDER_DELAY;
    cfg.rc_params.lookahead_depth = 0;
    cfg.rc_params.low_delay_key_frame_scale = 1;

    let (ir_period, ir_cnt) = if intra_refresh.enabled {
        (intra_refresh.period, intra_refresh.count)
    } else {
        (0, 0)
    };
    let dpb = rfi_dpb_frames(codec, rfi);

    match codec {
        NvCodec::H264 => {
            let h264 = unsafe { &mut cfg.encode_codec_config.h264 };
            h264.flags = (h264.flags
                & !(H264_FLAG_ENABLE_FILLER_DATA | H264_FLAG_ENABLE_INTRA_REFRESH))
                | H264_FLAG_OUTPUT_AUD
                | H264_FLAG_REPEAT_SPSPPS;
            if intra_refresh.enabled {
                h264.flags |= H264_FLAG_ENABLE_INTRA_REFRESH;
            }
            h264.idr_period = NVENC_INFINITE_GOPLENGTH;
            h264.intra_refresh_period = ir_period;
            h264.intra_refresh_cnt = ir_cnt;
            h264.max_num_ref_frames = dpb;
            h264.chroma_format_idc = 1;
            apply_bt709_vui(&mut h264.h264_vui_parameters);
        }
        NvCodec::Hevc => {
            let hevc = unsafe { &mut cfg.encode_codec_config.hevc };
            hevc.flags = (hevc.flags
                & !(HEVC_CHROMA_FORMAT_MASK
                    | HEVC_BIT_DEPTH_MINUS8_MASK
                    | HEVC_FLAG_ENABLE_FILLER_DATA
                    | HEVC_FLAG_ENABLE_INTRA_REFRESH))
                | HEVC_FLAG_OUTPUT_AUD
                | HEVC_FLAG_REPEAT_SPSPPS
                | (1u32 << HEVC_CHROMA_FORMAT_SHIFT);
            if intra_refresh.enabled {
                hevc.flags |= HEVC_FLAG_ENABLE_INTRA_REFRESH;
            }
            hevc.idr_period = NVENC_INFINITE_GOPLENGTH;
            hevc.intra_refresh_period = ir_period;
            hevc.intra_refresh_cnt = ir_cnt;
            hevc.max_num_ref_frames_in_dpb = dpb;
            apply_bt709_vui(&mut hevc.hevc_vui_parameters);
        }
        NvCodec::Av1 => {
            let av1 = unsafe { &mut cfg.encode_codec_config.av1 };
            av1.flags = (av1.flags
                & !(AV1_FLAG_OUTPUT_ANNEX_B
                    | AV1_CHROMA_FORMAT_MASK
                    | AV1_INPUT_BIT_DEPTH_MINUS8_MASK
                    | AV1_PIXEL_BIT_DEPTH_MINUS8_MASK
                    | AV1_FLAG_ENABLE_INTRA_REFRESH))
                | AV1_FLAG_REPEAT_SEQ_HDR
                | (1u32 << AV1_CHROMA_FORMAT_SHIFT);
            if intra_refresh.enabled {
                av1.flags |= AV1_FLAG_ENABLE_INTRA_REFRESH;
            }
            av1.idr_period = NVENC_INFINITE_GOPLENGTH;
            av1.intra_refresh_period = ir_period;
            av1.intra_refresh_cnt = ir_cnt;
            av1.max_num_ref_frames_in_dpb = dpb;
            av1.color_primaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
            av1.transfer_characteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
            av1.matrix_coefficients = NV_ENC_VUI_MATRIX_COEFFS_BT709;
            av1.color_range = 0; // studio swing
        }
    }
}

/// DPB depth written into the codec config for `rfi` (`0` = driver default).
pub fn rfi_dpb_frames(codec: NvCodec, rfi: NvencRfiConfig) -> u32 {
    if !rfi.enabled {
        return 0;
    }
    let cap = if codec == NvCodec::Av1 {
        NVENC_RFI_AV1_MAX_REF_FRAMES
    } else {
        16
    };
    rfi.max_ref_frames.clamp(2, cap)
}

fn apply_bt709_vui(vui: &mut NvEncConfigVuiParameters) {
    vui.video_signal_type_present_flag = 1;
    vui.video_format = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
    vui.video_full_range_flag = 0;
    vui.colour_description_present_flag = 1;
    vui.colour_primaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
    vui.transfer_characteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
    vui.colour_matrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
}

/// Updates rate-control fields in place for live `NvEncReconfigureEncoder`.
pub fn apply_live_bitrate(cfg: &mut NvEncConfig, fps: u16, bitrate_bps: u32) {
    let vbv_bits = single_frame_vbv_bits(bitrate_bps, fps);
    cfg.rc_params.average_bit_rate = bitrate_bps;
    cfg.rc_params.max_bit_rate = bitrate_bps;
    cfg.rc_params.vbv_buffer_size = vbv_bits;
    cfg.rc_params.vbv_initial_delay = vbv_bits;
}

#[cfg(test)]
mod tests {
    use core::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn nvenc_abi_struct_sizes_and_rfi_offsets_match_sdk_12() {
        assert_eq!(size_of::<CudaMemcpy2d>(), 128);
        assert_eq!(offset_of!(CudaMemcpy2d, src_memory_type), 16);
        assert_eq!(offset_of!(CudaMemcpy2d, src_host), 24);
        assert_eq!(offset_of!(CudaMemcpy2d, src_pitch), 48);
        assert_eq!(offset_of!(CudaMemcpy2d, dst_memory_type), 72);
        assert_eq!(offset_of!(CudaMemcpy2d, dst_device), 88);
        assert_eq!(offset_of!(CudaMemcpy2d, dst_pitch), 104);
        assert_eq!(offset_of!(CudaMemcpy2d, width_in_bytes), 112);
        assert_eq!(offset_of!(CudaMemcpy2d, height), 120);

        assert_eq!(size_of::<NvEncGuid>(), 16);
        assert_eq!(size_of::<NvEncodeApiFunctionList>(), 2552);
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_guid_count),
            16
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_guids),
            40
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_get_input_format_count),
            48
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_get_input_formats),
            56
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_caps),
            64
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_initialize_encoder),
            96
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_create_bitstream_buffer),
            120
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_encode_picture),
            136
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_lock_bitstream),
            144
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_map_input_resource),
            208
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_destroy_encoder),
            224
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_invalidate_ref_frames),
            232
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_open_encode_session_ex),
            240
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_register_resource),
            248
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_reconfigure_encoder),
            264
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_get_last_error_string),
            304
        );
        assert_eq!(
            offset_of!(NvEncodeApiFunctionList, nv_enc_get_encode_preset_config_ex),
            320
        );

        assert_eq!(NV_ENC_CAPS_SUPPORT_INTRA_REFRESH, 25);
        assert_eq!(NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION, 28);
        assert_eq!(NV_ENC_CAPS_SUPPORT_MULTIPLE_REF_FRAMES, 47);

        assert_eq!(size_of::<NvEncOpenEncodeSessionExParams>(), 1552);
        assert_eq!(offset_of!(NvEncOpenEncodeSessionExParams, device), 8);
        assert_eq!(offset_of!(NvEncOpenEncodeSessionExParams, api_version), 24);

        assert_eq!(size_of::<NvEncRcParams>(), 128);
        assert_eq!(offset_of!(NvEncRcParams, average_bit_rate), 20);
        assert_eq!(offset_of!(NvEncRcParams, vbv_buffer_size), 28);
        assert_eq!(offset_of!(NvEncRcParams, vbv_initial_delay), 32);
        assert_eq!(offset_of!(NvEncRcParams, flags), 36);
        assert_eq!(offset_of!(NvEncRcParams, low_delay_key_frame_scale), 92);
        assert_eq!(offset_of!(NvEncRcParams, multi_pass), 100);

        assert_eq!(size_of::<NvEncConfigVuiParameters>(), 112);
        assert_eq!(size_of::<NvEncConfigH264>(), 1792);
        assert_eq!(offset_of!(NvEncConfigH264, idr_period), 8);
        assert_eq!(offset_of!(NvEncConfigH264, intra_refresh_period), 52);
        assert_eq!(offset_of!(NvEncConfigH264, intra_refresh_cnt), 56);
        assert_eq!(offset_of!(NvEncConfigH264, max_num_ref_frames), 60);
        assert_eq!(offset_of!(NvEncConfigH264, h264_vui_parameters), 72);
        assert_eq!(offset_of!(NvEncConfigH264, chroma_format_idc), 192);

        assert_eq!(size_of::<NvEncConfigHevc>(), 1560);
        assert_eq!(offset_of!(NvEncConfigHevc, flags), 16);
        assert_eq!(offset_of!(NvEncConfigHevc, idr_period), 20);
        assert_eq!(offset_of!(NvEncConfigHevc, intra_refresh_period), 24);
        assert_eq!(offset_of!(NvEncConfigHevc, intra_refresh_cnt), 28);
        assert_eq!(offset_of!(NvEncConfigHevc, max_num_ref_frames_in_dpb), 32);
        assert_eq!(offset_of!(NvEncConfigHevc, hevc_vui_parameters), 64);

        assert_eq!(size_of::<NvEncConfigAv1>(), 1552);
        assert_eq!(offset_of!(NvEncConfigAv1, flags), 16);
        assert_eq!(offset_of!(NvEncConfigAv1, idr_period), 20);
        assert_eq!(offset_of!(NvEncConfigAv1, intra_refresh_period), 24);
        assert_eq!(offset_of!(NvEncConfigAv1, intra_refresh_cnt), 28);
        assert_eq!(offset_of!(NvEncConfigAv1, max_num_ref_frames_in_dpb), 32);
        assert_eq!(offset_of!(NvEncConfigAv1, color_primaries), 68);
        assert_eq!(offset_of!(NvEncConfigAv1, color_range), 80);

        assert_eq!(size_of::<NvEncCodecConfig>(), 1792);
        assert_eq!(size_of::<NvEncConfig>(), 3584);
        assert_eq!(offset_of!(NvEncConfig, rc_params), 40);
        assert_eq!(offset_of!(NvEncConfig, encode_codec_config), 168);

        assert_eq!(size_of::<NvEncPresetConfig>(), 5128);
        assert_eq!(offset_of!(NvEncPresetConfig, preset_cfg), 8);

        assert_eq!(size_of::<NvEncInitializeParams>(), 1808);
        assert_eq!(offset_of!(NvEncInitializeParams, encode_width), 36);
        assert_eq!(offset_of!(NvEncInitializeParams, enable_encode_async), 60);
        assert_eq!(offset_of!(NvEncInitializeParams, enable_ptd), 64);
        assert_eq!(offset_of!(NvEncInitializeParams, encode_config), 88);
        assert_eq!(offset_of!(NvEncInitializeParams, tuning_info), 136);

        assert_eq!(size_of::<NvEncReconfigureParams>(), 1824);
        assert_eq!(offset_of!(NvEncReconfigureParams, re_init_encode_params), 8);
        assert_eq!(offset_of!(NvEncReconfigureParams, flags), 1816);

        assert_eq!(size_of::<NvEncRegisterResource>(), 1536);
        assert_eq!(offset_of!(NvEncRegisterResource, resource_to_register), 24);
        assert_eq!(offset_of!(NvEncRegisterResource, registered_resource), 32);
        assert_eq!(offset_of!(NvEncRegisterResource, buffer_format), 40);

        assert_eq!(size_of::<NvEncMapInputResource>(), 1544);
        assert_eq!(offset_of!(NvEncMapInputResource, registered_resource), 16);
        assert_eq!(offset_of!(NvEncMapInputResource, mapped_resource), 24);
        assert_eq!(offset_of!(NvEncMapInputResource, mapped_buffer_fmt), 32);

        assert_eq!(size_of::<NvEncCreateBitstreamBuffer>(), 776);
        assert_eq!(offset_of!(NvEncCreateBitstreamBuffer, bitstream_buffer), 16);

        assert_eq!(size_of::<NvEncPicParams>(), 3360);
        assert_eq!(offset_of!(NvEncPicParams, input_buffer), 40);
        assert_eq!(offset_of!(NvEncPicParams, output_bitstream), 48);
        assert_eq!(offset_of!(NvEncPicParams, buffer_fmt), 64);
        assert_eq!(offset_of!(NvEncPicParams, picture_struct), 68);
        assert_eq!(offset_of!(NvEncPicParams, picture_type), 72);

        assert_eq!(size_of::<NvEncLockBitstream>(), 1544);
        assert_eq!(offset_of!(NvEncLockBitstream, output_bitstream), 8);
        assert_eq!(offset_of!(NvEncLockBitstream, frame_idx), 24);
        assert_eq!(offset_of!(NvEncLockBitstream, bitstream_size_in_bytes), 36);
        assert_eq!(offset_of!(NvEncLockBitstream, bitstream_buffer_ptr), 56);
        assert_eq!(offset_of!(NvEncLockBitstream, picture_type), 64);

        assert_eq!(size_of::<NvEncCapsParam>(), 256);
    }

    #[test]
    fn nvenc_version_macros_and_driver_negotiation_are_exact() {
        assert_eq!(NVENCAPI_VERSION, 0x0000_000c);
        assert_eq!(NV_ENCODE_API_FUNCTION_LIST_VER, 0x7002_000c);
        assert_eq!(NV_ENC_CONFIG_VER, 0xf008_000c);
        assert_eq!(NV_ENC_INITIALIZE_PARAMS_VER, 0xf005_000c);
        assert_eq!(NV_ENC_RECONFIGURE_PARAMS_VER, 0xf001_000c);
        assert_eq!(NV_ENC_PRESET_CONFIG_VER, 0xf004_000c);
        assert_eq!(NV_ENC_PIC_PARAMS_VER, 0xf006_000c);
        assert_eq!(NV_ENC_LOCK_BITSTREAM_VER, 0x7002_000c);

        assert_eq!(parse_driver_nvenc_version((12 << 4) | 2), (12, 2));
        assert!(driver_supports_nvenc_12(12 << 4));
        assert!(driver_supports_nvenc_12((12 << 4) | 2));
        assert!(driver_supports_nvenc_12(13 << 4));
        assert!(!driver_supports_nvenc_12((11 << 4) | 1));
    }

    #[test]
    fn intra_refresh_and_rfi_env_and_fallback_plan_match_windows() {
        assert_eq!(NVENC_RING_LEN, 2);
        assert_eq!(NVENC_LINUX_ENABLE_ENCODE_ASYNC, 0);
        assert_eq!(NVENC_RFI_MAX_REF_FRAMES, 12);
        assert_eq!(NVENC_RFI_AV1_MAX_REF_FRAMES, 6);
        assert_eq!(NVENC_RFI_FALLBACK_MAX_REF_FRAMES, 6);
        assert_eq!(NVENC_RFI_HISTORY_CAPACITY, 24);

        assert_eq!(nvenc_intra_refresh_params(30), (90, 10));
        assert_eq!(nvenc_intra_refresh_params(60), (180, 20));
        assert_eq!(nvenc_intra_refresh_params(120), (360, 40));
        assert_eq!(nvenc_intra_refresh_params(144), (432, 48));
        let (p1, c1) = nvenc_intra_refresh_params(1);
        assert!(c1 >= 1 && c1 < p1);

        assert!(!parse_nvenc_intra_refresh(None));
        assert!(!parse_nvenc_intra_refresh(Some("0")));
        assert!(parse_nvenc_intra_refresh(Some("1")));
        assert!(parse_nvenc_intra_refresh(Some("true")));
        assert!(parse_nvenc_intra_refresh(Some("Yes")));
        assert!(parse_nvenc_intra_refresh(Some(" on ")));

        assert!(parse_nvenc_rfi(None));
        assert!(parse_nvenc_rfi(Some("1")));
        assert!(!parse_nvenc_rfi(Some("0")));
        assert!(!parse_nvenc_rfi(Some("false")));
        assert!(!parse_nvenc_rfi(Some("Off")));

        let h264_rfi =
            NvencRfiConfig::resolve_for_codec(true, true, NvCodec::H264, NVENC_RFI_MAX_REF_FRAMES);
        assert_eq!(
            nvenc_rfi_init_plan(h264_rfi),
            vec![
                NvencRfiConfig {
                    enabled: true,
                    max_ref_frames: 12,
                },
                NvencRfiConfig {
                    enabled: true,
                    max_ref_frames: 6,
                },
                NvencRfiConfig::default(),
            ]
        );

        let av1_rfi =
            NvencRfiConfig::resolve_for_codec(true, true, NvCodec::Av1, NVENC_RFI_MAX_REF_FRAMES);
        assert_eq!(
            nvenc_rfi_init_plan(av1_rfi),
            vec![
                NvencRfiConfig {
                    enabled: true,
                    max_ref_frames: 6,
                },
                NvencRfiConfig::default(),
            ]
        );
    }

    #[test]
    fn configure_ultra_low_latency_sets_infinite_gop_rfi_dpb_and_intra_refresh() {
        assert_eq!(single_frame_vbv_bits(20_000_000, 60), 416_666);
        assert_eq!(single_frame_vbv_bits(70_000_000, 120), 729_166);
        assert_eq!(single_frame_vbv_bits(500_000, 120), 65_536);

        assert_eq!(
            pixel_format_to_nvenc("bgr0"),
            Some(NV_ENC_BUFFER_FORMAT_ARGB)
        );
        assert_eq!(
            pixel_format_to_nvenc("bgra"),
            Some(NV_ENC_BUFFER_FORMAT_ARGB)
        );
        assert_eq!(
            pixel_format_to_nvenc("rgb0"),
            Some(NV_ENC_BUFFER_FORMAT_ABGR)
        );
        assert_eq!(
            pixel_format_to_nvenc("rgba"),
            Some(NV_ENC_BUFFER_FORMAT_ABGR)
        );
        assert_eq!(pixel_format_to_nvenc("nv12"), None);

        let ir = NvencIntraRefreshConfig::resolve(true, true, 60);
        assert_eq!(
            ir,
            NvencIntraRefreshConfig {
                enabled: true,
                period: 180,
                count: 20
            }
        );

        for codec in [NvCodec::H264, NvCodec::Hevc, NvCodec::Av1] {
            let rfi =
                NvencRfiConfig::resolve_for_codec(true, true, codec, NVENC_RFI_MAX_REF_FRAMES);
            let mut cfg: NvEncConfig = unsafe { core::mem::zeroed() };
            cfg.rc_params.flags = RC_FLAG_ENABLE_LOOKAHEAD;
            configure_ultra_low_latency(&mut cfg, codec, 60, 35_000_000, ir, rfi);
            assert_eq!(cfg.version, NV_ENC_CONFIG_VER);
            assert_eq!(cfg.profile_guid, profile_guid(codec));
            assert_eq!(cfg.gop_length, NVENC_INFINITE_GOPLENGTH);
            assert_eq!(cfg.frame_interval_p, 1);
            assert_eq!(cfg.rc_params.rate_control_mode, NV_ENC_PARAMS_RC_CBR);
            assert_eq!(cfg.rc_params.average_bit_rate, 35_000_000);
            assert_eq!(cfg.rc_params.max_bit_rate, 35_000_000);
            assert_eq!(
                cfg.rc_params.vbv_buffer_size,
                single_frame_vbv_bits(35_000_000, 60)
            );
            assert_eq!(
                cfg.rc_params.vbv_initial_delay,
                cfg.rc_params.vbv_buffer_size
            );
            assert_eq!(cfg.rc_params.flags & RC_FLAG_ENABLE_LOOKAHEAD, 0);
            assert_ne!(cfg.rc_params.flags & RC_FLAG_ZERO_REORDER_DELAY, 0);

            unsafe {
                match codec {
                    NvCodec::H264 => {
                        assert_eq!(
                            cfg.encode_codec_config.h264.idr_period,
                            NVENC_INFINITE_GOPLENGTH
                        );
                        assert_eq!(cfg.encode_codec_config.h264.max_num_ref_frames, 12);
                        assert_eq!(cfg.encode_codec_config.h264.intra_refresh_period, 180);
                        assert_eq!(cfg.encode_codec_config.h264.intra_refresh_cnt, 20);
                        assert_ne!(
                            cfg.encode_codec_config.h264.flags & H264_FLAG_ENABLE_INTRA_REFRESH,
                            0
                        );
                    }
                    NvCodec::Hevc => {
                        assert_eq!(
                            cfg.encode_codec_config.hevc.idr_period,
                            NVENC_INFINITE_GOPLENGTH
                        );
                        assert_eq!(cfg.encode_codec_config.hevc.max_num_ref_frames_in_dpb, 12);
                        assert_eq!(cfg.encode_codec_config.hevc.intra_refresh_period, 180);
                        assert_eq!(cfg.encode_codec_config.hevc.intra_refresh_cnt, 20);
                        assert_ne!(
                            cfg.encode_codec_config.hevc.flags & HEVC_FLAG_ENABLE_INTRA_REFRESH,
                            0
                        );
                    }
                    NvCodec::Av1 => {
                        assert_eq!(
                            cfg.encode_codec_config.av1.idr_period,
                            NVENC_INFINITE_GOPLENGTH
                        );
                        assert_eq!(cfg.encode_codec_config.av1.max_num_ref_frames_in_dpb, 6);
                        assert_eq!(cfg.encode_codec_config.av1.intra_refresh_period, 180);
                        assert_eq!(cfg.encode_codec_config.av1.intra_refresh_cnt, 20);
                        assert_ne!(
                            cfg.encode_codec_config.av1.flags & AV1_FLAG_ENABLE_INTRA_REFRESH,
                            0
                        );
                    }
                }
            }

            apply_live_bitrate(&mut cfg, 60, 50_000_000);
            assert_eq!(cfg.rc_params.average_bit_rate, 50_000_000);
            assert_eq!(
                cfg.rc_params.vbv_buffer_size,
                single_frame_vbv_bits(50_000_000, 60)
            );
            assert_eq!(
                cfg.rc_params.vbv_initial_delay,
                cfg.rc_params.vbv_buffer_size
            );
        }
    }

    #[test]
    fn rfi_tracker_enforces_dpb_window_idr_reset_and_invalidation_order() {
        let mut tracker = RfiTracker::new(true, NVENC_RFI_MAX_REF_FRAMES);
        assert!(tracker.is_enabled());
        assert_eq!(tracker.dpb_depth(), 12);
        assert_eq!(tracker.usable_dpb_window(), 11);

        for seq in 0..=13u64 {
            tracker.record_frame(seq, seq * 1_000, seq == 0);
        }
        assert_eq!(tracker.len(), 14);

        // seq=4 -> 10 entries in window (4..=13 <= usable_window 11), allowed!
        let mut invalidated_ts = Vec::new();
        assert_eq!(
            tracker.invalidate_after(4, |ts| {
                invalidated_ts.push(ts);
                true
            }),
            RfiOutcome::Invalidated { count: 9 }
        );
        assert_eq!(
            invalidated_ts,
            (5..=13).map(|s| s * 1_000).collect::<Vec<_>>()
        );

        // Subsequent invalidation after seq=2 would span 12 entries (> usable_window 11) -> IDR.
        assert_eq!(
            tracker.invalidate_after(2, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // Already-invalidated frame cannot be used as last_good_seq.
        assert_eq!(
            tracker.invalidate_after(6, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // Unemitted frame still consumes DPB window (now 4..=13 + unemitted = 11 entries)
        // and gets invalidated when recovering from seq=4.
        tracker.record_unemitted_frame(14_000, false);
        let mut ts2 = Vec::new();
        assert_eq!(
            tracker.invalidate_after(4, |ts| {
                ts2.push(ts);
                true
            }),
            RfiOutcome::Invalidated { count: 1 }
        );
        assert_eq!(ts2, vec![14_000]);

        // IDR clears prior history.
        tracker.record_frame(16, 16_000, true);
        assert_eq!(tracker.len(), 1);
        assert_eq!(
            tracker.invalidate_after(4, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // AV1 6-frame DPB has usable_dpb_window = 5.
        let mut av1 = RfiTracker::new(true, NVENC_RFI_AV1_MAX_REF_FRAMES);
        assert_eq!(av1.usable_dpb_window(), 5);
        for seq in 0..=5u64 {
            av1.record_frame(seq, seq * 500, seq == 0);
        }
        assert_eq!(
            av1.invalidate_after(1, |_| true),
            RfiOutcome::Invalidated { count: 4 }
        );
        assert_eq!(
            av1.invalidate_after(0, |_| true),
            RfiOutcome::FallbackKeyframe
        );
    }
}
