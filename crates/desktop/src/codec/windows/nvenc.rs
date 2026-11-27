//! Direct NVIDIA NVENC runtime loader & D3D11 hardware video encoder.
//!
//! Dynamically loads `nvEncodeAPI64.dll` via `LoadLibraryW` / `GetProcAddress`,
//! registers `ID3D11Texture2D` surfaces zero-copy (`NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX`),
//! and configures Sunshine-grade ultra-low-latency CBR + single-frame VBV +
//! periodic intra refresh with live `NvEncReconfigureEncoder` bitrate updates.

use std::{
    collections::VecDeque,
    ffi::{CStr, c_void},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use gpui::{ID3D11Device, ID3D11Texture2D};
use remoters_core::video::Codec;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{CreateEventW, WaitForSingleObject},
};
use windows_core::Interface;

use super::nvenc_ffi::*;

/// Maximum time to wait for a single NVENC async completion event before
/// failing cleanly (prevents hangs on GPU TDR / device reset).
pub(super) const ASYNC_WAIT_TIMEOUT_MS: u32 = 5_000;
const ASYNC_DRAIN_DROP_TIMEOUT_MS: u32 = 1_000;

type PfnGetMaxSupportedVersion = unsafe extern "system" fn(*mut u32) -> NvencStatus;
type PfnCreateInstance = unsafe extern "system" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NvencStatus;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
}

struct NvencLibrary {
    module: *mut c_void,
    versions: NvencApiVersions,
    fns: NV_ENCODE_API_FUNCTION_LIST,
}

impl NvencLibrary {
    fn load() -> Result<Self> {
        let dll_name: Vec<u16> = "nvEncodeAPI64.dll\0".encode_utf16().collect();
        let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
        if module.is_null() {
            bail!("nvEncodeAPI64.dll not found (non-NVIDIA GPU or driver unavailable).");
        }

        let load_result = (|| -> Result<(NvencApiVersions, NV_ENCODE_API_FUNCTION_LIST)> {
            let get_max_raw =
                unsafe { GetProcAddress(module, b"NvEncodeAPIGetMaxSupportedVersion\0".as_ptr()) };
            ensure!(
                !get_max_raw.is_null(),
                "nvEncodeAPI64.dll missing NvEncodeAPIGetMaxSupportedVersion."
            );
            let get_max: PfnGetMaxSupportedVersion = unsafe { std::mem::transmute(get_max_raw) };

            let mut max_ver = 0u32;
            let st = unsafe { get_max(&mut max_ver) };
            ensure!(
                st == NV_ENC_SUCCESS,
                "NvEncodeAPIGetMaxSupportedVersion failed (status={st})."
            );
            let (drv_major, drv_minor) = decode_max_supported_version(max_ver);
            let versions = NvencApiVersions::negotiate(max_ver).ok_or_else(|| {
                anyhow!(
                    "Installed NVIDIA NVENC driver API {drv_major}.{drv_minor} is older than required 12.0."
                )
            })?;

            let create_raw =
                unsafe { GetProcAddress(module, b"NvEncodeAPICreateInstance\0".as_ptr()) };
            ensure!(
                !create_raw.is_null(),
                "nvEncodeAPI64.dll missing NvEncodeAPICreateInstance."
            );
            let create_instance: PfnCreateInstance = unsafe { std::mem::transmute(create_raw) };

            let mut fns: NV_ENCODE_API_FUNCTION_LIST = unsafe { std::mem::zeroed() };
            fns.version = versions.function_list_ver;
            let st = unsafe { create_instance(&mut fns) };
            ensure!(
                st == NV_ENC_SUCCESS,
                "NvEncodeAPICreateInstance failed for NVENC {}.{} (status={st}).",
                versions.major,
                versions.minor
            );
            Ok((versions, fns))
        })();

        match load_result {
            Ok((versions, fns)) => Ok(Self {
                module,
                versions,
                fns,
            }),
            Err(err) => {
                unsafe { FreeLibrary(module) };
                Err(err)
            }
        }
    }
}

impl Drop for NvencLibrary {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe { FreeLibrary(self.module) };
            self.module = std::ptr::null_mut();
        }
    }
}

struct RegisteredSurface {
    raw_ptr: usize,
    // Retain a COM refcount so the underlying ID3D11Texture2D cannot be
    // freed before `nvEncUnregisterResource` runs.
    _texture: ID3D11Texture2D,
    registered: *mut c_void,
    buffer_format: u32,
}

struct UnmapGuard<'a> {
    encoder: *mut c_void,
    unmap_fn: PNVENCUNMAPINPUTRESOURCE,
    mapped: *mut c_void,
    _marker: std::marker::PhantomData<&'a ()>,
}

impl UnmapGuard<'_> {
    fn disarm(&mut self) -> *mut c_void {
        std::mem::replace(&mut self.mapped, std::ptr::null_mut())
    }
}

impl Drop for UnmapGuard<'_> {
    fn drop(&mut self) {
        if !self.mapped.is_null()
            && let Some(unmap) = self.unmap_fn
        {
            let _ = unsafe { unmap(self.encoder, self.mapped) };
        }
    }
}

struct UnlockGuard<'a> {
    encoder: *mut c_void,
    unlock_fn: PNVENCUNLOCKBITSTREAM,
    bitstream: *mut c_void,
    _marker: std::marker::PhantomData<&'a ()>,
}

impl Drop for UnlockGuard<'_> {
    fn drop(&mut self) {
        if !self.bitstream.is_null()
            && let Some(unlock) = self.unlock_fn
        {
            let _ = unsafe { unlock(self.encoder, self.bitstream) };
        }
    }
}

struct BitstreamSlot {
    bitstream: *mut c_void,
    event: HANDLE,
    event_registered: bool,
}

struct PendingEncode {
    slot_idx: usize,
    mapped_resource: *mut c_void,
    raw_tex_ptr: usize,
    // Retain a COM refcount so the underlying ID3D11Texture2D cannot be
    // released while NVENC is asynchronously reading from it.
    _texture: ID3D11Texture2D,
    timestamp_100ns: i64,
    nvenc_timestamp: u64,
    force_keyframe: bool,
    rfi_recovery: bool,
    signaled: bool,
}

