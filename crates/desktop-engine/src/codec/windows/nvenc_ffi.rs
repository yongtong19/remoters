//! NVENC Video Codec SDK 12.1 / 12.0 C ABI structures, GUIDs, version
//! negotiation, and pure rate-control / format-mapping helpers.
//!
//! Kept free of Win32/D3D11 crate dependencies so ABI size/offset assertions
//! and rate-control unit tests run cleanly cross-platform.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::{collections::VecDeque, ffi::c_void};

// ---------------------------------------------------------------------------
// NVENC API Version & Struct Versioning (NVENC Video Codec SDK 12.1 / 12.0)
// ---------------------------------------------------------------------------

pub const NVENC_INFINITE_GOPLENGTH: u32 = 0xffff_ffff;
pub const NVENC_ASYNC_RING_LEN: usize = 2;
/// Default DPB reference frame capacity configured when NVENC Reference Frame
/// Invalidation (RFI) is enabled for H.264/HEVC (`usable_dpb_window = 11`
/// frames, ~92 ms of history at 120 Hz, ~183 ms at 60 Hz).
pub const NVENC_RFI_MAX_REF_FRAMES: u32 = 12;
/// Ada Lovelace NVENC AV1 retains fewer short-term reference slots than
/// H.264/HEVC; capping AV1 RFI DPB at 6 (`usable_dpb_window = 5` frames,
/// ~42 ms at 120 Hz) keeps hardware invalidation reliable with direct
/// fallback `6 -> disabled`.
pub const NVENC_RFI_AV1_MAX_REF_FRAMES: u32 = 6;
/// Conservative fallback DPB depth tried before disabling RFI if a GPU or
/// driver rejects the default 12-frame H.264/HEVC DPB allocation.
pub const NVENC_RFI_FALLBACK_MAX_REF_FRAMES: u32 = 6;
/// Number of recent encoded `(seq, nvenc_timestamp)` entries tracked by `RfiTracker`.
pub const NVENC_RFI_HISTORY_CAPACITY: usize = 24;

pub const fn nvenc_api_version(major: u32, minor: u32) -> u32 {
    major | (minor << 24)
}

pub const fn nvenc_struct_version(api_version: u32, struct_ver: u32) -> u32 {
    api_version | (struct_ver << 16) | (0x7 << 28)
}

/// Decodes the packed version returned by `NvEncodeAPIGetMaxSupportedVersion`
/// (`(major << 4) | minor`).
pub const fn decode_max_supported_version(packed: u32) -> (u32, u32) {
    (packed >> 4, packed & 0x0f)
}

/// Negotiated NVENC API struct version tokens matching the runtime driver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NvencApiVersions {
    pub major: u32,
    pub minor: u32,
    pub api_version: u32,
    pub function_list_ver: u32,
    pub open_session_ex_ver: u32,
    pub caps_param_ver: u32,
    pub preset_config_ver: u32,
    pub config_ver: u32,
    pub rc_params_ver: u32,
    pub init_params_ver: u32,
    pub reconfigure_params_ver: u32,
    pub register_resource_ver: u32,
    pub map_input_resource_ver: u32,
    pub create_bitstream_ver: u32,
    pub lock_bitstream_ver: u32,
    pub pic_params_ver: u32,
    pub event_params_ver: u32,
}

impl NvencApiVersions {
    /// Negotiates the highest ABI-matched NVENC API version supported by the
    /// installed NVIDIA driver. Supports 12.1 (R531.61+ through Blackwell R570+)
    /// and 12.0 (R522.25+).
    pub const fn negotiate(max_supported_packed: u32) -> Option<Self> {
        let (driver_major, driver_minor) = decode_max_supported_version(max_supported_packed);
        if driver_major > 12 || (driver_major == 12 && driver_minor >= 1) {
            Some(Self::v12_1())
        } else if driver_major == 12 {
            Some(Self::v12_0())
        } else {
            None
        }
    }

    pub const fn v12_1() -> Self {
        let v = nvenc_api_version(12, 1);
        Self {
            major: 12,
            minor: 1,
            api_version: v,
            function_list_ver: nvenc_struct_version(v, 2),
            open_session_ex_ver: nvenc_struct_version(v, 1),
            caps_param_ver: nvenc_struct_version(v, 1),
            preset_config_ver: nvenc_struct_version(v, 4) | (1 << 31),
            config_ver: nvenc_struct_version(v, 8) | (1 << 31),
            rc_params_ver: nvenc_struct_version(v, 1),
            init_params_ver: nvenc_struct_version(v, 6) | (1 << 31),
            reconfigure_params_ver: nvenc_struct_version(v, 1) | (1 << 31),
            register_resource_ver: nvenc_struct_version(v, 4),
            map_input_resource_ver: nvenc_struct_version(v, 4),
            create_bitstream_ver: nvenc_struct_version(v, 1),
            lock_bitstream_ver: nvenc_struct_version(v, 1) | (1 << 31),
            pic_params_ver: nvenc_struct_version(v, 6) | (1 << 31),
            event_params_ver: nvenc_struct_version(v, 1),
        }
    }

    pub const fn v12_0() -> Self {
        let v = nvenc_api_version(12, 0);
        Self {
            major: 12,
            minor: 0,
            api_version: v,
            function_list_ver: nvenc_struct_version(v, 2),
            open_session_ex_ver: nvenc_struct_version(v, 1),
            caps_param_ver: nvenc_struct_version(v, 1),
            preset_config_ver: nvenc_struct_version(v, 4) | (1 << 31),
            config_ver: nvenc_struct_version(v, 8) | (1 << 31),
            rc_params_ver: nvenc_struct_version(v, 1),
            init_params_ver: nvenc_struct_version(v, 5) | (1 << 31),
            reconfigure_params_ver: nvenc_struct_version(v, 1) | (1 << 31),
            register_resource_ver: nvenc_struct_version(v, 4),
            map_input_resource_ver: nvenc_struct_version(v, 4),
            create_bitstream_ver: nvenc_struct_version(v, 1),
            lock_bitstream_ver: nvenc_struct_version(v, 2),
            pic_params_ver: nvenc_struct_version(v, 6) | (1 << 31),
            event_params_ver: nvenc_struct_version(v, 1),
        }
    }
}

// ---------------------------------------------------------------------------
// Encoder Selection & Rate-Control Helpers
// ---------------------------------------------------------------------------

/// Per-frame encoded output telemetry captured from `NV_ENC_LOCK_BITSTREAM`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NvencFrameInfo {
    pub bytes: usize,
    pub pic_type: u32,
    pub avg_qp: u32,
    pub intra_mb: u32,
    pub inter_mb: u32,
    pub seq: u64,
    pub nvenc_timestamp: u64,
    pub rfi_recovery: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WinEncoderPreference {
    Auto,
    Nvenc,
    Amf,
    Qsv,
    Mft,
}

pub fn parse_encoder_preference(value: Option<&str>) -> WinEncoderPreference {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("mft") => WinEncoderPreference::Mft,
        Some(v) if v.eq_ignore_ascii_case("nvenc") => WinEncoderPreference::Nvenc,
        Some(v) if v.eq_ignore_ascii_case("amf") => WinEncoderPreference::Amf,
        Some(v) if v.eq_ignore_ascii_case("qsv") => WinEncoderPreference::Qsv,
        _ => WinEncoderPreference::Auto,
    }
}

pub fn env_encoder_preference() -> WinEncoderPreference {
    let val = std::env::var("REMOTERS_WIN_ENCODER").ok();
    parse_encoder_preference(val.as_deref())
}

/// PCI vendor IDs used for automatic Windows GPU encoder routing.
pub const PCI_VENDOR_NVIDIA: u32 = 0x10DE;
pub const PCI_VENDOR_AMD: u32 = 0x1002;
pub const PCI_VENDOR_INTEL: u32 = 0x8086;

/// Primary direct hardware encoder tried before Media Foundation MFT fallback
/// when `REMOTERS_WIN_ENCODER=auto`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutoVendorBackend {
    Nvenc,
    Amf,
    Qsv,
    Mft,
}

pub const fn select_auto_backend(vendor_id: Option<u32>) -> AutoVendorBackend {
    match vendor_id {
        Some(PCI_VENDOR_NVIDIA) => AutoVendorBackend::Nvenc,
        Some(PCI_VENDOR_AMD) => AutoVendorBackend::Amf,
        Some(PCI_VENDOR_INTEL) => AutoVendorBackend::Qsv,
        _ => AutoVendorBackend::Mft,
    }
}

pub fn parse_nvenc_intra_refresh(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
            || v.eq_ignore_ascii_case("on")
    })
}

pub fn env_nvenc_intra_refresh() -> bool {
    let val = std::env::var("REMOTERS_NVENC_INTRA_REFRESH").ok();
    parse_nvenc_intra_refresh(val.as_deref())
}

pub fn parse_nvenc_async(value: Option<&str>) -> bool {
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

pub fn env_nvenc_async() -> bool {
    let val = std::env::var("REMOTERS_NVENC_ASYNC").ok();
    parse_nvenc_async(val.as_deref())
}

pub fn parse_nvenc_rfi(value: Option<&str>) -> bool {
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

pub fn env_nvenc_rfi() -> bool {
    let val = std::env::var("REMOTERS_NVENC_RFI").ok();
    parse_nvenc_rfi(val.as_deref())
}

pub fn parse_nvenc_preset(value: Option<&str>) -> (&'static str, NvGuid) {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("p2") => ("p2", NV_ENC_PRESET_P2_GUID),
        Some(v) if v.eq_ignore_ascii_case("p4") => ("p4", NV_ENC_PRESET_P4_GUID),
        _ => ("p1", NV_ENC_PRESET_P1_GUID),
    }
}

pub fn env_nvenc_preset() -> (&'static str, NvGuid) {
    let val = std::env::var("REMOTERS_NVENC_PRESET").ok();
    parse_nvenc_preset(val.as_deref())
}

pub fn parse_nvenc_rc_mode(value: Option<&str>) -> (&'static str, u32) {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("cbr") => ("cbr", NV_ENC_PARAMS_RC_CBR),
        _ => ("vbr", NV_ENC_PARAMS_RC_VBR),
    }
}

pub fn env_nvenc_rc_mode() -> (&'static str, u32) {
    let val = std::env::var("REMOTERS_NVENC_RC").ok();
    parse_nvenc_rc_mode(val.as_deref())
}

/// Pixel throughput threshold (400 MP/s — e.g. 2560×1440@120Hz = 442 MP/s,
/// 3024×1900@120Hz = 689 MP/s, 4K@60Hz = 498 MP/s) above which two-pass quarter-res
/// NVENC frequently exceeds the 8.33 ms 120Hz frame budget and defaults to single-pass.
pub const NVENC_SINGLE_PASS_PIXEL_RATE_THRESHOLD: u64 = 400_000_000;

pub fn parse_nvenc_multipass(value: Option<&str>) -> (&'static str, u32) {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("disabled") => {
            ("off", NV_ENC_MULTI_PASS_DISABLED)
        }
        Some(v) if v.eq_ignore_ascii_case("full") => ("full", NV_ENC_TWO_PASS_FULL_RESOLUTION),
        _ => ("quarter", NV_ENC_TWO_PASS_QUARTER_RESOLUTION),
    }
}

pub fn env_nvenc_multipass() -> (&'static str, u32) {
    let val = std::env::var("REMOTERS_NVENC_MULTIPASS").ok();
    parse_nvenc_multipass(val.as_deref())
}