fn destroy_bitstream_slots(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    versions: NvencApiVersions,
    encoder: *mut c_void,
    slots: &mut Vec<BitstreamSlot>,
) {
    // Teardown order: UnregisterAsyncEvent -> CloseHandle -> DestroyBitstreamBuffer.
    for slot in slots.drain(..) {
        if slot.event_registered
            && !slot.event.is_invalid()
            && !encoder.is_null()
            && let Some(unreg) = fns.nvEncUnregisterAsyncEvent
        {
            let mut ev: NV_ENC_EVENT_PARAMS = unsafe { std::mem::zeroed() };
            ev.version = versions.event_params_ver;
            ev.completionEvent = slot.event.0;
            let _ = unsafe { unreg(encoder, &mut ev) };
        }
        if !slot.event.is_invalid() {
            let _ = unsafe { CloseHandle(slot.event) };
        }
        if !slot.bitstream.is_null()
            && !encoder.is_null()
            && let Some(destroy_bs) = fns.nvEncDestroyBitstreamBuffer
        {
            let _ = unsafe { destroy_bs(encoder, slot.bitstream) };
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct NvencConfigSummary {
    pub api_version: String,
    pub preset: &'static str,
    pub rc_mode: &'static str,
    pub multipass: &'static str,
    pub vbv_kb: u32,
    pub intra_refresh: bool,
    pub ir_period: u32,
    pub ir_cnt: u32,
    pub p010: bool,
    pub async_encode: bool,
    pub rfi_supported: bool,
}

pub(super) struct NvencEncoder {
    // Declared before `lib` so NVENC session teardown happens before FreeLibrary.
    pending: VecDeque<PendingEncode>,
    registered: Vec<RegisteredSurface>,
    slots: Vec<BitstreamSlot>,
    next_slot: usize,
    async_mode: bool,
    encoder: *mut c_void,
    encode_config: Box<NV_ENC_CONFIG>,
    init_params: NV_ENC_INITIALIZE_PARAMS,
    _device: ID3D11Device,
    lib: NvencLibrary,
    width: u32,
    height: u32,
    fps: u32,
    use_p010: bool,
    buffer_format: u32,
    supports_dyn_bitrate: bool,
    rc_mode: u32,
    vbv_override_kb: Option<u32>,
    config_summary: NvencConfigSummary,
    rfi_tracker: RfiTracker,
    next_rfi_seq: u64,
    next_frame_is_rfi_recovery: bool,
    frame_idx: u32,
}

fn codec_to_guid(codec: Codec) -> NvGuid {
    match codec {
        Codec::H264 => NV_ENC_CODEC_H264_GUID,
        Codec::Hevc => NV_ENC_CODEC_HEVC_GUID,
        Codec::Av1 => NV_ENC_CODEC_AV1_GUID,
    }
}

fn nvenc_last_error(fns: &NV_ENCODE_API_FUNCTION_LIST, encoder: *mut c_void) -> String {
    if encoder.is_null() {
        return String::new();
    }
    let Some(get_err) = fns.nvEncGetLastErrorString else {
        return String::new();
    };
    let ptr = unsafe { get_err(encoder) };
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .trim()
        .to_owned()
}

fn check_status(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    status: NvencStatus,
    op: &str,
) -> Result<()> {
    if status == NV_ENC_SUCCESS {
        return Ok(());
    }
    let detail = nvenc_last_error(fns, encoder);
    if detail.is_empty() {
        bail!("{op} failed (NVENCSTATUS={status}).")
    } else {
        bail!("{op} failed (NVENCSTATUS={status}: {detail}).")
    }
}

fn query_cap(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    versions: NvencApiVersions,
    encoder: *mut c_void,
    codec_guid: NvGuid,
    cap: u32,
) -> i32 {
    let Some(get_caps) = fns.nvEncGetEncodeCaps else {
        return 0;
    };
    let mut param: NV_ENC_CAPS_PARAM = unsafe { std::mem::zeroed() };
    param.version = versions.caps_param_ver;
    param.capsToQuery = cap;
    let mut val = 0i32;
    let st = unsafe { get_caps(encoder, codec_guid, &mut param, &mut val) };
    if st == NV_ENC_SUCCESS { val } else { 0 }
}

fn supports_encode_guid(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    target: NvGuid,
) -> Result<bool> {
    let get_count = fns
        .nvEncGetEncodeGUIDCount
        .context("NVENC missing nvEncGetEncodeGUIDCount.")?;
    let get_guids = fns
        .nvEncGetEncodeGUIDs
        .context("NVENC missing nvEncGetEncodeGUIDs.")?;
    let mut count = 0u32;
    check_status(
        fns,
        encoder,
        unsafe { get_count(encoder, &mut count) },
        "nvEncGetEncodeGUIDCount",
    )?;
    if count == 0 {
        return Ok(false);
    }
    let mut guids = vec![NvGuid::default(); count as usize];
    let mut out_count = 0u32;
    check_status(
        fns,
        encoder,
        unsafe { get_guids(encoder, guids.as_mut_ptr(), count, &mut out_count) },
        "nvEncGetEncodeGUIDs",
    )?;
    Ok(guids[..out_count.min(count) as usize].contains(&target))
}

fn supports_input_format(
    fns: &NV_ENCODE_API_FUNCTION_LIST,
    encoder: *mut c_void,
    codec_guid: NvGuid,
    target_fmt: u32,
) -> bool {
    let (Some(get_count), Some(get_fmts)) =
        (fns.nvEncGetInputFormatCount, fns.nvEncGetInputFormats)
    else {
        return false;
    };
    let mut count = 0u32;
    if unsafe { get_count(encoder, codec_guid, &mut count) } != NV_ENC_SUCCESS || count == 0 {
        return false;
    }
    let mut fmts = vec![0u32; count as usize];
    let mut out_count = 0u32;
    if unsafe {
        get_fmts(
            encoder,
            codec_guid,
            fmts.as_mut_ptr(),
            count,
            &mut out_count,
        )
    } != NV_ENC_SUCCESS
    {
        return false;
    }
    fmts[..out_count.min(count) as usize].contains(&target_fmt)
}

fn open_d3d11_session(lib: &NvencLibrary, device: &ID3D11Device) -> Result<*mut c_void> {
    let open_ex = lib
        .fns
        .nvEncOpenEncodeSessionEx
        .context("NVENC missing nvEncOpenEncodeSessionEx.")?;
    let mut params: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = unsafe { std::mem::zeroed() };
    params.version = lib.versions.open_session_ex_ver;
    params.deviceType = NV_ENC_DEVICE_TYPE_DIRECTX;
    params.device = device.as_raw();
    params.apiVersion = lib.versions.api_version;
    let mut encoder = std::ptr::null_mut();
    let st = unsafe { open_ex(&mut params, &mut encoder) };
    ensure!(
        st == NV_ENC_SUCCESS && !encoder.is_null(),
        "nvEncOpenEncodeSessionEx(DirectX, {}.{}) failed (status={st}).",
        lib.versions.major,
        lib.versions.minor
    );
    Ok(encoder)
}

/// Probes whether direct NVENC supports encoding the given codec on a hardware
/// D3D11 device. Fast no-op (`false`) on non-NVIDIA systems.
pub(super) fn probe_codec_support(device: &ID3D11Device, codec: Codec) -> bool {
    let Ok(lib) = NvencLibrary::load() else {
        return false;
    };
    let Ok(encoder) = open_d3d11_session(&lib, device) else {
        return false;
    };
    let supported = supports_encode_guid(&lib.fns, encoder, codec_to_guid(codec)).unwrap_or(false);
    if let Some(destroy) = lib.fns.nvEncDestroyEncoder {
        let _ = unsafe { destroy(encoder) };
    }
    supported
}

#[allow(clippy::too_many_arguments)]
fn build_nvenc_config(
    lib: &NvencLibrary,
    encoder: *mut c_void,
    codec: Codec,
    encode_guid: NvGuid,
    preset_guid: NvGuid,
    tuning_info: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    vbv_bits: u32,
    rc_mode: u32,
    multipass: u32,
    use_p010: bool,
    buffer_format: u32,
    intra_refresh: NvencIntraRefreshConfig,
    rfi: NvencRfiConfig,
    caps_custom_vbv: bool,
    enable_async: bool,
) -> Result<(Box<NV_ENC_CONFIG>, NV_ENC_INITIALIZE_PARAMS)> {
    let mut preset_cfg: NV_ENC_PRESET_CONFIG = unsafe { std::mem::zeroed() };
    preset_cfg.version = lib.versions.preset_config_ver;
    preset_cfg.presetCfg.version = lib.versions.config_ver;
    let get_preset_ex = lib
        .fns
        .nvEncGetEncodePresetConfigEx
        .context("NVENC missing nvEncGetEncodePresetConfigEx.")?;
    check_status(
        &lib.fns,
        encoder,
        unsafe {
            get_preset_ex(
                encoder,
                encode_guid,
                preset_guid,
                tuning_info,
                &mut preset_cfg,
            )
        },
        "nvEncGetEncodePresetConfigEx",
    )?;

    let mut encode_config = Box::new(preset_cfg.presetCfg);
    encode_config.version = lib.versions.config_ver;
    encode_config.gopLength = NVENC_INFINITE_GOPLENGTH;
    encode_config.frameIntervalP = 1; // 0 B-frames (IPPP)
    encode_config.frameFieldMode = NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME;

    let rc = &mut encode_config.rcParams;
    rc.version = lib.versions.rc_params_ver;
    rc.rateControlMode = rc_mode;
    rc.averageBitRate = bitrate;
    rc.maxBitRate = nvenc_max_bitrate(bitrate, rc_mode);
    if caps_custom_vbv {
        rc.vbvBufferSize = vbv_bits;
        rc.vbvInitialDelay = vbv_bits;
    }
    rc.multiPass = multipass;
    // Do not crush IDR/intra frames to P-frame size; sudden popups & recovery IDRs
    // need normal intra bit allocation so text/edges stay crisp immediately.
    rc.lowDelayKeyFrameScale = 0;
    rc.flags &= !RC_FLAG_ENABLE_LOOKAHEAD;
    rc.flags |= RC_FLAG_ZERO_REORDER_DELAY;

    match codec {
        Codec::H264 => {
            encode_config.profileGUID = NV_ENC_H264_PROFILE_HIGH_GUID;
            let h264 = unsafe { &mut encode_config.encodeCodecConfig.h264Config };
            h264.idrPeriod = NVENC_INFINITE_GOPLENGTH;
            h264.chromaFormatIDC = 1;
            h264.flags |= H264_FLAG_REPEAT_SPSPPS;
            h264.flags &= !H264_FLAG_ENABLE_FILLER;
            apply_h264_intra_refresh(h264, intra_refresh);
            apply_h264_rfi(h264, rfi);
            h264.h264VUIParameters.videoSignalTypePresentFlag = 1;
            h264.h264VUIParameters.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
            h264.h264VUIParameters.videoFullRangeFlag = 1;
            h264.h264VUIParameters.colourDescriptionPresentFlag = 1;
            h264.h264VUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
            h264.h264VUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_BT709;
            h264.h264VUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_BT709;
        }
        Codec::Hevc => {
            encode_config.profileGUID = if use_p010 {
                NV_ENC_HEVC_PROFILE_MAIN10_GUID
            } else {
                NV_ENC_HEVC_PROFILE_MAIN_GUID
            };
            let hevc = unsafe { &mut encode_config.encodeCodecConfig.hevcConfig };
            hevc.idrPeriod = NVENC_INFINITE_GOPLENGTH;
            hevc.flags |= HEVC_FLAG_REPEAT_SPSPPS;
            hevc.flags &=
                !(HEVC_FLAG_ENABLE_FILLER | HEVC_FLAG_CHROMA_MASK | HEVC_FLAG_BIT_DEPTH_MASK);
            hevc.flags |= HEVC_FLAG_CHROMA_420;
            if use_p010 {
                hevc.flags |= 2 << 11; // pixelBitDepthMinus8 = 2 (10-bit)
            }
            apply_hevc_intra_refresh(hevc, intra_refresh);
            apply_hevc_rfi(hevc, rfi);
            hevc.hevcVUIParameters.videoSignalTypePresentFlag = 1;
            hevc.hevcVUIParameters.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
            hevc.hevcVUIParameters.colourDescriptionPresentFlag = 1;
            if use_p010 {
                hevc.hevcVUIParameters.videoFullRangeFlag = 0; // studio 16..235
                hevc.hevcVUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
                hevc.hevcVUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_SMPTE2084;
                hevc.hevcVUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_BT2020_NCL;
            } else {
                hevc.hevcVUIParameters.videoFullRangeFlag = 1; // full 0..255
                hevc.hevcVUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
                hevc.hevcVUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_BT709;
                hevc.hevcVUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_BT709;
            }
        }
        Codec::Av1 => {
            encode_config.profileGUID = NV_ENC_AV1_PROFILE_MAIN_GUID;
            let av1 = unsafe { &mut encode_config.encodeCodecConfig.av1Config };
            av1.idrPeriod = NVENC_INFINITE_GOPLENGTH;
            av1.flags &= !(AV1_FLAG_OUTPUT_ANNEXB
                | AV1_FLAG_DISABLE_SEQ_HDR
                | AV1_FLAG_ENABLE_PADDING
                | AV1_FLAG_CHROMA_MASK
                | AV1_FLAG_INPUT_BIT_DEPTH_MASK
                | AV1_FLAG_OUTPUT_BIT_DEPTH_MASK);
            av1.flags |= AV1_FLAG_REPEAT_SEQ_HDR | AV1_FLAG_CHROMA_420;
            if use_p010 {
                av1.flags |= (2 << 12) | (2 << 15);
            }
            apply_av1_intra_refresh(av1, intra_refresh);
            apply_av1_rfi(av1, rfi);
            if use_p010 {
                av1.colorPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
                av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_SMPTE2084;
                av1.matrixCoefficients = NV_ENC_VUI_MATRIX_BT2020_NCL;
                av1.colorRange = 0; // studio swing
            } else {
                av1.colorPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
                av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_BT709;
                av1.matrixCoefficients = NV_ENC_VUI_MATRIX_BT709;
                av1.colorRange = 1; // full swing
            }
            av1.chromaSamplePosition = 1;
        }
    }

    let mut init_params: NV_ENC_INITIALIZE_PARAMS = unsafe { std::mem::zeroed() };
    init_params.version = lib.versions.init_params_ver;
    init_params.encodeGUID = encode_guid;
    init_params.presetGUID = preset_guid;
    init_params.encodeWidth = width;
    init_params.encodeHeight = height;
    init_params.darWidth = width;
    init_params.darHeight = height;
    init_params.frameRateNum = fps.max(1);
    init_params.frameRateDen = 1;
    init_params.enableEncodeAsync = u32::from(enable_async);
    init_params.enablePTD = 1;
    init_params.encodeConfig = &mut *encode_config;
    init_params.maxEncodeWidth = width;
    init_params.maxEncodeHeight = height;
    init_params.tuningInfo = tuning_info;
    init_params.bufferFormat = buffer_format;

    Ok((encode_config, init_params))
}

struct InitializedSession {
    encode_config: Box<NV_ENC_CONFIG>,
    init_params: NV_ENC_INITIALIZE_PARAMS,
    slots: Vec<BitstreamSlot>,
    async_mode: bool,
    use_p010: bool,
    buffer_format: u32,
    supports_dyn_bitrate: bool,
    rc_mode: u32,
    rfi_config: NvencRfiConfig,
    summary: NvencConfigSummary,
}

#[allow(clippy::too_many_arguments)]
fn initialize_session(
    lib: &NvencLibrary,
    encoder: *mut c_void,
    codec: Codec,
    hdr: bool,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    vbv_override_kb: Option<u32>,
    preset_name: &'static str,
    preset_guid: NvGuid,
    initial_rc_name: &'static str,
    initial_rc_mode: u32,
    initial_multipass_name: &'static str,
    initial_multipass: u32,
    want_intra_refresh: bool,
    want_rfi: bool,
    enable_async: bool,
    log_enabled: bool,
) -> Result<InitializedSession> {
    let encode_guid = codec_to_guid(codec);
    ensure!(
        supports_encode_guid(&lib.fns, encoder, encode_guid)?,
        "NVIDIA GPU does not support hardware NVENC encoding for {codec:?}."
    );

    let caps_10bit = query_cap(
        &lib.fns,
        lib.versions,
        encoder,
        encode_guid,
        NV_ENC_CAPS_SUPPORT_10BIT_ENCODE,
    ) != 0;
    let caps_intra_refresh = query_cap(
        &lib.fns,
        lib.versions,
        encoder,
        encode_guid,
        NV_ENC_CAPS_SUPPORT_INTRA_REFRESH,
    ) != 0;
    let caps_single_slice_ir = query_cap(
        &lib.fns,
        lib.versions,
        encoder,
        encode_guid,
        NV_ENC_CAPS_SINGLE_SLICE_INTRA_REFRESH,
    ) != 0;
    let caps_custom_vbv = query_cap(
        &lib.fns,
        lib.versions,
        encoder,
        encode_guid,
        NV_ENC_CAPS_SUPPORT_CUSTOM_VBV_BUF_SIZE,
    ) != 0;
    let supports_dyn_bitrate = query_cap(
        &lib.fns,
        lib.versions,
        encoder,
        encode_guid,
        NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE,
    ) != 0;
    let caps_rfi = query_cap(
        &lib.fns,
        lib.versions,
        encoder,
        encode_guid,
        NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION,
    ) != 0
        && lib.fns.nvEncInvalidateRefFrames.is_some();

    let want_p010 = hdr && matches!(codec, Codec::Hevc | Codec::Av1);
    let use_p010 = want_p010
        && caps_10bit
        && supports_input_format(
            &lib.fns,
            encoder,
            encode_guid,
            NV_ENC_BUFFER_FORMAT_YUV420_10BIT,
        );
    if want_p010 && !use_p010 && log_enabled {
        eprintln!(
            "[remoters:win] nvenc 10-bit P010 unavailable for {codec:?}; falling back to 8-bit NV12 SDR"
        );
    }

    let buffer_format = if use_p010 {
        NV_ENC_BUFFER_FORMAT_YUV420_10BIT
    } else {
        NV_ENC_BUFFER_FORMAT_NV12
    };

    let intra_refresh = NvencIntraRefreshConfig::resolve(
        want_intra_refresh,
        caps_intra_refresh,
        caps_single_slice_ir,
        fps,
    );
    let mut rfi_config = NvencRfiConfig::resolve(want_rfi, caps_rfi, NVENC_RFI_MAX_REF_FRAMES);
    let vbv_bits = nvenc_effective_vbv_bits(bitrate, fps, vbv_override_kb);
    let init_fn = lib
        .fns
        .nvEncInitializeEncoder
        .context("NVENC missing nvEncInitializeEncoder.")?;

    let mut rc_name = initial_rc_name;
    let mut rc_mode = initial_rc_mode;
    let mut multipass_name = initial_multipass_name;
    let mut multipass = initial_multipass;
    let mut tuning_info = if rc_mode == NV_ENC_PARAMS_RC_VBR {
        NV_ENC_TUNING_INFO_LOW_LATENCY
    } else {
        NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY
    };

    let (mut encode_config, mut init_params) = build_nvenc_config(
        lib,
        encoder,
        codec,
        encode_guid,
        preset_guid,
        tuning_info,
        width,
        height,
        fps,
        bitrate,
        vbv_bits,
        rc_mode,
        multipass,
        use_p010,
        buffer_format,
        intra_refresh,
        rfi_config,
        caps_custom_vbv,
        enable_async,
    )?;

    let mut status = unsafe { init_fn(encoder, &mut init_params) };
    if status != NV_ENC_SUCCESS && multipass != NV_ENC_MULTI_PASS_DISABLED {
        if log_enabled {
            eprintln!(
                "[remoters:win] nvenc init failed with multipass={multipass_name} (status={status}); retrying multipass=off"
            );
        }
        multipass_name = "off";
        multipass = NV_ENC_MULTI_PASS_DISABLED;
        let rebuilt = build_nvenc_config(
            lib,
            encoder,
            codec,
            encode_guid,
            preset_guid,
            tuning_info,
            width,
            height,
            fps,
            bitrate,
            vbv_bits,
            rc_mode,
            multipass,
            use_p010,
            buffer_format,
            intra_refresh,
            rfi_config,
            caps_custom_vbv,
            enable_async,
        )?;
        encode_config = rebuilt.0;
        init_params = rebuilt.1;
        status = unsafe { init_fn(encoder, &mut init_params) };
    }

    if status != NV_ENC_SUCCESS && rc_mode == NV_ENC_PARAMS_RC_VBR {
        if log_enabled {
            eprintln!(
                "[remoters:win] nvenc init failed with rc=vbr (status={status}); falling back to ultra_low_latency cbr"
            );
        }
        rc_name = "cbr";
        rc_mode = NV_ENC_PARAMS_RC_CBR;
        multipass_name = "off";
        multipass = NV_ENC_MULTI_PASS_DISABLED;
        tuning_info = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
        let rebuilt = build_nvenc_config(
            lib,
            encoder,
            codec,
            encode_guid,
            preset_guid,
            tuning_info,
            width,
            height,
            fps,
            bitrate,
            vbv_bits,
            rc_mode,
            multipass,
            use_p010,
            buffer_format,
            intra_refresh,
            rfi_config,
            caps_custom_vbv,
            enable_async,
        )?;
        encode_config = rebuilt.0;
        init_params = rebuilt.1;
        status = unsafe { init_fn(encoder, &mut init_params) };
    }

    if status != NV_ENC_SUCCESS && rfi_config.enabled {
        if log_enabled {
            eprintln!(
                "[remoters:win] nvenc init failed with rfi max_ref_frames={} (status={status}); retrying with rfi=false",
                rfi_config.max_ref_frames
            );
        }
        rfi_config = NvencRfiConfig::default();
        let rebuilt = build_nvenc_config(
            lib,
            encoder,
            codec,
            encode_guid,
            preset_guid,
            tuning_info,
            width,
            height,
            fps,
            bitrate,
            vbv_bits,
            rc_mode,
            multipass,
            use_p010,
            buffer_format,
            intra_refresh,
            rfi_config,
            caps_custom_vbv,
            enable_async,
        )?;
        encode_config = rebuilt.0;
        init_params = rebuilt.1;
        status = unsafe { init_fn(encoder, &mut init_params) };
    }

    check_status(&lib.fns, encoder, status, "nvEncInitializeEncoder")?;

    let create_bs = lib
        .fns
        .nvEncCreateBitstreamBuffer
        .context("NVENC missing nvEncCreateBitstreamBuffer.")?;
    let slot_count = if enable_async {
        NVENC_ASYNC_RING_LEN
    } else {
        1
    };
    let mut slots = Vec::with_capacity(slot_count);
    let slots_result = (|| -> Result<()> {
        for _ in 0..slot_count {
            let mut bs_params: NV_ENC_CREATE_BITSTREAM_BUFFER = unsafe { std::mem::zeroed() };
            bs_params.version = lib.versions.create_bitstream_ver;
            check_status(
                &lib.fns,
                encoder,
                unsafe { create_bs(encoder, &mut bs_params) },
                "nvEncCreateBitstreamBuffer",
            )?;
            ensure!(
                !bs_params.bitstreamBuffer.is_null(),
                "NVENC returned a null bitstream buffer."
            );
            let mut slot = BitstreamSlot {
                bitstream: bs_params.bitstreamBuffer,
                event: HANDLE::default(),
                event_registered: false,
            };
            if enable_async {
                let reg_event = lib
                    .fns
                    .nvEncRegisterAsyncEvent
                    .context("NVENC missing nvEncRegisterAsyncEvent.")?;
                let event = unsafe { CreateEventW(None, false, false, None) }
                    .context("CreateEventW failed for NVENC async completion event.")?;
                slot.event = event;
                let mut ev_params: NV_ENC_EVENT_PARAMS = unsafe { std::mem::zeroed() };
                ev_params.version = lib.versions.event_params_ver;
                ev_params.completionEvent = event.0;
                let reg_status = unsafe { reg_event(encoder, &mut ev_params) };
                if reg_status != NV_ENC_SUCCESS {
                    slots.push(slot);
                    return check_status(&lib.fns, encoder, reg_status, "nvEncRegisterAsyncEvent");
                }
                slot.event_registered = true;
            }
            slots.push(slot);
        }
        Ok(())
    })();

    if let Err(err) = slots_result {
        destroy_bitstream_slots(&lib.fns, lib.versions, encoder, &mut slots);
        return Err(err);
    }

    let summary = NvencConfigSummary {
        api_version: format!("{}.{}", lib.versions.major, lib.versions.minor),
        preset: preset_name,
        rc_mode: rc_name,
        multipass: multipass_name,
        vbv_kb: vbv_bits / (8 * 1024),
        intra_refresh: intra_refresh.enabled,
        ir_period: intra_refresh.period,
        ir_cnt: intra_refresh.count,
        p010: use_p010,
        async_encode: enable_async,
        rfi_supported: rfi_config.enabled,
    };

    if log_enabled {
        eprintln!(
            "[remoters:win] selected_encoder=nvenc api={} codec={codec:?} {}x{}@{}fps preset={} rc={} mp={} async={} rfi={}({}) p010={} vbv_kb={} ir={}({}/{}) dyn_br={}",
            summary.api_version,
            width,
            height,
            fps,
            summary.preset,
            summary.rc_mode,
            summary.multipass,
            summary.async_encode,
            summary.rfi_supported,
            rfi_config.max_ref_frames,
            summary.p010,
            summary.vbv_kb,
            summary.intra_refresh,
            summary.ir_period,
            summary.ir_cnt,
            supports_dyn_bitrate,
        );
    }

    Ok(InitializedSession {
        encode_config,
        init_params,
        slots,
        async_mode: enable_async,
        use_p010,
        buffer_format,
        supports_dyn_bitrate,
        rc_mode,
        rfi_config,
        summary,
    })
}

impl NvencEncoder {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        device: &ID3D11Device,
        codec: Codec,
        hdr: bool,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        log_enabled: bool,
    ) -> Result<Self> {
        Self::new_with_options(
            device,
            codec,
            hdr,
            width,
            height,
            fps,
            bitrate,
            log_enabled,
            env_nvenc_async(),
            env_nvenc_intra_refresh(),
            env_nvenc_rfi(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_with_options(
        device: &ID3D11Device,
        codec: Codec,
        hdr: bool,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        log_enabled: bool,
        want_async: bool,
        want_intra_refresh: bool,
        want_rfi: bool,
    ) -> Result<Self> {
        let lib = NvencLibrary::load()?;
        let mut encoder = open_d3d11_session(&lib, device)?;

        let vbv_override_kb = env_nvenc_vbv_kb();
        let (preset_name, preset_guid) = env_nvenc_preset();
        let (rc_name, rc_mode) = env_nvenc_rc_mode();
        let (multipass_name, multipass) = env_nvenc_multipass();

        let encode_guid = codec_to_guid(codec);
        let caps_async = query_cap(
            &lib.fns,
            lib.versions,
            encoder,
            encode_guid,
            NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT,
        ) != 0;
        let try_async = want_async
            && caps_async
            && lib.fns.nvEncRegisterAsyncEvent.is_some()
            && lib.fns.nvEncUnregisterAsyncEvent.is_some();

        let session = if try_async {
            match initialize_session(
                &lib,
                encoder,
                codec,
                hdr,
                width,
                height,
                fps,
                bitrate,
                vbv_override_kb,
                preset_name,
                preset_guid,
                rc_name,
                rc_mode,
                multipass_name,
                multipass,
                want_intra_refresh,
                want_rfi,
                true,
                log_enabled,
            ) {
                Ok(session) => session,
                Err(async_err) => {
                    if let Some(destroy) = lib.fns.nvEncDestroyEncoder {
                        let _ = unsafe { destroy(encoder) };
                    }
                    if log_enabled {
                        eprintln!(
                            "[remoters:win] nvenc async init/event registration failed ({async_err:#}); falling back to synchronous mode"
                        );
                    }
                    encoder = open_d3d11_session(&lib, device)?;
                    match initialize_session(
                        &lib,
                        encoder,
                        codec,
                        hdr,
                        width,
                        height,
                        fps,
                        bitrate,
                        vbv_override_kb,
                        preset_name,
                        preset_guid,
                        rc_name,
                        rc_mode,
                        multipass_name,
                        multipass,
                        want_intra_refresh,
                        want_rfi,
                        false,
                        log_enabled,
                    ) {
                        Ok(session) => session,
                        Err(sync_err) => {
                            if let Some(destroy) = lib.fns.nvEncDestroyEncoder {
                                let _ = unsafe { destroy(encoder) };
                            }
                            return Err(sync_err);
                        }
                    }
                }
            }
        } else {
            match initialize_session(
                &lib,
                encoder,
                codec,
                hdr,
                width,
                height,
                fps,
                bitrate,
                vbv_override_kb,
                preset_name,
                preset_guid,
                rc_name,
                rc_mode,
                multipass_name,
                multipass,
                want_intra_refresh,
                want_rfi,
                false,
                log_enabled,
            ) {
                Ok(session) => session,
                Err(err) => {
                    if let Some(destroy) = lib.fns.nvEncDestroyEncoder {
                        let _ = unsafe { destroy(encoder) };
                    }
                    return Err(err);
                }
            }
        };

        Ok(Self {
            pending: VecDeque::with_capacity(session.slots.len()),
            registered: Vec::with_capacity(4),
            slots: session.slots,
            next_slot: 0,
            async_mode: session.async_mode,
            encoder,
            encode_config: session.encode_config,
            init_params: session.init_params,
            _device: device.clone(),
            lib,
            width,
            height,
            fps: fps.max(1),
            use_p010: session.use_p010,
            buffer_format: session.buffer_format,
            supports_dyn_bitrate: session.supports_dyn_bitrate,
            rc_mode: session.rc_mode,
            vbv_override_kb,
            config_summary: session.summary,
            rfi_tracker: RfiTracker::new(
                session.rfi_config.enabled,
                session.rfi_config.max_ref_frames,
            ),
            next_rfi_seq: 0,
            next_frame_is_rfi_recovery: false,
            frame_idx: 0,
        })
    }

    pub(super) fn uses_p010(&self) -> bool {
        self.use_p010
    }

    pub(super) fn supports_rfi(&self) -> bool {
        self.config_summary.rfi_supported
    }

    pub(super) fn is_async(&self) -> bool {
        self.async_mode
    }

    pub(super) fn ring_len(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn in_flight_count(&self) -> usize {
        self.pending.len()
    }

    pub(super) fn can_submit(&self) -> bool {
        self.pending.len() < self.slots.len()
    }

    /// Returns the Win32 completion event handle for the oldest in-flight async
    /// frame if it has not yet been signaled.
    pub(super) fn oldest_completion_event(&self) -> Option<HANDLE> {
        if !self.async_mode {
            return None;
        }
        let front = self.pending.front()?;
        if front.signaled {
            return None;
        }
        let ev = self.slots[front.slot_idx].event;
        (!ev.is_invalid()).then_some(ev)
    }

    /// Non-blocking check for whether the oldest in-flight frame is ready to be
    /// locked and emitted. Records the consumed auto-reset signal so subsequent
    /// completion never double-waits on the event.
    pub(super) fn poll_oldest_ready(&mut self) -> bool {
        let Some(front) = self.pending.front_mut() else {
            return false;
        };
        if front.signaled || !self.async_mode {
            front.signaled = true;
            return true;
        }
        let ev = self.slots[front.slot_idx].event;
        if !ev.is_invalid() && unsafe { WaitForSingleObject(ev, 0) } == WAIT_OBJECT_0 {
            front.signaled = true;
            return true;
        }
        false
    }

    pub(super) fn config_summary(&self) -> &NvencConfigSummary {
        &self.config_summary
    }

    /// Drains any in-flight async frames so NVENC's DPB is completely quiescent
    /// before operations like `nvEncInvalidateRefFrames` or surface teardown.
    pub(super) fn drain_all_pending(&mut self) {
        self.drain_pending_discard();
    }

    /// Drains and discards any in-flight async frames, waiting briefly for their
    /// completion events and unlocking/unmapping all resources cleanly.
    pub(super) fn drain_pending_discard(&mut self) {
        while let Some(front) = self.pending.pop_front() {
            let slot = &self.slots[front.slot_idx];
            let mut ready = !self.async_mode || front.signaled;
            if !ready && !slot.event.is_invalid() {
                ready = unsafe { WaitForSingleObject(slot.event, ASYNC_DRAIN_DROP_TIMEOUT_MS) }
                    == WAIT_OBJECT_0;
            }
            let mut pic_type = NV_ENC_PIC_TYPE_UNKNOWN;
            if ready
                && !self.encoder.is_null()
                && !slot.bitstream.is_null()
                && let Some(lock_fn) = self.lib.fns.nvEncLockBitstream
            {
                let mut lock: NV_ENC_LOCK_BITSTREAM = unsafe { std::mem::zeroed() };
                lock.version = self.lib.versions.lock_bitstream_ver;
                lock.outputBitstream = slot.bitstream;
                if unsafe { lock_fn(self.encoder, &mut lock) } == NV_ENC_SUCCESS {
                    pic_type = lock.pictureType;
                    if let Some(unlock_fn) = self.lib.fns.nvEncUnlockBitstream {
                        let _ = unsafe { unlock_fn(self.encoder, slot.bitstream) };
                    }
                }
            }
            let is_idr = front.force_keyframe || pic_type == NV_ENC_PIC_TYPE_IDR;
            self.rfi_tracker
                .record_unemitted_frame(front.nvenc_timestamp, is_idr);
            if !front.mapped_resource.is_null()
                && !self.encoder.is_null()
                && let Some(unmap_fn) = self.lib.fns.nvEncUnmapInputResource
            {
                let _ = unsafe { unmap_fn(self.encoder, front.mapped_resource) };
            }
            drop(front._texture);
        }
    }

    /// Invalidates all reference frames encoded after `last_good_seq` in NVENC's
    /// DPB so the next encoded frame predicts strictly from `<= last_good_seq`
    /// without forcing a bandwidth-heavy IDR keyframe.
    ///
    /// Drains any in-flight async encode first so the DPB state is completely
    /// consistent before calling `nvEncInvalidateRefFrames`.
    pub(super) fn invalidate_frames_after(&mut self, last_good_seq: u64) -> RfiOutcome {
        if !self.rfi_tracker.is_enabled() {
            return RfiOutcome::FallbackKeyframe;
        }
        let Some(invalidate_fn) = self.lib.fns.nvEncInvalidateRefFrames else {
            return RfiOutcome::FallbackKeyframe;
        };
        if !self.pending.is_empty() {
            self.drain_all_pending();
        }
        let encoder = self.encoder;
        if encoder.is_null() {
            return RfiOutcome::FallbackKeyframe;
        }
        let outcome = self
            .rfi_tracker
            .invalidate_after(last_good_seq, |ts| unsafe {
                invalidate_fn(encoder, ts) == NV_ENC_SUCCESS
            });
        match outcome {
            RfiOutcome::Invalidated { .. } => {
                self.next_frame_is_rfi_recovery = true;
            }
            RfiOutcome::FallbackKeyframe => {
                self.next_frame_is_rfi_recovery = false;
            }
        }
        outcome
    }

    pub(super) fn clear_registered_surfaces(&mut self) {
        // Must drain & unmap any in-flight async frames BEFORE unregistering
        // their underlying D3D11 textures.
        self.drain_pending_discard();
        if let Some(unregister) = self.lib.fns.nvEncUnregisterResource {
            for entry in self.registered.drain(..) {
                if !entry.registered.is_null() {
                    let _ = unsafe { unregister(self.encoder, entry.registered) };
                }
            }
        } else {
            self.registered.clear();
        }
    }

    pub(super) fn set_bitrate(&mut self, bitrate: u32) -> Result<u32> {
        let vbv_bits = nvenc_effective_vbv_bits(bitrate, self.fps, self.vbv_override_kb);
        let vbv_kb = vbv_bits / (8 * 1024);
        if !self.supports_dyn_bitrate {
            return Ok(self.config_summary.vbv_kb);
        }
        let Some(reconf_fn) = self.lib.fns.nvEncReconfigureEncoder else {
            return Ok(self.config_summary.vbv_kb);
        };
        if !self.pending.is_empty() {
            self.drain_pending_discard();
        }
        let max_bitrate = nvenc_max_bitrate(bitrate, self.rc_mode);
        self.encode_config.rcParams.averageBitRate = bitrate;
        self.encode_config.rcParams.maxBitRate = max_bitrate;
        if self.encode_config.rcParams.vbvBufferSize != 0 {
            self.encode_config.rcParams.vbvBufferSize = vbv_bits;
            self.encode_config.rcParams.vbvInitialDelay = vbv_bits;
        }
        self.init_params.encodeConfig = &mut *self.encode_config;
        let mut reconf: NV_ENC_RECONFIGURE_PARAMS = unsafe { std::mem::zeroed() };
        reconf.version = self.lib.versions.reconfigure_params_ver;
        reconf.reInitEncodeParams = self.init_params;
        reconf.flags = 0; // smooth live bitrate update without encoder reset
        check_status(
            &self.lib.fns,
            self.encoder,
            unsafe { reconf_fn(self.encoder, &mut reconf) },
            "nvEncReconfigureEncoder",
        )?;
        self.config_summary.vbv_kb = vbv_kb;
        Ok(vbv_kb)
    }

    fn ensure_registered(
        &mut self,
        texture: &ID3D11Texture2D,
        buffer_format: u32,
    ) -> Result<*mut c_void> {
        let raw_ptr = texture.as_raw() as usize;
        if let Some(existing) = self
            .registered
            .iter()
            .find(|entry| entry.raw_ptr == raw_ptr && entry.buffer_format == buffer_format)
        {
            return Ok(existing.registered);
        }
        // Cap cache to avoid leaking entries if the caller rotates dynamic textures,
        // never evicting any surface still referenced by an in-flight async encode.
        if self.registered.len() >= 16 {
            let pending_ptrs: Vec<usize> = self.pending.iter().map(|p| p.raw_tex_ptr).collect();
            let unregister = self.lib.fns.nvEncUnregisterResource;
            let encoder = self.encoder;
            self.registered.retain(|entry| {
                if pending_ptrs.contains(&entry.raw_ptr) {
                    return true;
                }
                if !entry.registered.is_null()
                    && let Some(unreg) = unregister
                {
                    let _ = unsafe { unreg(encoder, entry.registered) };
                }
                false
            });
        }
        let register_fn = self
            .lib
            .fns
            .nvEncRegisterResource
            .context("NVENC missing nvEncRegisterResource.")?;
        let mut reg: NV_ENC_REGISTER_RESOURCE = unsafe { std::mem::zeroed() };
        reg.version = self.lib.versions.register_resource_ver;
        reg.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
        reg.width = self.width;
        reg.height = self.height;
        reg.pitch = 0;
        reg.subResourceIndex = 0;
        reg.resourceToRegister = texture.as_raw();
        reg.bufferFormat = buffer_format;
        reg.bufferUsage = NV_ENC_INPUT_IMAGE;
        check_status(
            &self.lib.fns,
            self.encoder,
            unsafe { register_fn(self.encoder, &mut reg) },
            "nvEncRegisterResource",
        )?;
        ensure!(
            !reg.registeredResource.is_null(),
            "NVENC returned a null registered resource handle."
        );
        self.registered.push(RegisteredSurface {
            raw_ptr,
            _texture: texture.clone(),
            registered: reg.registeredResource,
            buffer_format,
        });
        Ok(reg.registeredResource)
    }

    /// Submits a D3D11 texture to the next bitstream slot.
    ///
    /// In async mode (`is_async() == true`), returns immediately after queuing
    /// the GPU encode with the slot's registered Win32 completion event while
    /// keeping the input resource mapped until `complete_oldest()` finishes.
    /// Returns `Ok(true)` if an output slot is now pending completion, or
    /// `Ok(false)` if NVENC reported `NV_ENC_ERR_NEED_MORE_INPUT`.
    pub(super) fn submit_texture(
        &mut self,
        texture: &ID3D11Texture2D,
        dxgi_format: i32,
        timestamp_100ns: i64,
        duration_100ns: i64,
        force_keyframe: bool,
    ) -> Result<bool> {
        ensure!(
            self.pending.len() < self.slots.len(),
            "NVENC bitstream ring is full; complete the oldest in-flight frame first."
        );
        let slot_idx = self.next_slot;
        let buffer_format =
            dxgi_format_to_nvenc_buffer_format(dxgi_format).unwrap_or(self.buffer_format);
        let registered = self.ensure_registered(texture, buffer_format)?;

        let map_fn = self
            .lib
            .fns
            .nvEncMapInputResource
            .context("NVENC missing nvEncMapInputResource.")?;
        let mut map: NV_ENC_MAP_INPUT_RESOURCE = unsafe { std::mem::zeroed() };
        map.version = self.lib.versions.map_input_resource_ver;
        map.registeredResource = registered;
        check_status(
            &self.lib.fns,
            self.encoder,
            unsafe { map_fn(self.encoder, &mut map) },
            "nvEncMapInputResource",
        )?;
        let mut unmap_guard = UnmapGuard {
            encoder: self.encoder,
            unmap_fn: self.lib.fns.nvEncUnmapInputResource,
            mapped: map.mappedResource,
            _marker: std::marker::PhantomData,
        };

        let encode_fn = self
            .lib
            .fns
            .nvEncEncodePicture
            .context("NVENC missing nvEncEncodePicture.")?;
        let slot = &self.slots[slot_idx];
        let nvenc_timestamp = timestamp_100ns.max(0) as u64;
        let pending_rfi_recovery = !force_keyframe && self.next_frame_is_rfi_recovery;
        let mut pic: NV_ENC_PIC_PARAMS = unsafe { std::mem::zeroed() };
        pic.version = self.lib.versions.pic_params_ver;
        pic.inputWidth = self.width;
        pic.inputHeight = self.height;
        pic.inputPitch = 0;
        pic.encodePicFlags = if force_keyframe {
            NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
        } else {
            0
        };
        pic.frameIdx = self.frame_idx;
        pic.inputTimeStamp = nvenc_timestamp;
        pic.inputDuration = duration_100ns.max(1) as u64;
        pic.inputBuffer = map.mappedResource;
        pic.outputBitstream = slot.bitstream;
        pic.completionEvent = if self.async_mode {
            slot.event.0
        } else {
            std::ptr::null_mut()
        };
        pic.bufferFmt = if map.mappedBufferFmt != NV_ENC_BUFFER_FORMAT_UNDEFINED {
            map.mappedBufferFmt
        } else {
            buffer_format
        };
        pic.pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
        pic.pictureType = if force_keyframe {
            NV_ENC_PIC_TYPE_IDR
        } else {
            NV_ENC_PIC_TYPE_UNKNOWN
        };

        let status = unsafe { encode_fn(self.encoder, &mut pic) };
        self.frame_idx = self.frame_idx.wrapping_add(1);
        if status == NV_ENC_ERR_NEED_MORE_INPUT {
            return Ok(false);
        }
        check_status(&self.lib.fns, self.encoder, status, "nvEncEncodePicture")?;

        if force_keyframe || pending_rfi_recovery {
            self.next_frame_is_rfi_recovery = false;
        }
        let mapped_resource = unmap_guard.disarm();
        self.pending.push_back(PendingEncode {
            slot_idx,
            mapped_resource,
            raw_tex_ptr: texture.as_raw() as usize,
            _texture: texture.clone(),
            timestamp_100ns,
            nvenc_timestamp,
            force_keyframe,
            rfi_recovery: pending_rfi_recovery,
            signaled: !self.async_mode,
        });
        self.next_slot = (self.next_slot + 1) % self.slots.len();
        Ok(true)
    }

    /// Waits for (if async and not already signaled), locks, emits, unlocks, and
    /// unmaps the oldest in-flight NVENC bitstream slot.
    pub(super) fn complete_oldest<F>(
        &mut self,
        already_signaled: bool,
        on_packet: F,
    ) -> Result<bool>
    where
        F: FnOnce(&[u8], i64, NvencFrameInfo),
    {
        let Some(front) = self.pending.pop_front() else {
            return Ok(false);
        };
        let slot_bitstream = self.slots[front.slot_idx].bitstream;
        let slot_event = self.slots[front.slot_idx].event;
        let _tex_keepalive = front._texture;
        let _unmap_guard = UnmapGuard {
            encoder: self.encoder,
            unmap_fn: self.lib.fns.nvEncUnmapInputResource,
            mapped: front.mapped_resource,
            _marker: std::marker::PhantomData,
        };

        if self.async_mode && !(already_signaled || front.signaled) {
            ensure!(
                !slot_event.is_invalid(),
                "NVENC async slot missing Win32 completion event."
            );
            let wait = unsafe { WaitForSingleObject(slot_event, ASYNC_WAIT_TIMEOUT_MS) };
            ensure!(
                wait == WAIT_OBJECT_0,
                "NVENC async completion event wait failed or timed out (wait={}).",
                wait.0
            );
        }

        let lock_fn = self
            .lib
            .fns
            .nvEncLockBitstream
            .context("NVENC missing nvEncLockBitstream.")?;
        let mut lock: NV_ENC_LOCK_BITSTREAM = unsafe { std::mem::zeroed() };
        lock.version = self.lib.versions.lock_bitstream_ver;
        lock.outputBitstream = slot_bitstream;
        check_status(
            &self.lib.fns,
            self.encoder,
            unsafe { lock_fn(self.encoder, &mut lock) },
            "nvEncLockBitstream",
        )?;
        {
            let _unlock_guard = UnlockGuard {
                encoder: self.encoder,
                unlock_fn: self.lib.fns.nvEncUnlockBitstream,
                bitstream: slot_bitstream,
                _marker: std::marker::PhantomData,
            };

            let slice = if !lock.bitstreamBufferPtr.is_null() && lock.bitstreamSizeInBytes > 0 {
                unsafe {
                    std::slice::from_raw_parts(
                        lock.bitstreamBufferPtr.cast::<u8>(),
                        lock.bitstreamSizeInBytes as usize,
                    )
                }
            } else {
                &[]
            };
            let is_idr = front.force_keyframe || lock.pictureType == NV_ENC_PIC_TYPE_IDR;
            let (seq, rfi_recovery) = if !slice.is_empty() {
                let seq = self.next_rfi_seq;
                self.next_rfi_seq = self.next_rfi_seq.wrapping_add(1);
                self.rfi_tracker
                    .record_frame(seq, front.nvenc_timestamp, is_idr);
                (seq, front.rfi_recovery && !is_idr)
            } else {
                self.rfi_tracker
                    .record_unemitted_frame(front.nvenc_timestamp, is_idr);
                (self.next_rfi_seq, false)
            };
            let out_time = i64::try_from(lock.outputTimeStamp).unwrap_or(front.timestamp_100ns);
            let info = NvencFrameInfo {
                bytes: slice.len(),
                pic_type: lock.pictureType,
                avg_qp: lock.frameAvgQP,
                intra_mb: lock.intraMBCount,
                inter_mb: lock.interMBCount,
                seq,
                nvenc_timestamp: front.nvenc_timestamp,
                rfi_recovery,
            };
            on_packet(slice, out_time, info);
        }
        drop(_unmap_guard);
        drop(_tex_keepalive);
        Ok(true)
    }

    #[cfg(test)]
    pub(super) fn encode_texture<F>(
        &mut self,
        texture: &ID3D11Texture2D,
        dxgi_format: i32,
        timestamp_100ns: i64,
        duration_100ns: i64,
        force_keyframe: bool,
        on_packet: F,
    ) -> Result<()>
    where
        F: FnOnce(&[u8], i64, NvencFrameInfo),
    {
        if !self.can_submit() {
            self.drain_pending_discard();
        }
        if self.submit_texture(
            texture,
            dxgi_format,
            timestamp_100ns,
            duration_100ns,
            force_keyframe,
        )? {
            let _ = self.complete_oldest(false, on_packet)?;
        }
        Ok(())
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        // Strict NVENC teardown order:
        // 1. Drain/unmap in-flight frames + unregister D3D11 input surfaces
        // 2. UnregisterAsyncEvent + CloseHandle + DestroyBitstreamBuffer
        // 3. DestroyEncoder
        // 4. (Field drops) _device -> NvencLibrary::drop (FreeLibrary)
        self.clear_registered_surfaces();
        destroy_bitstream_slots(
            &self.lib.fns,
            self.lib.versions,
            self.encoder,
            &mut self.slots,
        );
        if !self.encoder.is_null()
            && let Some(destroy) = self.lib.fns.nvEncDestroyEncoder
        {
            let _ = unsafe { destroy(self.encoder) };
            self.encoder = std::ptr::null_mut();
        }
    }
}