/// Selects NVENC multipass mode for a given stream geometry and target FPS.
/// Respects explicit `REMOTERS_NVENC_MULTIPASS` overrides; otherwise uses single-pass
/// (`off`) at high pixel throughput (>= 400 MP/s) so NVENC stays comfortably under the
/// 8.33 ms 120Hz budget.
pub fn select_nvenc_multipass(
    env_override: Option<&str>,
    width: u32,
    height: u32,
    fps: u32,
) -> (&'static str, u32) {
    if let Some(override_val) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_nvenc_multipass(Some(override_val));
    }
    let pixel_rate = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(u64::from(fps.max(1)));
    if pixel_rate >= NVENC_SINGLE_PASS_PIXEL_RATE_THRESHOLD {
        ("off", NV_ENC_MULTI_PASS_DISABLED)
    } else {
        ("quarter", NV_ENC_TWO_PASS_QUARTER_RESOLUTION)
    }
}

pub fn env_nvenc_multipass_for_stream(width: u32, height: u32, fps: u32) -> (&'static str, u32) {
    let val = std::env::var("REMOTERS_NVENC_MULTIPASS").ok();
    select_nvenc_multipass(val.as_deref(), width, height, fps)
}

pub fn parse_nvenc_vbv_kb(value: Option<&str>) -> Option<u32> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .and_then(|v| v.parse::<u32>().ok())
        .map(|kb| kb.clamp(64, 1024))
}

pub fn env_nvenc_vbv_kb() -> Option<u32> {
    let val = std::env::var("REMOTERS_NVENC_VBV_KB").ok();
    parse_nvenc_vbv_kb(val.as_deref())
}

/// Multi-frame VBV buffer in bits: `max(bitrate / 12, 5 * frame_bits)` clamped to
/// `64 KiB..=512 KiB` (`524_288..=4_194_304` bits).
///
/// Gives NVENC ~5–7 frames of burst headroom for sudden popups, scene cuts, and IDR
/// frames without starving macroblocks, while staying well within the 4-block FEC
/// datagram envelope (~750 KiB).
pub fn nvenc_vbv_buffer_bits(bitrate: u32, fps: u32) -> u32 {
    let fps = u64::from(fps.max(1));
    let br = u64::from(bitrate);
    let frame_bits = br / fps;
    let target = (br / 12).max(frame_bits.saturating_mul(5));
    let min_vbv = 64 * 1024 * 8u64;
    let max_vbv = 512 * 1024 * 8u64;
    target.clamp(min_vbv, max_vbv) as u32
}

pub fn nvenc_effective_vbv_bits(bitrate: u32, fps: u32, override_kb: Option<u32>) -> u32 {
    match override_kb {
        Some(kb) => kb.clamp(64, 1024).saturating_mul(1024 * 8),
        None => nvenc_vbv_buffer_bits(bitrate, fps),
    }
}

/// Peak bitrate ceiling for NVENC rate control: 1.5x average bitrate (capped at
/// 150 Mbps) in VBR mode so transient popups and motion spikes keep crisp edges,
/// or 1.0x in strict CBR mode.
pub fn nvenc_max_bitrate(bitrate: u32, rc_mode: u32) -> u32 {
    if rc_mode == NV_ENC_PARAMS_RC_VBR {
        (u64::from(bitrate).saturating_mul(3) / 2).min(150_000_000) as u32
    } else {
        bitrate
    }
}

/// Computes periodic intra-refresh `(period_frames, count_frames)` for the
/// given frame rate, ensuring `0 < count < period`.
///
/// Targets a ~3-second refresh cycle (`period = 3 * fps`, floor 60) with a
/// smooth ~1/3-second rolling intra wave (`count = fps / 3`, clamped `10..=60`,
/// squarely in the `fps / 4 ..= fps / 2` low-latency band) so recovery heals
/// corruption quickly without bitrate spikes.
pub fn nvenc_intra_refresh_params(fps: u32) -> (u32, u32) {
    let fps = fps.max(1);
    let period = fps.saturating_mul(3).max(60);
    let count = (fps / 3).clamp(10, 60).min(period.saturating_sub(1));
    (period, count)
}

/// Resolved periodic intra-refresh configuration applied to H.264/HEVC/AV1
/// NVENC codec configs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NvencIntraRefreshConfig {
    pub enabled: bool,
    pub single_slice: bool,
    pub period: u32,
    pub count: u32,
}

impl NvencIntraRefreshConfig {
    pub fn resolve(
        requested: bool,
        caps_intra_refresh: bool,
        caps_single_slice_ir: bool,
        fps: u32,
    ) -> Self {
        if !(requested && caps_intra_refresh) {
            return Self::default();
        }
        let (period, count) = nvenc_intra_refresh_params(fps);
        Self {
            enabled: true,
            single_slice: caps_single_slice_ir,
            period,
            count,
        }
    }
}

pub fn apply_h264_intra_refresh(h264: &mut NV_ENC_CONFIG_H264, cfg: NvencIntraRefreshConfig) {
    h264.flags &= !(H264_FLAG_ENABLE_INTRA_REFRESH | H264_FLAG_SINGLE_SLICE_IR);
    if cfg.enabled {
        h264.flags |= H264_FLAG_ENABLE_INTRA_REFRESH;
        if cfg.single_slice {
            h264.flags |= H264_FLAG_SINGLE_SLICE_IR;
        }
        h264.intraRefreshPeriod = cfg.period;
        h264.intraRefreshCnt = cfg.count;
    } else {
        h264.intraRefreshPeriod = 0;
        h264.intraRefreshCnt = 0;
    }
}

pub fn apply_hevc_intra_refresh(hevc: &mut NV_ENC_CONFIG_HEVC, cfg: NvencIntraRefreshConfig) {
    hevc.flags &= !(HEVC_FLAG_ENABLE_INTRA_REFRESH | HEVC_FLAG_SINGLE_SLICE_IR);
    if cfg.enabled {
        hevc.flags |= HEVC_FLAG_ENABLE_INTRA_REFRESH;
        if cfg.single_slice {
            hevc.flags |= HEVC_FLAG_SINGLE_SLICE_IR;
        }
        hevc.intraRefreshPeriod = cfg.period;
        hevc.intraRefreshCnt = cfg.count;
    } else {
        hevc.intraRefreshPeriod = 0;
        hevc.intraRefreshCnt = 0;
    }
}

pub fn apply_av1_intra_refresh(av1: &mut NV_ENC_CONFIG_AV1, cfg: NvencIntraRefreshConfig) {
    av1.flags &= !AV1_FLAG_ENABLE_INTRA_REFRESH;
    if cfg.enabled {
        av1.flags |= AV1_FLAG_ENABLE_INTRA_REFRESH;
        av1.intraRefreshPeriod = cfg.period;
        av1.intraRefreshCnt = cfg.count;
    } else {
        av1.intraRefreshPeriod = 0;
        av1.intraRefreshCnt = 0;
    }
}

/// Resolved Reference Frame Invalidation (RFI) DPB configuration applied to
/// H.264 / HEVC / AV1 NVENC codec configs.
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

    /// Resolves RFI DPB depth for a specific NVENC codec GUID, capping AV1 at
    /// `NVENC_RFI_AV1_MAX_REF_FRAMES` (6) so both the NVENC codec struct and
    /// `RfiTracker` agree on the exact DPB capacity.
    pub fn resolve_for_codec(
        requested: bool,
        caps_rfi: bool,
        codec_guid: NvGuid,
        max_ref_frames: u32,
    ) -> Self {
        let codec_cap = if codec_guid == NV_ENC_CODEC_AV1_GUID {
            NVENC_RFI_AV1_MAX_REF_FRAMES
        } else {
            16
        };
        Self::resolve(requested, caps_rfi, max_ref_frames.min(codec_cap))
    }

    /// Returns the next more conservative RFI configuration to retry when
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

/// Single candidate parameter tuple tried during `nvEncInitializeEncoder`
/// negotiation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NvencInitAttempt {
    pub rc_name: &'static str,
    pub rc_mode: u32,
    pub multipass_name: &'static str,
    pub multipass: u32,
    pub tuning_info: u32,
    pub rfi: NvencRfiConfig,
}

/// Builds the ordered `nvEncInitializeEncoder` fallback schedule:
/// 1. Keep RFI enabled while stepping DPB depth down (`12 -> 6` for H.264/HEVC;
///    AV1 starts at `6` and falls back directly to disabled) before downgrading
///    multipass or VBR->CBR.
/// 2. Only if every RFI-enabled configuration is rejected, retry with RFI
///    disabled starting from the preferred RC/multipass profile.
pub fn nvenc_init_fallback_plan(
    initial_rc_name: &'static str,
    initial_rc_mode: u32,
    initial_multipass_name: &'static str,
    initial_multipass: u32,
    initial_rfi: NvencRfiConfig,
) -> Vec<NvencInitAttempt> {
    let initial_tuning = if initial_rc_mode == NV_ENC_PARAMS_RC_VBR {
        NV_ENC_TUNING_INFO_LOW_LATENCY
    } else {
        NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY
    };

    let mut profiles = Vec::with_capacity(3);
    profiles.push((
        initial_rc_name,
        initial_rc_mode,
        initial_multipass_name,
        initial_multipass,
        initial_tuning,
    ));
    if initial_multipass != NV_ENC_MULTI_PASS_DISABLED {
        profiles.push((
            initial_rc_name,
            initial_rc_mode,
            "off",
            NV_ENC_MULTI_PASS_DISABLED,
            initial_tuning,
        ));
    }
    if initial_rc_mode == NV_ENC_PARAMS_RC_VBR {
        profiles.push((
            "cbr",
            NV_ENC_PARAMS_RC_CBR,
            "off",
            NV_ENC_MULTI_PASS_DISABLED,
            NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
        ));
    }

    let mut rfi_enabled_steps = Vec::with_capacity(2);
    if initial_rfi.enabled {
        rfi_enabled_steps.push(initial_rfi);
        if let Some(step_down) = initial_rfi.fallback()
            && step_down.enabled
        {
            rfi_enabled_steps.push(step_down);
        }
    }

    let mut plan = Vec::with_capacity(profiles.len() * (rfi_enabled_steps.len() + 1));
    for &(rc_name, rc_mode, multipass_name, multipass, tuning_info) in &profiles {
        for &rfi in &rfi_enabled_steps {
            plan.push(NvencInitAttempt {
                rc_name,
                rc_mode,
                multipass_name,
                multipass,
                tuning_info,
                rfi,
            });
        }
    }
    let rfi_disabled = NvencRfiConfig::default();
    for &(rc_name, rc_mode, multipass_name, multipass, tuning_info) in &profiles {
        plan.push(NvencInitAttempt {
            rc_name,
            rc_mode,
            multipass_name,
            multipass,
            tuning_info,
            rfi: rfi_disabled,
        });
    }
    plan
}

pub fn apply_h264_rfi(h264: &mut NV_ENC_CONFIG_H264, cfg: NvencRfiConfig) {
    h264.maxNumRefFrames = if cfg.enabled {
        cfg.max_ref_frames.clamp(2, 16)
    } else {
        0
    };
}

pub fn apply_hevc_rfi(hevc: &mut NV_ENC_CONFIG_HEVC, cfg: NvencRfiConfig) {
    hevc.maxNumRefFramesInDPB = if cfg.enabled {
        cfg.max_ref_frames.clamp(2, 16)
    } else {
        0
    };
}

pub fn apply_av1_rfi(av1: &mut NV_ENC_CONFIG_AV1, cfg: NvencRfiConfig) {
    // Ada Lovelace NVENC AV1 RFI is capped at NVENC_RFI_AV1_MAX_REF_FRAMES (6).
    av1.maxNumRefFramesInDPB = if cfg.enabled {
        cfg.max_ref_frames.clamp(2, NVENC_RFI_AV1_MAX_REF_FRAMES)
    } else {
        0
    };
}

/// Outcome of attempting NVENC Reference Frame Invalidation for a viewer loss
/// report (`last_good_seq`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RfiOutcome {
    /// Reference frames after `last_good_seq` were invalidated in NVENC's DPB;
    /// the next encoded P-frame will recover cleanly without an IDR spike.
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

/// Pure, unit-testable DPB reference-frame history tracker mapping the last
/// `NVENC_RFI_HISTORY_CAPACITY` (24) encoded frames to their exact NVENC
/// `inputTimeStamp` values.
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
    /// DPB when the next frame is encoded (reserves 1 DPB slot for the current
    /// picture being encoded in HEVC/AV1).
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

    /// Records an emitted frame `(seq, nvenc_timestamp)`. An IDR flushes all
    /// prior DPB history because neither encoder nor decoder retains pre-IDR
    /// reference pictures.
    pub fn record_frame(&mut self, seq: u64, nvenc_timestamp: u64, is_idr: bool) {
        self.push_entry(Some(seq), nvenc_timestamp, is_idr);
    }

    /// Records a frame that NVENC encoded into its DPB but whose bitstream was
    /// discarded locally (e.g. during async drain/discard). It still occupies a
    /// DPB slot and must be invalidated if an earlier `last_good_seq` is
    /// requested.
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

    /// Validates that `last_good_seq` is still valid inside NVENC's DPB window
    /// and invokes `invalidate_ts(nvenc_timestamp)` in chronological order for
    /// every non-invalidated frame encoded after `last_good_seq`.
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

/// Maps a WinSDK `DXGI_FORMAT` numeric discriminant to the matching zero-copy
/// `NV_ENC_BUFFER_FORMAT` value.
pub const fn dxgi_format_to_nvenc_buffer_format(dxgi_format: i32) -> Option<u32> {
    match dxgi_format {
        // DXGI_FORMAT_NV12
        103 => Some(NV_ENC_BUFFER_FORMAT_NV12),
        // DXGI_FORMAT_P010
        104 => Some(NV_ENC_BUFFER_FORMAT_YUV420_10BIT),
        // DXGI_FORMAT_B8G8R8A8_UNORM
        87 => Some(NV_ENC_BUFFER_FORMAT_ARGB),
        // DXGI_FORMAT_R10G10B10A2_UNORM
        24 => Some(NV_ENC_BUFFER_FORMAT_ABGR10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// NVENC C ABI Types, GUIDs & Constants (exact match to nvEncodeAPI.h 12.1)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NvGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

// Codec GUIDs
pub const NV_ENC_CODEC_H264_GUID: NvGuid = NvGuid {
    data1: 0x6bc8_2762,
    data2: 0x4e63,
    data3: 0x4ca4,
    data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf],
};
pub const NV_ENC_CODEC_HEVC_GUID: NvGuid = NvGuid {
    data1: 0x790c_dc88,
    data2: 0x4522,
    data3: 0x4d7b,
    data4: [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
};
pub const NV_ENC_CODEC_AV1_GUID: NvGuid = NvGuid {
    data1: 0x0a35_2289,
    data2: 0x0aa7,
    data3: 0x4759,
    data4: [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54],
};

// Profile GUIDs
pub const NV_ENC_CODEC_PROFILE_AUTOSELECT_GUID: NvGuid = NvGuid {
    data1: 0xbfd6_f8e7,
    data2: 0x233c,
    data3: 0x4341,
    data4: [0x8b, 0x3e, 0x48, 0x18, 0x52, 0x38, 0x03, 0xf4],
};
pub const NV_ENC_H264_PROFILE_HIGH_GUID: NvGuid = NvGuid {
    data1: 0xe7cb_c309,
    data2: 0x4f7a,
    data3: 0x4b89,
    data4: [0xaf, 0x2a, 0xd5, 0x37, 0xc9, 0x2b, 0xe3, 0x10],
};
pub const NV_ENC_HEVC_PROFILE_MAIN_GUID: NvGuid = NvGuid {
    data1: 0xb514_c39a,
    data2: 0xb55b,
    data3: 0x40fa,
    data4: [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
};
pub const NV_ENC_HEVC_PROFILE_MAIN10_GUID: NvGuid = NvGuid {
    data1: 0xfa4d_2b6c,
    data2: 0x3a5b,
    data3: 0x411a,
    data4: [0x80, 0x18, 0x0a, 0x3f, 0x5e, 0x3c, 0x9b, 0xe5],
};
pub const NV_ENC_AV1_PROFILE_MAIN_GUID: NvGuid = NvGuid {
    data1: 0x5f2a_39f5,
    data2: 0xf14e,
    data3: 0x4f95,
    data4: [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97],
};

// Preset GUIDs (P1 = fastest ultra-low-latency through P4 = medium)
pub const NV_ENC_PRESET_P1_GUID: NvGuid = NvGuid {
    data1: 0xfc0a_8d3e,
    data2: 0x45f8,
    data3: 0x4cf8,
    data4: [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
};
pub const NV_ENC_PRESET_P2_GUID: NvGuid = NvGuid {
    data1: 0xf581_cfb8,
    data2: 0x88d6,
    data3: 0x4381,
    data4: [0x93, 0xf0, 0xdf, 0x13, 0xf9, 0xc2, 0x7d, 0xab],
};
pub const NV_ENC_PRESET_P4_GUID: NvGuid = NvGuid {
    data1: 0x90a7_b826,
    data2: 0xdf06,
    data3: 0x4862,
    data4: [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81],
};

// NVENCSTATUS values
pub type NvencStatus = u32;
pub const NV_ENC_SUCCESS: NvencStatus = 0;
pub const NV_ENC_ERR_NEED_MORE_INPUT: NvencStatus = 17;

// NV_ENC_DEVICE_TYPE
pub const NV_ENC_DEVICE_TYPE_DIRECTX: u32 = 0;

// NV_ENC_INPUT_RESOURCE_TYPE
pub const NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX: u32 = 0;

// NV_ENC_BUFFER_USAGE
pub const NV_ENC_INPUT_IMAGE: u32 = 0;

// NV_ENC_BUFFER_FORMAT
pub const NV_ENC_BUFFER_FORMAT_UNDEFINED: u32 = 0x0000_0000;
pub const NV_ENC_BUFFER_FORMAT_NV12: u32 = 0x0000_0001;
pub const NV_ENC_BUFFER_FORMAT_YUV420_10BIT: u32 = 0x0001_0000;
pub const NV_ENC_BUFFER_FORMAT_ARGB: u32 = 0x0100_0000;
pub const NV_ENC_BUFFER_FORMAT_ABGR10: u32 = 0x2000_0000;

// NV_ENC_TUNING_INFO
pub const NV_ENC_TUNING_INFO_LOW_LATENCY: u32 = 2;
pub const NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY: u32 = 3;

// NV_ENC_PARAMS_RC_MODE
pub const NV_ENC_PARAMS_RC_VBR: u32 = 1;
pub const NV_ENC_PARAMS_RC_CBR: u32 = 2;

// NV_ENC_MULTI_PASS
pub const NV_ENC_MULTI_PASS_DISABLED: u32 = 0;
pub const NV_ENC_TWO_PASS_QUARTER_RESOLUTION: u32 = 1;
pub const NV_ENC_TWO_PASS_FULL_RESOLUTION: u32 = 2;

// NV_ENC_PARAMS_FRAME_FIELD_MODE
pub const NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME: u32 = 1;

// NV_ENC_PIC_STRUCT
pub const NV_ENC_PIC_STRUCT_FRAME: u32 = 1;

// NV_ENC_PIC_TYPE
pub const NV_ENC_PIC_TYPE_P: u32 = 0;
pub const NV_ENC_PIC_TYPE_IDR: u32 = 3;
pub const NV_ENC_PIC_TYPE_UNKNOWN: u32 = 0xff;

// NV_ENC_PIC_FLAGS
pub const NV_ENC_PIC_FLAG_FORCEIDR: u32 = 0x2;
pub const NV_ENC_PIC_FLAG_OUTPUT_SPSPPS: u32 = 0x4;

// NV_ENC_CAPS (verified against Video Codec SDK 12.0 / 12.1 `nvEncodeAPI.h`:
// note that 22 is `NV_ENC_CAPS_SUPPORT_DYN_RCMODE_CHANGE`, whereas
// `NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION` is 28).
pub const NV_ENC_CAPS_NUM_MAX_BFRAMES: u32 = 0;
pub const NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE: u32 = 20;
pub const NV_ENC_CAPS_SUPPORT_INTRA_REFRESH: u32 = 25;
pub const NV_ENC_CAPS_SUPPORT_CUSTOM_VBV_BUF_SIZE: u32 = 26;
pub const NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION: u32 = 28;
pub const NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT: u32 = 30;
pub const NV_ENC_CAPS_SUPPORT_10BIT_ENCODE: u32 = 39;
pub const NV_ENC_CAPS_SUPPORT_MULTIPLE_REF_FRAMES: u32 = 47;
pub const NV_ENC_CAPS_SINGLE_SLICE_INTRA_REFRESH: u32 = 50;

// NV_ENC_LOCK_BITSTREAM flags
pub const NV_ENC_LOCK_BITSTREAM_DO_NOT_WAIT: u32 = 1 << 0;

// VUI colorimetry values (ISO/IEC 23091-4 / ITU-T H.273)
pub const NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED: u32 = 5;
pub const NV_ENC_VUI_COLOR_PRIMARIES_BT709: u32 = 1;
pub const NV_ENC_VUI_COLOR_PRIMARIES_BT2020: u32 = 9;
pub const NV_ENC_VUI_TRANSFER_BT709: u32 = 1;
pub const NV_ENC_VUI_TRANSFER_SRGB: u32 = 13;
pub const NV_ENC_VUI_TRANSFER_SMPTE2084: u32 = 16;
pub const NV_ENC_VUI_MATRIX_BT709: u32 = 1;
pub const NV_ENC_VUI_MATRIX_BT2020_NCL: u32 = 9;

// Bitfield masks (verified against nvEncodeAPI.h 12.1)
pub const RC_FLAG_ENABLE_LOOKAHEAD: u32 = 1 << 5;
pub const RC_FLAG_ZERO_REORDER_DELAY: u32 = 1 << 9;

pub const H264_FLAG_ENABLE_INTRA_REFRESH: u32 = 1 << 10;
pub const H264_FLAG_REPEAT_SPSPPS: u32 = 1 << 12;
pub const H264_FLAG_ENABLE_FILLER: u32 = 1 << 17;
pub const H264_FLAG_SINGLE_SLICE_IR: u32 = 1 << 20;

pub const HEVC_FLAG_REPEAT_SPSPPS: u32 = 1 << 7;
pub const HEVC_FLAG_ENABLE_INTRA_REFRESH: u32 = 1 << 8;
pub const HEVC_FLAG_CHROMA_MASK: u32 = 0x3 << 9;
pub const HEVC_FLAG_CHROMA_420: u32 = 1 << 9;
pub const HEVC_FLAG_BIT_DEPTH_MASK: u32 = 0x7 << 11;
pub const HEVC_FLAG_ENABLE_FILLER: u32 = 1 << 14;
pub const HEVC_FLAG_SINGLE_SLICE_IR: u32 = 1 << 17;

pub const AV1_FLAG_OUTPUT_ANNEXB: u32 = 1 << 0;
pub const AV1_FLAG_DISABLE_SEQ_HDR: u32 = 1 << 4;
pub const AV1_FLAG_REPEAT_SEQ_HDR: u32 = 1 << 5;
pub const AV1_FLAG_ENABLE_INTRA_REFRESH: u32 = 1 << 6;
pub const AV1_FLAG_CHROMA_MASK: u32 = 0x3 << 7;
pub const AV1_FLAG_CHROMA_420: u32 = 1 << 7;
pub const AV1_FLAG_ENABLE_PADDING: u32 = 1 << 9;
pub const AV1_FLAG_INPUT_BIT_DEPTH_MASK: u32 = 0x7 << 12;
pub const AV1_FLAG_OUTPUT_BIT_DEPTH_MASK: u32 = 0x7 << 15;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
    pub version: u32,
    pub deviceType: u32,
    pub device: *mut c_void,
    pub reserved: *mut c_void,
    pub apiVersion: u32,
    pub reserved1: [u32; 253],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CAPS_PARAM {
    pub version: u32,
    pub capsToQuery: u32,
    pub reserved: [u32; 62],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NV_ENC_QP {
    pub qpInterP: u32,
    pub qpInterB: u32,
    pub qpIntra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_RC_PARAMS {
    pub version: u32,
    pub rateControlMode: u32,
    pub constQP: NV_ENC_QP,
    pub averageBitRate: u32,
    pub maxBitRate: u32,
    pub vbvBufferSize: u32,
    pub vbvInitialDelay: u32,
    pub flags: u32,
    pub minQP: NV_ENC_QP,
    pub maxQP: NV_ENC_QP,
    pub initialRCQP: NV_ENC_QP,
    pub temporallayerIdxMask: u32,
    pub temporalLayerQP: [u8; 8],
    pub targetQuality: u8,
    pub targetQualityLSB: u8,
    pub lookaheadDepth: u16,
    pub lowDelayKeyFrameScale: u8,
    pub yDcQPIndexOffset: i8,
    pub uDcQPIndexOffset: i8,
    pub vDcQPIndexOffset: i8,
    pub qpMapMode: u32,
    pub multiPass: u32,
    pub alphaLayerBitrateRatio: u32,
    pub cbQPIndexOffset: i8,
    pub crQPIndexOffset: i8,
    pub reserved2: u16,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NV_ENC_CONFIG_VUI_PARAMETERS {
    pub overscanInfoPresentFlag: u32,
    pub overscanInfo: u32,
    pub videoSignalTypePresentFlag: u32,
    pub videoFormat: u32,
    pub videoFullRangeFlag: u32,
    pub colourDescriptionPresentFlag: u32,
    pub colourPrimaries: u32,
    pub transferCharacteristics: u32,
    pub colourMatrix: u32,
    pub chromaSampleLocationFlag: u32,
    pub chromaSampleLocationTop: u32,
    pub chromaSampleLocationBot: u32,
    pub bitstreamRestrictionFlag: u32,
    pub timingInfoPresentFlag: u32,
    pub numUnitInTicks: u32,
    pub timeScale: u32,
    pub reserved: [u32; 12],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG_H264 {
    pub flags: u32,
    pub level: u32,
    pub idrPeriod: u32,
    pub separateColourPlaneFlag: u32,
    pub disableDeblockingFilterIDC: u32,
    pub numTemporalLayers: u32,
    pub spsId: u32,
    pub ppsId: u32,
    pub adaptiveTransformMode: u32,
    pub fmoMode: u32,
    pub bdirectMode: u32,
    pub entropyCodingMode: u32,
    pub stereoMode: u32,
    pub intraRefreshPeriod: u32,
    pub intraRefreshCnt: u32,
    pub maxNumRefFrames: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub h264VUIParameters: NV_ENC_CONFIG_VUI_PARAMETERS,
    pub ltrNumFrames: u32,
    pub ltrTrustMode: u32,
    pub chromaFormatIDC: u32,
    pub maxTemporalLayers: u32,
    pub useBFramesAsRef: u32,
    pub numRefL0: u32,
    pub numRefL1: u32,
    pub reserved1: [u32; 267],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG_HEVC {
    pub level: u32,
    pub tier: u32,
    pub minCUSize: u32,
    pub maxCUSize: u32,
    pub flags: u32,
    pub idrPeriod: u32,
    pub intraRefreshPeriod: u32,
    pub intraRefreshCnt: u32,
    pub maxNumRefFramesInDPB: u32,
    pub ltrNumFrames: u32,
    pub vpsId: u32,
    pub spsId: u32,
    pub ppsId: u32,
    pub sliceMode: u32,
    pub sliceModeData: u32,
    pub maxTemporalLayersMinus1: u32,
    pub hevcVUIParameters: NV_ENC_CONFIG_VUI_PARAMETERS,
    pub ltrTrustMode: u32,
    pub useBFramesAsRef: u32,
    pub numRefL0: u32,
    pub numRefL1: u32,
    pub reserved1: [u32; 214],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG_AV1 {
    pub level: u32,
    pub tier: u32,
    pub minPartSize: u32,
    pub maxPartSize: u32,
    pub flags: u32,
    pub idrPeriod: u32,
    pub intraRefreshPeriod: u32,
    pub intraRefreshCnt: u32,
    pub maxNumRefFramesInDPB: u32,
    pub numTileColumns: u32,
    pub numTileRows: u32,
    pub tileWidths: *mut u32,
    pub tileHeights: *mut u32,
    pub maxTemporalLayersMinus1: u32,
    pub colorPrimaries: u32,
    pub transferCharacteristics: u32,
    pub matrixCoefficients: u32,
    pub colorRange: u32,
    pub chromaSamplePosition: u32,
    pub useBFramesAsRef: u32,
    pub filmGrainParams: *mut c_void,
    pub numFwdRefs: u32,
    pub numBwdRefs: u32,
    pub reserved1: [u32; 235],
    pub reserved2: [*mut c_void; 62],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union NV_ENC_CODEC_CONFIG {
    pub h264Config: NV_ENC_CONFIG_H264,
    pub hevcConfig: NV_ENC_CONFIG_HEVC,
    pub av1Config: NV_ENC_CONFIG_AV1,
    pub reserved: [u32; 320],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CONFIG {
    pub version: u32,
    pub profileGUID: NvGuid,
    pub gopLength: u32,
    pub frameIntervalP: i32,
    pub monoChromeEncoding: u32,
    pub frameFieldMode: u32,
    pub mvPrecision: u32,
    pub rcParams: NV_ENC_RC_PARAMS,
    pub encodeCodecConfig: NV_ENC_CODEC_CONFIG,
    pub reserved: [u32; 278],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PRESET_CONFIG {
    pub version: u32,
    pub presetCfg: NV_ENC_CONFIG,
    pub reserved1: [u32; 255],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE {
    pub bitfields: u32,
    pub reserved1: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_INITIALIZE_PARAMS {
    pub version: u32,
    pub encodeGUID: NvGuid,
    pub presetGUID: NvGuid,
    pub encodeWidth: u32,
    pub encodeHeight: u32,
    pub darWidth: u32,
    pub darHeight: u32,
    pub frameRateNum: u32,
    pub frameRateDen: u32,
    pub enableEncodeAsync: u32,
    pub enablePTD: u32,
    pub flags: u32,
    pub privDataSize: u32,
    pub privData: *mut c_void,
    pub encodeConfig: *mut NV_ENC_CONFIG,
    pub maxEncodeWidth: u32,
    pub maxEncodeHeight: u32,
    pub maxMEHintCountsPerBlock: [NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE; 2],
    pub tuningInfo: u32,
    pub bufferFormat: u32,
    pub numStateBuffers: u32,
    pub outputStatsLevel: u32,
    pub reserved: [u32; 285],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_RECONFIGURE_PARAMS {
    pub version: u32,
    pub reInitEncodeParams: NV_ENC_INITIALIZE_PARAMS,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_REGISTER_RESOURCE {
    pub version: u32,
    pub resourceType: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub subResourceIndex: u32,
    pub resourceToRegister: *mut c_void,
    pub registeredResource: *mut c_void,
    pub bufferFormat: u32,
    pub bufferUsage: u32,
    pub pInputFencePoint: *mut c_void,
    pub chromaOffset: [u32; 2],
    pub reserved1: [u32; 245],
    pub reserved2: [*mut c_void; 61],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_MAP_INPUT_RESOURCE {
    pub version: u32,
    pub subResourceIndex: u32,
    pub inputResource: *mut c_void,
    pub registeredResource: *mut c_void,
    pub mappedResource: *mut c_void,
    pub mappedBufferFmt: u32,
    pub reserved1: [u32; 251],
    pub reserved2: [*mut c_void; 63],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CREATE_BITSTREAM_BUFFER {
    pub version: u32,
    pub size: u32,
    pub memoryHeap: u32,
    pub reserved: u32,
    pub bitstreamBuffer: *mut c_void,
    pub bitstreamBufferPtr: *mut c_void,
    pub reserved1: [u32; 58],
    pub reserved2: [*mut c_void; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_LOCK_BITSTREAM {
    pub version: u32,
    pub flags: u32,
    pub outputBitstream: *mut c_void,
    pub sliceOffsets: *mut u32,
    pub frameIdx: u32,
    pub hwEncodeStatus: u32,
    pub numSlices: u32,
    pub bitstreamSizeInBytes: u32,
    pub outputTimeStamp: u64,
    pub outputDuration: u64,
    pub bitstreamBufferPtr: *mut c_void,
    pub pictureType: u32,
    pub pictureStruct: u32,
    pub frameAvgQP: u32,
    pub frameSatd: u32,
    pub ltrFrameIdx: u32,
    pub ltrFrameBitmap: u32,
    pub temporalId: u32,
    pub intraMBCount: u32,
    pub interMBCount: u32,
    pub averageMVX: i32,
    pub averageMVY: i32,
    pub alphaLayerSizeInBytes: u32,
    pub outputStatsPtrSize: u32,
    pub outputStatsPtr: *mut c_void,
    pub frameIdxDisplay: u32,
    pub reserved1: [u32; 220],
    pub reserved2: [*mut c_void; 63],
    pub reservedInternal: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_CODEC_PIC_PARAMS_RAW {
    // 1552 bytes, 8-byte aligned — matches `union _NV_ENC_CODEC_PIC_PARAMS`.
    pub raw: [u64; 194],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_PIC_PARAMS {
    pub version: u32,
    pub inputWidth: u32,
    pub inputHeight: u32,
    pub inputPitch: u32,
    pub encodePicFlags: u32,
    pub frameIdx: u32,
    pub inputTimeStamp: u64,
    pub inputDuration: u64,
    pub inputBuffer: *mut c_void,
    pub outputBitstream: *mut c_void,
    pub completionEvent: *mut c_void,
    pub bufferFmt: u32,
    pub pictureStruct: u32,
    pub pictureType: u32,
    pub codecPicParams: NV_ENC_CODEC_PIC_PARAMS_RAW,
    pub meHintCountsPerBlock: [NVENC_EXTERNAL_ME_HINT_COUNTS_PER_BLOCKTYPE; 2],
    pub meExternalHints: *mut c_void,
    pub reserved1: [u32; 6],
    pub reserved2: [*mut c_void; 2],
    pub qpDeltaMap: *mut i8,
    pub qpDeltaMapSize: u32,
    pub reservedBitFields: u32,
    pub meHintRefPicDist: [u16; 2],
    pub alphaBuffer: *mut c_void,
    pub meExternalSbHints: *mut c_void,
    pub meSbHintsCount: u32,
    pub stateBufferIdx: u32,
    pub outputReconBuffer: *mut c_void,
    pub reserved3: [u32; 284],
    pub reserved4: [*mut c_void; 57],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENC_EVENT_PARAMS {
    pub version: u32,
    pub reserved: u32,
    pub completionEvent: *mut c_void,
    pub reserved1: [u32; 253],
    pub reserved2: [*mut c_void; 64],
}

// Function pointer typedefs matching NVENCAPI (__stdcall / extern "system")
pub type PNVENCOPENENCODESESSION =
    Option<unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> NvencStatus>;
pub type PNVENCGETENCODEGUIDCOUNT =
    Option<unsafe extern "system" fn(*mut c_void, *mut u32) -> NvencStatus>;
pub type PNVENCGETENCODEGUIDS =
    Option<unsafe extern "system" fn(*mut c_void, *mut NvGuid, u32, *mut u32) -> NvencStatus>;
pub type PNVENCGETINPUTFORMATCOUNT =
    Option<unsafe extern "system" fn(*mut c_void, NvGuid, *mut u32) -> NvencStatus>;
pub type PNVENCGETINPUTFORMATS =
    Option<unsafe extern "system" fn(*mut c_void, NvGuid, *mut u32, u32, *mut u32) -> NvencStatus>;
pub type PNVENCGETENCODECAPS = Option<
    unsafe extern "system" fn(*mut c_void, NvGuid, *mut NV_ENC_CAPS_PARAM, *mut i32) -> NvencStatus,
>;
pub type PNVENCGETENCODEPRESETCONFIGEX = Option<
    unsafe extern "system" fn(
        *mut c_void,
        NvGuid,
        NvGuid,
        u32,
        *mut NV_ENC_PRESET_CONFIG,
    ) -> NvencStatus,
>;
pub type PNVENCINITIALIZEENCODER =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_INITIALIZE_PARAMS) -> NvencStatus>;
pub type PNVENCCREATEBITSTREAMBUFFER = Option<
    unsafe extern "system" fn(*mut c_void, *mut NV_ENC_CREATE_BITSTREAM_BUFFER) -> NvencStatus,
>;
pub type PNVENCDESTROYBITSTREAMBUFFER =
    Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvencStatus>;
pub type PNVENCENCODEPICTURE =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_PIC_PARAMS) -> NvencStatus>;
pub type PNVENCLOCKBITSTREAM =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_LOCK_BITSTREAM) -> NvencStatus>;
pub type PNVENCUNLOCKBITSTREAM =
    Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvencStatus>;
pub type PNVENCREGISTERASYNCEVENT =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_EVENT_PARAMS) -> NvencStatus>;
pub type PNVENCUNREGISTERASYNCEVENT =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_EVENT_PARAMS) -> NvencStatus>;
pub type PNVENCMAPINPUTRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_MAP_INPUT_RESOURCE) -> NvencStatus>;
pub type PNVENCUNMAPINPUTRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvencStatus>;
pub type PNVENCDESTROYENCODER = Option<unsafe extern "system" fn(*mut c_void) -> NvencStatus>;
pub type PNVENCINVALIDATEREFFRAMES =
    Option<unsafe extern "system" fn(*mut c_void, u64) -> NvencStatus>;
pub type PNVENCOPENENCODESESSIONEX = Option<
    unsafe extern "system" fn(
        *mut NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
        *mut *mut c_void,
    ) -> NvencStatus,
>;
pub type PNVENCREGISTERRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_REGISTER_RESOURCE) -> NvencStatus>;
pub type PNVENCUNREGISTERRESOURCE =
    Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> NvencStatus>;
pub type PNVENCRECONFIGUREENCODER =
    Option<unsafe extern "system" fn(*mut c_void, *mut NV_ENC_RECONFIGURE_PARAMS) -> NvencStatus>;
pub type PNVENCGETLASTERROR = Option<unsafe extern "system" fn(*mut c_void) -> *const i8>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NV_ENCODE_API_FUNCTION_LIST {
    pub version: u32,
    pub reserved: u32,
    pub nvEncOpenEncodeSession: PNVENCOPENENCODESESSION,
    pub nvEncGetEncodeGUIDCount: PNVENCGETENCODEGUIDCOUNT,
    pub nvEncGetEncodeProfileGUIDCount: *mut c_void,
    pub nvEncGetEncodeProfileGUIDs: *mut c_void,
    pub nvEncGetEncodeGUIDs: PNVENCGETENCODEGUIDS,
    pub nvEncGetInputFormatCount: PNVENCGETINPUTFORMATCOUNT,
    pub nvEncGetInputFormats: PNVENCGETINPUTFORMATS,
    pub nvEncGetEncodeCaps: PNVENCGETENCODECAPS,
    pub nvEncGetEncodePresetCount: *mut c_void,
    pub nvEncGetEncodePresetGUIDs: *mut c_void,
    pub nvEncGetEncodePresetConfig: *mut c_void,
    pub nvEncInitializeEncoder: PNVENCINITIALIZEENCODER,
    pub nvEncCreateInputBuffer: *mut c_void,
    pub nvEncDestroyInputBuffer: *mut c_void,
    pub nvEncCreateBitstreamBuffer: PNVENCCREATEBITSTREAMBUFFER,
    pub nvEncDestroyBitstreamBuffer: PNVENCDESTROYBITSTREAMBUFFER,
    pub nvEncEncodePicture: PNVENCENCODEPICTURE,
    pub nvEncLockBitstream: PNVENCLOCKBITSTREAM,
    pub nvEncUnlockBitstream: PNVENCUNLOCKBITSTREAM,
    pub nvEncLockInputBuffer: *mut c_void,
    pub nvEncUnlockInputBuffer: *mut c_void,
    pub nvEncGetEncodeStats: *mut c_void,
    pub nvEncGetSequenceParams: *mut c_void,
    pub nvEncRegisterAsyncEvent: PNVENCREGISTERASYNCEVENT,
    pub nvEncUnregisterAsyncEvent: PNVENCUNREGISTERASYNCEVENT,
    pub nvEncMapInputResource: PNVENCMAPINPUTRESOURCE,
    pub nvEncUnmapInputResource: PNVENCUNMAPINPUTRESOURCE,
    pub nvEncDestroyEncoder: PNVENCDESTROYENCODER,
    pub nvEncInvalidateRefFrames: PNVENCINVALIDATEREFFRAMES,
    pub nvEncOpenEncodeSessionEx: PNVENCOPENENCODESESSIONEX,
    pub nvEncRegisterResource: PNVENCREGISTERRESOURCE,
    pub nvEncUnregisterResource: PNVENCUNREGISTERRESOURCE,
    pub nvEncReconfigureEncoder: PNVENCRECONFIGUREENCODER,
    pub reserved1: *mut c_void,
    pub nvEncCreateMVBuffer: *mut c_void,
    pub nvEncDestroyMVBuffer: *mut c_void,
    pub nvEncRunMotionEstimationOnly: *mut c_void,
    pub nvEncGetLastErrorString: PNVENCGETLASTERROR,
    pub nvEncSetIOCudaStreams: *mut c_void,
    pub nvEncGetEncodePresetConfigEx: PNVENCGETENCODEPRESETCONFIGEX,
    pub nvEncGetSequenceParamEx: *mut c_void,
    pub nvEncRestoreEncoderState: *mut c_void,
    pub nvEncLookaheadPicture: *mut c_void,
    pub reserved2: [*mut c_void; 275],
}

// Compile-time ABI layout assertions for NVENC RFI FFI slots & DPB fields
// (verified against Video Codec SDK 12.0 / 12.1 `nvEncodeAPI.h` on 64-bit).
const _: () = {
    assert!(NV_ENC_CAPS_NUM_MAX_BFRAMES == 0);
    assert!(NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE == 20);
    assert!(NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION == 28);
    assert!(NV_ENC_CAPS_SUPPORT_MULTIPLE_REF_FRAMES == 47);
    assert!(std::mem::offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInvalidateRefFrames) == 232);
    assert!(std::mem::offset_of!(NV_ENC_CONFIG_H264, maxNumRefFrames) == 60);
    assert!(std::mem::offset_of!(NV_ENC_CONFIG_HEVC, maxNumRefFramesInDPB) == 32);
    assert!(std::mem::offset_of!(NV_ENC_CONFIG_AV1, maxNumRefFramesInDPB) == 32);
};

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn nvenc_12_1_abi_sizes_and_offsets_match_sdk_header() {
        assert_eq!(size_of::<NvGuid>(), 16);
        assert_eq!(size_of::<NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS>(), 1552);
        assert_eq!(
            offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, deviceType),
            4
        );
        assert_eq!(offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, device), 8);
        assert_eq!(
            offset_of!(NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS, apiVersion),
            24
        );

        assert_eq!(size_of::<NV_ENC_CAPS_PARAM>(), 256);
        assert_eq!(size_of::<NV_ENC_QP>(), 12);

        assert_eq!(size_of::<NV_ENC_RC_PARAMS>(), 128);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, rateControlMode), 4);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, averageBitRate), 20);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, maxBitRate), 24);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, vbvBufferSize), 28);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, vbvInitialDelay), 32);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, flags), 36);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, targetQuality), 88);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, lowDelayKeyFrameScale), 92);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, multiPass), 100);
        assert_eq!(offset_of!(NV_ENC_RC_PARAMS, reserved), 112);

        assert_eq!(size_of::<NV_ENC_CONFIG_VUI_PARAMETERS>(), 112);
        assert_eq!(size_of::<NV_ENC_CONFIG_H264>(), 1792);
        assert_eq!(offset_of!(NV_ENC_CONFIG_H264, idrPeriod), 8);
        assert_eq!(offset_of!(NV_ENC_CONFIG_H264, intraRefreshPeriod), 52);
        assert_eq!(offset_of!(NV_ENC_CONFIG_H264, intraRefreshCnt), 56);
        assert_eq!(offset_of!(NV_ENC_CONFIG_H264, maxNumRefFrames), 60);
        assert_eq!(offset_of!(NV_ENC_CONFIG_H264, h264VUIParameters), 72);
        assert_eq!(offset_of!(NV_ENC_CONFIG_H264, reserved1), 212);

        assert_eq!(size_of::<NV_ENC_CONFIG_HEVC>(), 1560);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, flags), 16);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, idrPeriod), 20);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, intraRefreshPeriod), 24);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, intraRefreshCnt), 28);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, maxNumRefFramesInDPB), 32);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, hevcVUIParameters), 64);
        assert_eq!(offset_of!(NV_ENC_CONFIG_HEVC, reserved1), 192);

        assert_eq!(size_of::<NV_ENC_CONFIG_AV1>(), 1552);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, flags), 16);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, idrPeriod), 20);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, intraRefreshPeriod), 24);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, intraRefreshCnt), 28);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, maxNumRefFramesInDPB), 32);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, colorPrimaries), 68);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, transferCharacteristics), 72);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, matrixCoefficients), 76);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, colorRange), 80);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, chromaSamplePosition), 84);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, filmGrainParams), 96);
        assert_eq!(offset_of!(NV_ENC_CONFIG_AV1, reserved1), 112);

        assert_eq!(size_of::<NV_ENC_CODEC_CONFIG>(), 1792);
        assert_eq!(size_of::<NV_ENC_CONFIG>(), 3584);
        assert_eq!(offset_of!(NV_ENC_CONFIG, profileGUID), 4);
        assert_eq!(offset_of!(NV_ENC_CONFIG, gopLength), 20);
        assert_eq!(offset_of!(NV_ENC_CONFIG, frameIntervalP), 24);
        assert_eq!(offset_of!(NV_ENC_CONFIG, rcParams), 40);
        assert_eq!(offset_of!(NV_ENC_CONFIG, encodeCodecConfig), 168);
        assert_eq!(offset_of!(NV_ENC_CONFIG, reserved), 1960);

        assert_eq!(size_of::<NV_ENC_PRESET_CONFIG>(), 5128);
        assert_eq!(offset_of!(NV_ENC_PRESET_CONFIG, presetCfg), 8);
        assert_eq!(offset_of!(NV_ENC_PRESET_CONFIG, reserved1), 3592);

        assert_eq!(size_of::<NV_ENC_INITIALIZE_PARAMS>(), 1808);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeGUID), 4);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, presetGUID), 20);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeWidth), 36);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, frameRateNum), 52);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, enableEncodeAsync), 60);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, enablePTD), 64);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, encodeConfig), 88);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, tuningInfo), 136);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, bufferFormat), 140);
        assert_eq!(offset_of!(NV_ENC_INITIALIZE_PARAMS, reserved), 152);

        assert_eq!(size_of::<NV_ENC_RECONFIGURE_PARAMS>(), 1824);
        assert_eq!(offset_of!(NV_ENC_RECONFIGURE_PARAMS, reInitEncodeParams), 8);

        assert_eq!(size_of::<NV_ENC_REGISTER_RESOURCE>(), 1536);
        assert_eq!(offset_of!(NV_ENC_REGISTER_RESOURCE, resourceType), 4);
        assert_eq!(offset_of!(NV_ENC_REGISTER_RESOURCE, resourceToRegister), 24);
        assert_eq!(offset_of!(NV_ENC_REGISTER_RESOURCE, registeredResource), 32);
        assert_eq!(offset_of!(NV_ENC_REGISTER_RESOURCE, bufferFormat), 40);
        assert_eq!(offset_of!(NV_ENC_REGISTER_RESOURCE, bufferUsage), 44);
        assert_eq!(offset_of!(NV_ENC_REGISTER_RESOURCE, pInputFencePoint), 48);
        assert_eq!(offset_of!(NV_ENC_REGISTER_RESOURCE, reserved1), 64);

        assert_eq!(size_of::<NV_ENC_MAP_INPUT_RESOURCE>(), 1544);
        assert_eq!(
            offset_of!(NV_ENC_MAP_INPUT_RESOURCE, registeredResource),
            16
        );
        assert_eq!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, mappedResource), 24);
        assert_eq!(offset_of!(NV_ENC_MAP_INPUT_RESOURCE, mappedBufferFmt), 32);

        assert_eq!(size_of::<NV_ENC_CREATE_BITSTREAM_BUFFER>(), 776);
        assert_eq!(
            offset_of!(NV_ENC_CREATE_BITSTREAM_BUFFER, bitstreamBuffer),
            16
        );

        assert_eq!(size_of::<NV_ENC_LOCK_BITSTREAM>(), 1552);
        assert_eq!(offset_of!(NV_ENC_LOCK_BITSTREAM, outputBitstream), 8);
        assert_eq!(offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamSizeInBytes), 36);
        assert_eq!(offset_of!(NV_ENC_LOCK_BITSTREAM, outputTimeStamp), 40);
        assert_eq!(offset_of!(NV_ENC_LOCK_BITSTREAM, bitstreamBufferPtr), 56);
        assert_eq!(offset_of!(NV_ENC_LOCK_BITSTREAM, pictureType), 64);
        assert_eq!(offset_of!(NV_ENC_LOCK_BITSTREAM, reserved1), 132);

        assert_eq!(size_of::<NV_ENC_CODEC_PIC_PARAMS_RAW>(), 1552);
        assert_eq!(size_of::<NV_ENC_PIC_PARAMS>(), 3360);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, inputWidth), 4);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, encodePicFlags), 16);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, inputTimeStamp), 24);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, inputBuffer), 40);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, outputBitstream), 48);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, completionEvent), 56);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, bufferFmt), 64);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, pictureStruct), 68);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, pictureType), 72);
        assert_eq!(offset_of!(NV_ENC_PIC_PARAMS, codecPicParams), 80);

        assert_eq!(size_of::<NV_ENC_EVENT_PARAMS>(), 1544);
        assert_eq!(offset_of!(NV_ENC_EVENT_PARAMS, completionEvent), 8);
        assert_eq!(offset_of!(NV_ENC_EVENT_PARAMS, reserved1), 16);
        assert_eq!(offset_of!(NV_ENC_EVENT_PARAMS, reserved2), 1032);

        assert_eq!(size_of::<NV_ENCODE_API_FUNCTION_LIST>(), 2552);
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncOpenEncodeSession),
            8
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInitializeEncoder),
            96
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRegisterAsyncEvent),
            192
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnregisterAsyncEvent),
            200
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncMapInputResource),
            208
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnmapInputResource),
            216
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncDestroyEncoder),
            224
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncInvalidateRefFrames),
            232
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncOpenEncodeSessionEx),
            240
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncRegisterResource),
            248
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncUnregisterResource),
            256
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncReconfigureEncoder),
            264
        );
        assert_eq!(
            offset_of!(NV_ENCODE_API_FUNCTION_LIST, nvEncGetEncodePresetConfigEx),
            320
        );
        assert_eq!(offset_of!(NV_ENCODE_API_FUNCTION_LIST, reserved2), 352);
    }

    #[test]
    fn nvenc_version_negotiation_handles_12_x_and_newer_drivers() {
        // Blackwell R570+ driver reporting 13.0 negotiates 12.1.
        let v13 = NvencApiVersions::negotiate((13 << 4) | 0).unwrap();
        assert_eq!((v13.major, v13.minor), (12, 1));
        assert_eq!(v13.api_version, 12 | (1 << 24));

        // 12.2 driver negotiates 12.1.
        let v12_2 = NvencApiVersions::negotiate((12 << 4) | 2).unwrap();
        assert_eq!(v12_2, NvencApiVersions::v12_1());
        assert_eq!(
            v12_2.event_params_ver,
            nvenc_struct_version(nvenc_api_version(12, 1), 1)
        );

        // 12.0 driver negotiates 12.0.
        let v12_0 = NvencApiVersions::negotiate((12 << 4) | 0).unwrap();
        assert_eq!(v12_0, NvencApiVersions::v12_0());
        assert_eq!(
            v12_0.event_params_ver,
            nvenc_struct_version(nvenc_api_version(12, 0), 1)
        );
        assert_ne!(v12_0.init_params_ver, v12_2.init_params_ver);
        assert_ne!(v12_0.lock_bitstream_ver, v12_2.lock_bitstream_ver);

        // Pre-12.0 driver returns None so caller falls back to MFT.
        assert!(NvencApiVersions::negotiate((11 << 4) | 1).is_none());
    }

    #[test]
    fn vbv_buffer_multipass_and_intra_refresh_calculations() {
        // 4K 120 Hz @ 72.5 Mbps -> 5 * (72.5M / 120) < bitrate/12 (~6.04 Mb = 737 KiB) -> clamped to 512 KiB
        assert_eq!(nvenc_vbv_buffer_bits(72_500_000, 120), 512 * 1024 * 8);
        // 4K 60 Hz @ 50 Mbps -> max(50M/12, 5*50M/60) = 4,166,666 bits (~509 KiB < 512 KiB ceiling)
        assert_eq!(
            nvenc_vbv_buffer_bits(50_000_000, 60),
            (50_000_000u64 * 5 / 60) as u32
        );
        // 1080p 60 Hz @ 20 Mbps -> max(20M/12, 5*20M/60) = 1,666,666 bits (~203 KiB)
        assert_eq!(
            nvenc_vbv_buffer_bits(20_000_000, 60),
            (20_000_000u64 * 5 / 60) as u32
        );
        // Low bitrate floor clamps to 64 KiB
        assert_eq!(nvenc_vbv_buffer_bits(5_000_000, 120), 64 * 1024 * 8);

        // VBV override clamp (64..=1024 KiB)
        assert_eq!(
            nvenc_effective_vbv_bits(50_000_000, 60, Some(32)),
            64 * 1024 * 8
        );
        assert_eq!(
            nvenc_effective_vbv_bits(50_000_000, 60, Some(768)),
            768 * 1024 * 8
        );
        assert_eq!(
            nvenc_effective_vbv_bits(50_000_000, 60, Some(4096)),
            1024 * 1024 * 8
        );

        // VBR 1.5x peak ceiling (capped at 150 Mbps) vs CBR 1.0x
        assert_eq!(
            nvenc_max_bitrate(72_500_000, NV_ENC_PARAMS_RC_VBR),
            108_750_000
        );
        assert_eq!(
            nvenc_max_bitrate(120_000_000, NV_ENC_PARAMS_RC_VBR),
            150_000_000
        );
        assert_eq!(
            nvenc_max_bitrate(72_500_000, NV_ENC_PARAMS_RC_CBR),
            72_500_000
        );

        let (p30, c30) = nvenc_intra_refresh_params(30);
        assert_eq!((p30, c30), (90, 10));
        let (p60, c60) = nvenc_intra_refresh_params(60);
        assert_eq!((p60, c60), (180, 20));
        let (p120, c120) = nvenc_intra_refresh_params(120);
        assert_eq!((p120, c120), (360, 40));
        let (p144, c144) = nvenc_intra_refresh_params(144);
        assert_eq!((p144, c144), (432, 48));
        for fps in [0u32, 1, 15, 24, 30, 60, 90, 120, 144, 240] {
            let (p, c) = nvenc_intra_refresh_params(fps);
            assert!(c > 0 && c < p, "fps={fps}: expected 0 < {c} < {p}");
            if fps >= 30 {
                assert!(
                    (fps * 2..=fps * 3).contains(&p),
                    "fps={fps}: period={p} should be within 2x..=3x fps"
                );
                assert!(
                    (fps / 4..=fps / 2).contains(&c) || c == 60,
                    "fps={fps}: count={c} should be within fps/4..=fps/2 (or capped at 60)"
                );
            }
        }
    }

    #[test]
    fn intra_refresh_config_applies_and_clears_all_codec_structs() {
        assert_eq!(NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT, 30);
        assert_eq!(NVENC_ASYNC_RING_LEN, 2);

        let disabled = NvencIntraRefreshConfig::resolve(false, true, true, 60);
        assert!(!disabled.enabled);
        assert_eq!((disabled.period, disabled.count), (0, 0));

        let unsupported = NvencIntraRefreshConfig::resolve(true, false, true, 60);
        assert!(!unsupported.enabled);

        let enabled_ss = NvencIntraRefreshConfig::resolve(true, true, true, 60);
        assert_eq!(
            enabled_ss,
            NvencIntraRefreshConfig {
                enabled: true,
                single_slice: true,
                period: 180,
                count: 20,
            }
        );

        let enabled_no_ss = NvencIntraRefreshConfig::resolve(true, true, false, 120);
        assert_eq!(
            enabled_no_ss,
            NvencIntraRefreshConfig {
                enabled: true,
                single_slice: false,
                period: 360,
                count: 40,
            }
        );

        let mut h264: NV_ENC_CONFIG_H264 = unsafe { std::mem::zeroed() };
        apply_h264_intra_refresh(&mut h264, enabled_ss);
        assert_ne!(h264.flags & H264_FLAG_ENABLE_INTRA_REFRESH, 0);
        assert_ne!(h264.flags & H264_FLAG_SINGLE_SLICE_IR, 0);
        assert_eq!((h264.intraRefreshPeriod, h264.intraRefreshCnt), (180, 20));
        apply_h264_intra_refresh(&mut h264, enabled_no_ss);
        assert_ne!(h264.flags & H264_FLAG_ENABLE_INTRA_REFRESH, 0);
        assert_eq!(h264.flags & H264_FLAG_SINGLE_SLICE_IR, 0);
        assert_eq!((h264.intraRefreshPeriod, h264.intraRefreshCnt), (360, 40));
        apply_h264_intra_refresh(&mut h264, disabled);
        assert_eq!(
            h264.flags & (H264_FLAG_ENABLE_INTRA_REFRESH | H264_FLAG_SINGLE_SLICE_IR),
            0
        );
        assert_eq!((h264.intraRefreshPeriod, h264.intraRefreshCnt), (0, 0));

        let mut hevc: NV_ENC_CONFIG_HEVC = unsafe { std::mem::zeroed() };
        apply_hevc_intra_refresh(&mut hevc, enabled_ss);
        assert_ne!(hevc.flags & HEVC_FLAG_ENABLE_INTRA_REFRESH, 0);
        assert_ne!(hevc.flags & HEVC_FLAG_SINGLE_SLICE_IR, 0);
        assert_eq!((hevc.intraRefreshPeriod, hevc.intraRefreshCnt), (180, 20));
        apply_hevc_intra_refresh(&mut hevc, disabled);
        assert_eq!(
            hevc.flags & (HEVC_FLAG_ENABLE_INTRA_REFRESH | HEVC_FLAG_SINGLE_SLICE_IR),
            0
        );
        assert_eq!((hevc.intraRefreshPeriod, hevc.intraRefreshCnt), (0, 0));

        let mut av1: NV_ENC_CONFIG_AV1 = unsafe { std::mem::zeroed() };
        apply_av1_intra_refresh(&mut av1, enabled_ss);
        assert_ne!(av1.flags & AV1_FLAG_ENABLE_INTRA_REFRESH, 0);
        assert_eq!((av1.intraRefreshPeriod, av1.intraRefreshCnt), (180, 20));
        apply_av1_intra_refresh(&mut av1, disabled);
        assert_eq!(av1.flags & AV1_FLAG_ENABLE_INTRA_REFRESH, 0);
        assert_eq!((av1.intraRefreshPeriod, av1.intraRefreshCnt), (0, 0));
    }

    #[test]
    fn nvenc_env_parsers_default_cleanly_and_accept_overrides() {
        assert!(!parse_nvenc_intra_refresh(None));
        assert!(!parse_nvenc_intra_refresh(Some("0")));
        assert!(parse_nvenc_intra_refresh(Some("1")));
        assert!(parse_nvenc_intra_refresh(Some("true")));
        assert!(parse_nvenc_intra_refresh(Some("True")));
        assert!(parse_nvenc_intra_refresh(Some("YES")));
        assert!(parse_nvenc_intra_refresh(Some("On")));

        assert!(parse_nvenc_async(None));
        assert!(parse_nvenc_async(Some("1")));
        assert!(parse_nvenc_async(Some("true")));
        assert!(!parse_nvenc_async(Some("0")));
        assert!(!parse_nvenc_async(Some("false")));
        assert!(!parse_nvenc_async(Some("OFF")));
        assert!(!parse_nvenc_async(Some("no")));

        assert_eq!(parse_nvenc_preset(None), ("p1", NV_ENC_PRESET_P1_GUID));
        assert_eq!(
            parse_nvenc_preset(Some("P2")),
            ("p2", NV_ENC_PRESET_P2_GUID)
        );
        assert_eq!(
            parse_nvenc_preset(Some("p4")),
            ("p4", NV_ENC_PRESET_P4_GUID)
        );

        assert_eq!(parse_nvenc_rc_mode(None), ("vbr", NV_ENC_PARAMS_RC_VBR));
        assert_eq!(
            parse_nvenc_rc_mode(Some("CBR")),
            ("cbr", NV_ENC_PARAMS_RC_CBR)
        );

        assert_eq!(
            parse_nvenc_multipass(None),
            ("quarter", NV_ENC_TWO_PASS_QUARTER_RESOLUTION)
        );
        assert_eq!(
            parse_nvenc_multipass(Some("off")),
            ("off", NV_ENC_MULTI_PASS_DISABLED)
        );
        assert_eq!(
            parse_nvenc_multipass(Some("full")),
            ("full", NV_ENC_TWO_PASS_FULL_RESOLUTION)
        );
        assert_eq!(
            select_nvenc_multipass(None, 1920, 1080, 60),
            ("quarter", NV_ENC_TWO_PASS_QUARTER_RESOLUTION)
        );
        assert_eq!(
            select_nvenc_multipass(None, 2560, 1440, 60),
            ("quarter", NV_ENC_TWO_PASS_QUARTER_RESOLUTION)
        );
        assert_eq!(
            select_nvenc_multipass(None, 3024, 1900, 120),
            ("off", NV_ENC_MULTI_PASS_DISABLED)
        );
        assert_eq!(
            select_nvenc_multipass(None, 3840, 2160, 120),
            ("off", NV_ENC_MULTI_PASS_DISABLED)
        );
        assert_eq!(
            select_nvenc_multipass(Some("quarter"), 3024, 1900, 120),
            ("quarter", NV_ENC_TWO_PASS_QUARTER_RESOLUTION)
        );
        assert_eq!(
            select_nvenc_multipass(Some("off"), 1920, 1080, 60),
            ("off", NV_ENC_MULTI_PASS_DISABLED)
        );

        assert_eq!(parse_nvenc_vbv_kb(None), None);
        assert_eq!(parse_nvenc_vbv_kb(Some("abc")), None);
        assert_eq!(parse_nvenc_vbv_kb(Some("512")), Some(512));
        assert_eq!(parse_nvenc_vbv_kb(Some("16")), Some(64));
    }

    #[test]
    fn dxgi_format_mapping_and_encoder_preference_parsing() {
        assert_eq!(
            dxgi_format_to_nvenc_buffer_format(103),
            Some(NV_ENC_BUFFER_FORMAT_NV12)
        );
        assert_eq!(
            dxgi_format_to_nvenc_buffer_format(104),
            Some(NV_ENC_BUFFER_FORMAT_YUV420_10BIT)
        );
        assert_eq!(
            dxgi_format_to_nvenc_buffer_format(87),
            Some(NV_ENC_BUFFER_FORMAT_ARGB)
        );
        assert_eq!(
            dxgi_format_to_nvenc_buffer_format(24),
            Some(NV_ENC_BUFFER_FORMAT_ABGR10)
        );
        assert_eq!(dxgi_format_to_nvenc_buffer_format(10), None);

        assert_eq!(parse_encoder_preference(None), WinEncoderPreference::Auto);
        assert_eq!(
            parse_encoder_preference(Some("mft")),
            WinEncoderPreference::Mft
        );
        assert_eq!(
            parse_encoder_preference(Some("MFT")),
            WinEncoderPreference::Mft
        );
        assert_eq!(
            parse_encoder_preference(Some("nvenc")),
            WinEncoderPreference::Nvenc
        );
        assert_eq!(
            parse_encoder_preference(Some("amf")),
            WinEncoderPreference::Amf
        );
        assert_eq!(
            parse_encoder_preference(Some(" AMF ")),
            WinEncoderPreference::Amf
        );
        assert_eq!(
            parse_encoder_preference(Some("qsv")),
            WinEncoderPreference::Qsv
        );
        assert_eq!(
            parse_encoder_preference(Some(" QSV ")),
            WinEncoderPreference::Qsv
        );
        assert_eq!(
            parse_encoder_preference(Some("auto")),
            WinEncoderPreference::Auto
        );

        assert_eq!(
            select_auto_backend(Some(PCI_VENDOR_NVIDIA)),
            AutoVendorBackend::Nvenc
        );
        assert_eq!(
            select_auto_backend(Some(PCI_VENDOR_AMD)),
            AutoVendorBackend::Amf
        );
        assert_eq!(
            select_auto_backend(Some(PCI_VENDOR_INTEL)),
            AutoVendorBackend::Qsv
        );
        assert_eq!(select_auto_backend(Some(0x1414)), AutoVendorBackend::Mft);
        assert_eq!(select_auto_backend(None), AutoVendorBackend::Mft);
    }

    #[test]
    fn rfi_env_parser_and_codec_dpb_config() {
        assert_eq!(NV_ENC_CAPS_NUM_MAX_BFRAMES, 0);
        assert_eq!(NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE, 20);
        assert_eq!(NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION, 28);
        assert_eq!(NV_ENC_CAPS_SUPPORT_MULTIPLE_REF_FRAMES, 47);
        assert_eq!(NVENC_RFI_MAX_REF_FRAMES, 12);
        assert_eq!(NVENC_RFI_AV1_MAX_REF_FRAMES, 6);
        assert_eq!(NVENC_RFI_FALLBACK_MAX_REF_FRAMES, 6);
        assert_eq!(NVENC_RFI_HISTORY_CAPACITY, 24);

        // REMOTERS_NVENC_RFI defaults to true and accepts standard false tokens.
        assert!(parse_nvenc_rfi(None));
        assert!(parse_nvenc_rfi(Some("1")));
        assert!(parse_nvenc_rfi(Some("true")));
        assert!(parse_nvenc_rfi(Some("YES")));
        assert!(parse_nvenc_rfi(Some("on")));
        assert!(!parse_nvenc_rfi(Some("0")));
        assert!(!parse_nvenc_rfi(Some("false")));
        assert!(!parse_nvenc_rfi(Some("No")));
        assert!(!parse_nvenc_rfi(Some(" OFF ")));

        let disabled = NvencRfiConfig::resolve(false, true, NVENC_RFI_MAX_REF_FRAMES);
        assert!(!disabled.enabled);
        assert_eq!(disabled.max_ref_frames, 0);
        assert_eq!(disabled.fallback(), None);

        let unsupported = NvencRfiConfig::resolve(true, false, NVENC_RFI_MAX_REF_FRAMES);
        assert!(!unsupported.enabled);
        assert_eq!(unsupported.max_ref_frames, 0);

        let enabled = NvencRfiConfig::resolve(true, true, NVENC_RFI_MAX_REF_FRAMES);
        assert_eq!(
            enabled,
            NvencRfiConfig {
                enabled: true,
                max_ref_frames: 12,
            }
        );

        let h264_cfg = NvencRfiConfig::resolve_for_codec(
            true,
            true,
            NV_ENC_CODEC_H264_GUID,
            NVENC_RFI_MAX_REF_FRAMES,
        );
        let hevc_cfg = NvencRfiConfig::resolve_for_codec(
            true,
            true,
            NV_ENC_CODEC_HEVC_GUID,
            NVENC_RFI_MAX_REF_FRAMES,
        );
        let av1_cfg = NvencRfiConfig::resolve_for_codec(
            true,
            true,
            NV_ENC_CODEC_AV1_GUID,
            NVENC_RFI_MAX_REF_FRAMES,
        );
        assert_eq!(h264_cfg.max_ref_frames, 12);
        assert_eq!(hevc_cfg.max_ref_frames, 12);
        assert_eq!(av1_cfg.max_ref_frames, 6);

        // Graceful fallback ladder: 12 -> 6 -> disabled (H.264/HEVC) and 6 -> disabled (AV1).
        let step6 = h264_cfg.fallback().unwrap();
        assert_eq!(
            step6,
            NvencRfiConfig {
                enabled: true,
                max_ref_frames: 6,
            }
        );
        assert_eq!(step6.fallback(), Some(NvencRfiConfig::default()));
        assert_eq!(av1_cfg.fallback(), Some(NvencRfiConfig::default()));

        let clamped_low = NvencRfiConfig::resolve(true, true, 1);
        assert_eq!(clamped_low.max_ref_frames, 2);
        assert_eq!(clamped_low.fallback(), Some(NvencRfiConfig::default()));
        let clamped_high = NvencRfiConfig::resolve(true, true, 32);
        assert_eq!(clamped_high.max_ref_frames, 16);

        let mut h264: NV_ENC_CONFIG_H264 = unsafe { std::mem::zeroed() };
        apply_h264_rfi(&mut h264, h264_cfg);
        assert_eq!(h264.maxNumRefFrames, 12);
        apply_h264_rfi(&mut h264, step6);
        assert_eq!(h264.maxNumRefFrames, 6);
        apply_h264_rfi(&mut h264, disabled);
        assert_eq!(h264.maxNumRefFrames, 0);

        let mut hevc: NV_ENC_CONFIG_HEVC = unsafe { std::mem::zeroed() };
        apply_hevc_rfi(&mut hevc, hevc_cfg);
        assert_eq!(hevc.maxNumRefFramesInDPB, 12);
        apply_hevc_rfi(&mut hevc, step6);
        assert_eq!(hevc.maxNumRefFramesInDPB, 6);
        apply_hevc_rfi(&mut hevc, disabled);
        assert_eq!(hevc.maxNumRefFramesInDPB, 0);

        let mut av1: NV_ENC_CONFIG_AV1 = unsafe { std::mem::zeroed() };
        // Defense-in-depth: apply_av1_rfi caps to 6 even if passed a 12-slot or 16-slot config.
        apply_av1_rfi(&mut av1, av1_cfg);
        assert_eq!(av1.maxNumRefFramesInDPB, 6);
        apply_av1_rfi(&mut av1, enabled);
        assert_eq!(av1.maxNumRefFramesInDPB, 6);
        apply_av1_rfi(&mut av1, clamped_high);
        assert_eq!(av1.maxNumRefFramesInDPB, 6);
        apply_av1_rfi(&mut av1, step6);
        assert_eq!(av1.maxNumRefFramesInDPB, 6);
        apply_av1_rfi(&mut av1, disabled);
        assert_eq!(av1.maxNumRefFramesInDPB, 0);
    }

    #[test]
    fn nvenc_init_fallback_plan_steps_down_rfi_dpb_gracefully() {
        let rfi_12 = NvencRfiConfig::resolve_for_codec(
            true,
            true,
            NV_ENC_CODEC_HEVC_GUID,
            NVENC_RFI_MAX_REF_FRAMES,
        );
        let rfi_av1 = NvencRfiConfig::resolve_for_codec(
            true,
            true,
            NV_ENC_CODEC_AV1_GUID,
            NVENC_RFI_MAX_REF_FRAMES,
        );
        let rfi_6 = NvencRfiConfig::resolve(true, true, NVENC_RFI_FALLBACK_MAX_REF_FRAMES);
        let rfi_off = NvencRfiConfig::default();
        assert_eq!(rfi_av1, rfi_6);

        // H.264/HEVC VBR + quarter-res multipass: steps 12 -> 6 before downgrading multipass/VBR,
        // and only tries rfi=disabled if all RFI-enabled attempts fail.
        let plan_hevc = nvenc_init_fallback_plan(
            "vbr",
            NV_ENC_PARAMS_RC_VBR,
            "quarter",
            NV_ENC_TWO_PASS_QUARTER_RESOLUTION,
            rfi_12,
        );
        let summary: Vec<(&str, &str, u32, bool, u32)> = plan_hevc
            .iter()
            .map(|a| {
                (
                    a.rc_name,
                    a.multipass_name,
                    a.tuning_info,
                    a.rfi.enabled,
                    a.rfi.max_ref_frames,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("vbr", "quarter", NV_ENC_TUNING_INFO_LOW_LATENCY, true, 12),
                ("vbr", "quarter", NV_ENC_TUNING_INFO_LOW_LATENCY, true, 6),
                ("vbr", "off", NV_ENC_TUNING_INFO_LOW_LATENCY, true, 12),
                ("vbr", "off", NV_ENC_TUNING_INFO_LOW_LATENCY, true, 6),
                ("cbr", "off", NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY, true, 12),
                ("cbr", "off", NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY, true, 6),
                ("vbr", "quarter", NV_ENC_TUNING_INFO_LOW_LATENCY, false, 0),
                ("vbr", "off", NV_ENC_TUNING_INFO_LOW_LATENCY, false, 0),
                ("cbr", "off", NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY, false, 0),
            ]
        );

        // AV1 CBR + off: starts at 6 and falls back directly 6 -> disabled (no redundant 6 retry).
        let plan_av1 = nvenc_init_fallback_plan(
            "cbr",
            NV_ENC_PARAMS_RC_CBR,
            "off",
            NV_ENC_MULTI_PASS_DISABLED,
            rfi_av1,
        );
        assert_eq!(
            plan_av1.iter().map(|a| a.rfi).collect::<Vec<_>>(),
            vec![rfi_av1, rfi_off]
        );

        // Already at 6 slots: exact 6 -> disabled (no redundant 6 retry).
        let plan_6 = nvenc_init_fallback_plan(
            "cbr",
            NV_ENC_PARAMS_RC_CBR,
            "off",
            NV_ENC_MULTI_PASS_DISABLED,
            rfi_6,
        );
        assert_eq!(
            plan_6.iter().map(|a| a.rfi).collect::<Vec<_>>(),
            vec![rfi_6, rfi_off]
        );

        // RFI disabled: only RC/multipass fallbacks, no duplicate entries.
        let plan_disabled = nvenc_init_fallback_plan(
            "vbr",
            NV_ENC_PARAMS_RC_VBR,
            "quarter",
            NV_ENC_TWO_PASS_QUARTER_RESOLUTION,
            rfi_off,
        );
        assert_eq!(plan_disabled.len(), 3);
        assert!(plan_disabled.iter().all(|a| !a.rfi.enabled));
    }

    #[test]
    fn rfi_tracker_dpb_window_hit_miss_and_fallback_logic() {
        // Disabled tracker always falls back to IDR.
        let mut disabled = RfiTracker::new(false, NVENC_RFI_MAX_REF_FRAMES);
        assert!(!disabled.is_enabled());
        disabled.record_frame(0, 100, true);
        disabled.record_frame(1, 200, false);
        assert_eq!(
            disabled.invalidate_after(0, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // Enabled H.264/HEVC tracker with DPB depth 12 -> usable window 11 (~92 ms at 120 Hz:
        // last_good + up to 10 subsequent frames).
        let mut tracker = RfiTracker::new(true, NVENC_RFI_MAX_REF_FRAMES);
        assert!(tracker.is_enabled());
        assert_eq!(tracker.dpb_depth(), 12);
        assert_eq!(tracker.usable_dpb_window(), 11);
        assert_eq!(
            tracker.invalidate_after(0, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // Record frames 0..=10 (11 frames total at 120 Hz = 83_333 * 10 = ~83 ms span,
        // ~91.7 ms window; seq 0 is right at the edge of usable_dpb_window = 11).
        let step_120hz = 83_333u64;
        for seq in 0..=10u64 {
            tracker.record_frame(seq, seq * step_120hz, seq == 0);
        }
        assert_eq!(tracker.len(), 11);

        // Hit at seq 0 (validates seq==0 is NOT confused with a sentinel and 10-frame
        // Wi-Fi erasure gap recovers via RFI without an IDR spike).
        let mut invalidated = Vec::new();
        assert_eq!(
            tracker.invalidate_after(0, |ts| {
                invalidated.push(ts);
                true
            }),
            RfiOutcome::Invalidated { count: 10 }
        );
        assert_eq!(
            invalidated,
            (1..=10u64).map(|s| s * step_120hz).collect::<Vec<_>>()
        );

        // Repeated RFI for seq 0 skips already-invalidated frames (count == 0).
        invalidated.clear();
        assert_eq!(
            tracker.invalidate_after(0, |ts| {
                invalidated.push(ts);
                true
            }),
            RfiOutcome::Invalidated { count: 0 }
        );
        assert!(invalidated.is_empty());

        // Requesting a frame that was itself invalidated must fall back to IDR.
        assert_eq!(
            tracker.invalidate_after(5, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // Pushing frame 11 pushes seq 0 outside the 11-frame usable DPB window (12 entries from 0).
        tracker.record_frame(11, 11 * step_120hz, false);
        assert_eq!(
            tracker.invalidate_after(0, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // Ring history stays capped at NVENC_RFI_HISTORY_CAPACITY (24) entries.
        for seq in 12..=35u64 {
            tracker.record_frame(seq, seq * step_120hz, false);
        }
        assert_eq!(tracker.len(), NVENC_RFI_HISTORY_CAPACITY);

        // Latest seq = 35; usable window covers 25..=35 (11 entries).
        // seq 24 is 12 entries from tail -> outside DPB window -> FallbackKeyframe.
        assert_eq!(
            tracker.invalidate_after(24, |_| true),
            RfiOutcome::FallbackKeyframe
        );
        // seq 36 (future/unknown) -> FallbackKeyframe.
        assert_eq!(
            tracker.invalidate_after(36, |_| true),
            RfiOutcome::FallbackKeyframe
        );
        // seq 25 (edge of 11-frame window) -> invalidates 26..=35 (10 frames) in order.
        invalidated.clear();
        assert_eq!(
            tracker.invalidate_after(25, |ts| {
                invalidated.push(ts);
                true
            }),
            RfiOutcome::Invalidated { count: 10 }
        );
        assert_eq!(
            invalidated,
            (26..=35u64).map(|s| s * step_120hz).collect::<Vec<_>>()
        );

        // Unemitted/discarded frame still occupies a DPB slot and gets invalidated.
        tracker.record_frame(36, 36 * step_120hz, false);
        tracker.record_unemitted_frame(37 * step_120hz, false);
        invalidated.clear();
        assert_eq!(
            tracker.invalidate_after(36, |ts| {
                invalidated.push(ts);
                true
            }),
            RfiOutcome::Invalidated { count: 1 }
        );
        assert_eq!(invalidated, vec![37 * step_120hz]);

        // Driver error mid-invalidation triggers clean FallbackKeyframe.
        tracker.record_frame(37, 38 * step_120hz, false);
        tracker.record_frame(38, 39 * step_120hz, false);
        assert_eq!(
            tracker.invalidate_after(36, |ts| ts != 39 * step_120hz),
            RfiOutcome::FallbackKeyframe
        );

        // IDR flushes all pre-IDR DPB history.
        tracker.record_frame(39, 40 * step_120hz, true);
        assert_eq!(tracker.len(), 1);
        assert_eq!(
            tracker.invalidate_after(36, |_| true),
            RfiOutcome::FallbackKeyframe
        );
        tracker.record_frame(40, 41 * step_120hz, false);
        invalidated.clear();
        assert_eq!(
            tracker.invalidate_after(39, |ts| {
                invalidated.push(ts);
                true
            }),
            RfiOutcome::Invalidated { count: 1 }
        );
        assert_eq!(invalidated, vec![41 * step_120hz]);

        // AV1 6-slot DPB tracker -> usable_dpb_window = 5 (hit at 4-frame gap, miss at 5-frame gap).
        let mut av1_tracker = RfiTracker::new(true, NVENC_RFI_AV1_MAX_REF_FRAMES);
        assert_eq!(av1_tracker.dpb_depth(), 6);
        assert_eq!(av1_tracker.usable_dpb_window(), 5);
        for seq in 0..=4u64 {
            av1_tracker.record_frame(seq, seq * step_120hz, seq == 0);
        }
        assert_eq!(
            av1_tracker.invalidate_after(0, |_| true),
            RfiOutcome::Invalidated { count: 4 }
        );
        av1_tracker.record_frame(5, 5 * step_120hz, false);
        assert_eq!(
            av1_tracker.invalidate_after(0, |_| true),
            RfiOutcome::FallbackKeyframe
        );

        // Fallback 6-slot DPB tracker -> usable_dpb_window = 5.
        let fallback_tracker = RfiTracker::new(true, NVENC_RFI_FALLBACK_MAX_REF_FRAMES);
        assert_eq!(fallback_tracker.dpb_depth(), 6);
        assert_eq!(fallback_tracker.usable_dpb_window(), 5);
    }
}
