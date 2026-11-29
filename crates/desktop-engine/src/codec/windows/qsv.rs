//! Direct Intel Quick Sync Video (oneVPL 2.x / Media SDK 1.x) runtime loader &
//! zero-copy D3D11 hardware video encoder.
//!
//! Dynamically loads `libvpl.dll` / `libmfx64-gen.dll` / `libmfxhw64.dll` via
//! `LoadLibraryW` / `GetProcAddress` with zero build-time Intel SDK dependencies
//! and zero impact on NVIDIA or AMD systems. Wraps `ID3D11Texture2D` surfaces
//! (NV12 8-bit SDR and P010 10-bit HDR) zero-copy through `mfxFrameAllocator`
//! (`mfxHDLPair`) and configures ultra-low-latency streaming (`AsyncDepth=1`,
//! `GopRefDist=1`, `LowDelayBRC=ON`, live `MFXVideoENCODE_Reset` bitrate updates,
//! and per-frame forced IDR via `mfxEncodeCtrl`).

use std::{
    collections::HashMap,
    ffi::c_void,
    ptr, thread,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail, ensure};
use remoters_core::video::{Codec, nal_units, obu};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::{
    Direct3D11::{D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT},
    Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
};
use windows_core::Interface;

use super::{common::DXGI_FORMAT_P010, qsv_ffi::*};

const D3D11_BIND_DECODER_BIT: u32 = 0x200;
const DXGI_FORMAT_P8_LOCAL: DXGI_FORMAT = DXGI_FORMAT(113);

const QSV_SYNC_TIMEOUT_MS: u32 = 5_000;
const QSV_BUSY_RETRY_SLEEP_US: u64 = 500;
const QSV_INITIAL_BITSTREAM_BYTES: usize = 4 * 1024 * 1024;
const QSV_MAX_BITSTREAM_BYTES: usize = 16 * 1024 * 1024;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
}

fn check_mfx(status: MfxStatus, op: &str) -> Result<()> {
    if mfx_succeeded(status) {
        Ok(())
    } else {
        bail!("{op} failed: {} ({status})", mfx_status_name(status));
    }
}

fn codec_to_mfx(codec: Codec) -> u32 {
    match codec {
        Codec::H264 => MFX_CODEC_AVC,
        Codec::Hevc => MFX_CODEC_HEVC,
        Codec::Av1 => MFX_CODEC_AV1,
    }
}

// ---------------------------------------------------------------------------
// Dynamic Runtime Loader (`libvpl.dll` -> `libmfx64-gen.dll` -> `libmfxhw64.dll`)
// ---------------------------------------------------------------------------

struct VplDispatchApi {
    load: MFXLoadFn,
    unload: MFXUnloadFn,
    create_config: MFXCreateConfigFn,
    set_config_filter_property: MFXSetConfigFilterPropertyFn,
    create_session: MFXCreateSessionFn,
}

struct QsvApi {
    vpl: Option<VplDispatchApi>,
    init_ex: Option<MFXInitExFn>,
    close: MFXCloseFn,
    query_impl: MFXQueryIMPLFn,
    query_version: MFXQueryVersionFn,
    set_handle: MFXVideoCORE_SetHandleFn,
    set_frame_allocator: MFXVideoCORE_SetFrameAllocatorFn,
    sync_operation: MFXVideoCORE_SyncOperationFn,
    encode_query: MFXVideoENCODE_QueryFn,
    encode_query_io_surf: MFXVideoENCODE_QueryIOSurfFn,
    encode_init: MFXVideoENCODE_InitFn,
    encode_reset: MFXVideoENCODE_ResetFn,
    encode_close: MFXVideoENCODE_CloseFn,
    encode_get_video_param: MFXVideoENCODE_GetVideoParamFn,
    encode_frame_async: MFXVideoENCODE_EncodeFrameAsyncFn,
}

struct QsvLibrary {
    module: *mut c_void,
    dll_name: &'static str,
    api: QsvApi,
}

unsafe fn load_opt_sym<T: Copy>(module: *mut c_void, name: &[u8]) -> Option<T> {
    let raw = unsafe { GetProcAddress(module, name.as_ptr()) };
    if raw.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy(&raw) })
    }
}

unsafe fn load_req_sym<T: Copy>(module: *mut c_void, dll: &str, name: &[u8]) -> Result<T> {
    unsafe { load_opt_sym(module, name) }.ok_or_else(|| {
        let label = std::str::from_utf8(name)
            .unwrap_or("?")
            .trim_end_matches('\0');
        anyhow!("{dll} missing required export {label}")
    })
}

impl QsvLibrary {
    fn load() -> Result<Self> {
        let mut errors = Vec::new();
        for &dll in QSV_RUNTIME_DLLS {
            let mut wide: Vec<u16> = dll.encode_utf16().collect();
            wide.push(0);
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if module.is_null() {
                errors.push(format!("{dll}: not found"));
                continue;
            }
            match Self::resolve_api(module, dll) {
                Ok(api) => {
                    return Ok(Self {
                        module,
                        dll_name: dll,
                        api,
                    });
                }
                Err(err) => {
                    unsafe { FreeLibrary(module) };
                    errors.push(format!("{dll}: {err:#}"));
                }
            }
        }
        bail!(
            "Intel oneVPL / Media SDK runtime unavailable ({}).",
            errors.join("; ")
        );
    }

    fn resolve_api(module: *mut c_void, dll: &str) -> Result<QsvApi> {
        let vpl = unsafe {
            match (
                load_opt_sym::<MFXLoadFn>(module, b"MFXLoad\0"),
                load_opt_sym::<MFXUnloadFn>(module, b"MFXUnload\0"),
                load_opt_sym::<MFXCreateConfigFn>(module, b"MFXCreateConfig\0"),
                load_opt_sym::<MFXSetConfigFilterPropertyFn>(
                    module,
                    b"MFXSetConfigFilterProperty\0",
                ),
                load_opt_sym::<MFXCreateSessionFn>(module, b"MFXCreateSession\0"),
            ) {
                (
                    Some(load),
                    Some(unload),
                    Some(create_config),
                    Some(set_config_filter_property),
                    Some(create_session),
                ) => Some(VplDispatchApi {
                    load,
                    unload,
                    create_config,
                    set_config_filter_property,
                    create_session,
                }),
                _ => None,
            }
        };
        let init_ex: Option<MFXInitExFn> = unsafe { load_opt_sym(module, b"MFXInitEx\0") };
        ensure!(
            vpl.is_some() || init_ex.is_some(),
            "{dll} exposes neither oneVPL 2.x (MFXLoad/MFXCreateSession) nor MFXInitEx"
        );

        let api = unsafe {
            QsvApi {
                vpl,
                init_ex,
                close: load_req_sym(module, dll, b"MFXClose\0")?,
                query_impl: load_req_sym(module, dll, b"MFXQueryIMPL\0")?,
                query_version: load_req_sym(module, dll, b"MFXQueryVersion\0")?,
                set_handle: load_req_sym(module, dll, b"MFXVideoCORE_SetHandle\0")?,
                set_frame_allocator: load_req_sym(
                    module,
                    dll,
                    b"MFXVideoCORE_SetFrameAllocator\0",
                )?,
                sync_operation: load_req_sym(module, dll, b"MFXVideoCORE_SyncOperation\0")?,
                encode_query: load_req_sym(module, dll, b"MFXVideoENCODE_Query\0")?,
                encode_query_io_surf: load_req_sym(module, dll, b"MFXVideoENCODE_QueryIOSurf\0")?,
                encode_init: load_req_sym(module, dll, b"MFXVideoENCODE_Init\0")?,
                encode_reset: load_req_sym(module, dll, b"MFXVideoENCODE_Reset\0")?,
                encode_close: load_req_sym(module, dll, b"MFXVideoENCODE_Close\0")?,
                encode_get_video_param: load_req_sym(
                    module,
                    dll,
                    b"MFXVideoENCODE_GetVideoParam\0",
                )?,
                encode_frame_async: load_req_sym(
                    module,
                    dll,
                    b"MFXVideoENCODE_EncodeFrameAsync\0",
                )?,
            }
        };
        Ok(api)
    }

    fn open_hardware_session(&self, codec_id: Option<u32>) -> Result<QsvSession> {
        // 1. Prefer oneVPL 2.x dispatcher (`MFXLoad` + `MFXCreateSession`).
        if let Some(vpl) = &self.api.vpl
            && let Ok(session) = self.open_vpl2_session(vpl, codec_id)
        {
            return Ok(session);
        }

        // 2. Fallback to Media SDK 1.x / direct runtime `MFXInitEx`.
        if let Some(init_ex) = self.api.init_ex {
            for impl_req in [
                MFX_IMPL_HARDWARE_ANY | MFX_IMPL_VIA_D3D11,
                MFX_IMPL_HARDWARE | MFX_IMPL_VIA_D3D11,
            ] {
                let mut par = mfxInitParam::default();
                par.Implementation = impl_req;
                par.Version = MFX_MIN_API_VERSION;
                let mut session: MfxSession = ptr::null_mut();
                let status = unsafe { init_ex(par, &mut session) };
                if mfx_succeeded(status) && !session.is_null() {
                    return self.finalize_session(ptr::null_mut(), session);
                }
            }
        }

        bail!(
            "No Intel Quick Sync hardware D3D11 session available via {}.",
            self.dll_name
        )
    }

    fn open_vpl2_session(&self, vpl: &VplDispatchApi, codec_id: Option<u32>) -> Result<QsvSession> {
        let loader = unsafe { (vpl.load)() };
        ensure!(!loader.is_null(), "MFXLoad returned null loader.");

        let attempt = (|| -> Result<MfxSession> {
            let set_filter = |name: &[u8], val: u32| -> Result<()> {
                let cfg = unsafe { (vpl.create_config)(loader) };
                ensure!(!cfg.is_null(), "MFXCreateConfig returned null.");
                let st = unsafe {
                    (vpl.set_config_filter_property)(cfg, name.as_ptr(), mfxVariant::from_u32(val))
                };
                check_mfx(st, "MFXSetConfigFilterProperty")
            };

            let _ = set_filter(b"mfxImplDescription.Impl\0", MFX_IMPL_TYPE_HARDWARE);
            let _ = set_filter(
                b"mfxImplDescription.AccelerationMode\0",
                MFX_ACCEL_MODE_VIA_D3D11,
            );
            if let Some(fourcc) = codec_id {
                let _ = set_filter(
                    b"mfxImplDescription.mfxEncoderDescription.encoder.CodecID\0",
                    fourcc,
                );
            }

            for idx in 0u32..8 {
                let mut session: MfxSession = ptr::null_mut();
                let status = unsafe { (vpl.create_session)(loader, idx, &mut session) };
                if status == MFX_ERR_NOT_FOUND {
                    break;
                }
                if mfx_succeeded(status) && !session.is_null() {
                    return Ok(session);
                }
            }
            bail!("oneVPL MFXCreateSession found no hardware D3D11 implementation")
        })();

        match attempt {
            Ok(session) => self.finalize_session(loader, session),
            Err(err) => {
                unsafe { (vpl.unload)(loader) };
                Err(err)
            }
        }
    }

    fn finalize_session(&self, loader: MfxLoader, session: MfxSession) -> Result<QsvSession> {
        let cleanup = |loader: MfxLoader, session: MfxSession| {
            if !session.is_null() {
                unsafe { (self.api.close)(session) };
            }
            if !loader.is_null()
                && let Some(vpl) = &self.api.vpl
            {
                unsafe { (vpl.unload)(loader) };
            }
        };

        let mut actual_impl: MfxImpl = 0;
        let st = unsafe { (self.api.query_impl)(session, &mut actual_impl) };
        if !mfx_succeeded(st) {
            cleanup(loader, session);
            bail!("MFXQueryIMPL failed: {} ({st})", mfx_status_name(st));
        }
        if (actual_impl & MFX_IMPL_BASE_MASK) == MFX_IMPL_SOFTWARE {
            cleanup(loader, session);
            bail!("Refusing software QSV implementation (impl=0x{actual_impl:x}).");
        }

        let mut reported = mfxVersion::default();
        let st = unsafe { (self.api.query_version)(session, &mut reported) };
        if !mfx_succeeded(st) {
            cleanup(loader, session);
            bail!("MFXQueryVersion failed: {} ({st})", mfx_status_name(st));
        }
        let Some(api_version) = QsvApiVersion::negotiate(reported) else {
            cleanup(loader, session);
            bail!(
                "Intel QSV API version {} is older than required 1.16.",
                reported.display_string()
            );
        };

        Ok(QsvSession {
            loader,
            session,
            api_version,
            close_fn: self.api.close,
            unload_fn: self.api.vpl.as_ref().map(|v| v.unload),
        })
    }
}

impl Drop for QsvLibrary {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe { FreeLibrary(self.module) };
            self.module = ptr::null_mut();
        }
    }
}

struct QsvSession {
    loader: MfxLoader,
    session: MfxSession,
    api_version: QsvApiVersion,
    close_fn: MFXCloseFn,
    unload_fn: Option<MFXUnloadFn>,
}

impl Drop for QsvSession {
    fn drop(&mut self) {
        if !self.session.is_null() {
            unsafe { (self.close_fn)(self.session) };
            self.session = ptr::null_mut();
        }
        if !self.loader.is_null()
            && let Some(unload) = self.unload_fn
        {
            unsafe { unload(self.loader) };
            self.loader = ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-Copy D3D11 `mfxFrameAllocator` (Internal Recon Surfaces + External Input)
// ---------------------------------------------------------------------------

#[repr(C)]
struct QsvD3D11Mid {
    texture: *mut c_void,
    subresource: usize,
}

struct InternalD3D11Pool {
    _texture: ID3D11Texture2D,
    _entries: Vec<Box<QsvD3D11Mid>>,
    mids: Vec<MfxMemId>,
}

struct D3D11AllocatorState {
    device: ID3D11Device,
    pools: Vec<InternalD3D11Pool>,
}

impl D3D11AllocatorState {
    fn alloc_internal(
        &mut self,
        request: &mfxFrameAllocRequest,
        response: &mut mfxFrameAllocResponse,
    ) -> MfxStatus {
        let num_frames = usize::from(request.NumFrameSuggested.max(request.NumFrameMin).max(1));
        let (dxgi_format, bind_flags) = match request.Info.FourCC {
            MFX_FOURCC_NV12 => (
                DXGI_FORMAT_NV12,
                D3D11_BIND_DECODER_BIT | (D3D11_BIND_SHADER_RESOURCE.0 as u32),
            ),
            MFX_FOURCC_P010 => (
                DXGI_FORMAT_P010,
                D3D11_BIND_DECODER_BIT | (D3D11_BIND_SHADER_RESOURCE.0 as u32),
            ),
            MFX_FOURCC_P8 => (DXGI_FORMAT_P8_LOCAL, 0u32),
            _ => (
                DXGI_FORMAT_NV12,
                D3D11_BIND_DECODER_BIT | (D3D11_BIND_SHADER_RESOURCE.0 as u32),
            ),
        };
        let width = u32::from(request.Info.Width).max(16);
        let height = u32::from(request.Info.Height).max(16);

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: num_frames as u32,
            Format: DXGI_FORMAT(dxgi_format.0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind_flags,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };

        let mut texture: Option<ID3D11Texture2D> = None;
        let hr = unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture)) };
        let Some(texture) = hr.ok().and(texture) else {
            return MFX_ERR_MEMORY_ALLOC;
        };

        let raw_tex = texture.as_raw();
        let mut entries = Vec::with_capacity(num_frames);
        let mut mids = Vec::with_capacity(num_frames);
        for subresource in 0..num_frames {
            let mut boxed = Box::new(QsvD3D11Mid {
                texture: raw_tex,
                subresource,
            });
            mids.push((&mut *boxed as *mut QsvD3D11Mid).cast::<c_void>());
            entries.push(boxed);
        }

        let mids_ptr = mids.as_mut_ptr();
        self.pools.push(InternalD3D11Pool {
            _texture: texture,
            _entries: entries,
            mids,
        });

        response.AllocId = request.AllocId;
        response.mids = mids_ptr;
        response.NumFrameActual = num_frames as u16;
        MFX_ERR_NONE
    }

    fn free_internal(&mut self, response: &mut mfxFrameAllocResponse) -> MfxStatus {
        if response.mids.is_null() {
            return MFX_ERR_NONE;
        }
        let target = response.mids;
        if let Some(pos) = self.pools.iter().position(|p| p.mids.as_ptr() == target) {
            self.pools.swap_remove(pos);
        }
        response.mids = ptr::null_mut();
        response.NumFrameActual = 0;
        MFX_ERR_NONE
    }
}

unsafe extern "C" fn qsv_alloc_cb(
    pthis: MfxHdl,
    request: *mut mfxFrameAllocRequest,
    response: *mut mfxFrameAllocResponse,
) -> MfxStatus {
    if pthis.is_null() || request.is_null() || response.is_null() {
        return MFX_ERR_NULL_PTR;
    }
    let state = unsafe { &mut *(pthis as *mut D3D11AllocatorState) };
    let req = unsafe { &*request };
    let resp = unsafe { &mut *response };
    state.alloc_internal(req, resp)
}

unsafe extern "C" fn qsv_lock_cb(
    _pthis: MfxHdl,
    _mid: MfxMemId,
    _ptr: *mut mfxFrameData,
) -> MfxStatus {
    MFX_ERR_UNSUPPORTED
}

unsafe extern "C" fn qsv_unlock_cb(
    _pthis: MfxHdl,
    _mid: MfxMemId,
    _ptr: *mut mfxFrameData,
) -> MfxStatus {
    MFX_ERR_UNSUPPORTED
}

unsafe extern "C" fn qsv_get_hdl_cb(
    _pthis: MfxHdl,
    mid: MfxMemId,
    handle: *mut MfxHdl,
) -> MfxStatus {
    if mid.is_null() || handle.is_null() {
        return MFX_ERR_NULL_PTR;
    }
    let entry = unsafe { &*(mid as *const QsvD3D11Mid) };
    let pair = unsafe { &mut *(handle as *mut mfxHDLPair) };
    pair.first = entry.texture;
    pair.second = entry.subresource as MfxHdl;
    MFX_ERR_NONE
}

unsafe extern "C" fn qsv_free_cb(pthis: MfxHdl, response: *mut mfxFrameAllocResponse) -> MfxStatus {
    if pthis.is_null() || response.is_null() {
        return MFX_ERR_NULL_PTR;
    }
    let state = unsafe { &mut *(pthis as *mut D3D11AllocatorState) };
    let resp = unsafe { &mut *response };
    state.free_internal(resp)
}

// ---------------------------------------------------------------------------
// Parameter Builder & Extradata Helpers
// ---------------------------------------------------------------------------

fn build_frame_info(width: u32, height: u32, fps: u32, use_p010: bool) -> mfxFrameInfo {
    let mut info = mfxFrameInfo::default();
    info.FourCC = if use_p010 {
        MFX_FOURCC_P010
    } else {
        MFX_FOURCC_NV12
    };
    info.ChromaFormat = MFX_CHROMAFORMAT_YUV420;
    info.PicStruct = MFX_PICSTRUCT_PROGRESSIVE;
    info.Width = qsv_align16(width);
    info.Height = qsv_align16(height);
    info.CropX = 0;
    info.CropY = 0;
    info.CropW = width.min(u32::from(u16::MAX)) as u16;
    info.CropH = height.min(u32::from(u16::MAX)) as u16;
    info.FrameRateExtN = fps.max(1);
    info.FrameRateExtD = 1;
    info.AspectRatioW = 1;
    info.AspectRatioH = 1;
    if use_p010 {
        info.BitDepthLuma = 10;
        info.BitDepthChroma = 10;
        info.Shift = 1;
    } else {
        info.BitDepthLuma = 8;
        info.BitDepthChroma = 8;
        info.Shift = 0;
    }
    info
}

fn build_video_param(
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    use_p010: bool,
    preset: QsvTargetUsage,
    rc_mode: QsvRateControlMode,
    low_power: u16,
) -> (mfxVideoParam, QsvBrcParams) {
    let brc = compute_qsv_brc_params(bitrate, fps, rc_mode);
    let mut par = mfxVideoParam::default();
    par.AsyncDepth = 1;
    par.IOPattern = MFX_IOPATTERN_IN_VIDEO_MEMORY;
    par.mfx.CodecId = codec_to_mfx(codec);
    par.mfx.CodecProfile = match (codec, use_p010) {
        (Codec::H264, _) => MFX_PROFILE_AVC_HIGH,
        (Codec::Hevc, true) => MFX_PROFILE_HEVC_MAIN10,
        (Codec::Hevc, false) => MFX_PROFILE_HEVC_MAIN,
        (Codec::Av1, _) => MFX_PROFILE_AV1_MAIN,
    };
    par.mfx.TargetUsage = preset.as_mfx();
    par.mfx.LowPower = low_power;
    par.mfx.FrameInfo = build_frame_info(width, height, fps, use_p010);
    par.mfx.GopPicSize = fps.saturating_mul(60).clamp(60, 10_000) as u16;
    par.mfx.GopRefDist = 1; // Zero B-frames for minimum interactive latency.
    par.mfx.GopOptFlag = MFX_GOP_CLOSED | MFX_GOP_STRICT;
    par.mfx.IdrInterval = if codec == Codec::Hevc { 1 } else { 0 };
    par.mfx.NumRefFrame = 1;
    par.mfx.RateControlMethod = rc_mode.as_mfx();
    par.mfx.BRCParamMultiplier = brc.multiplier;
    par.mfx.TargetKbps = brc.target_kbps;
    par.mfx.MaxKbps = brc.max_kbps;
    par.mfx.BufferSizeInKB = brc.buffer_size_kb;
    par.mfx.InitialDelayInKB = brc.initial_delay_kb;
    (par, brc)
}

struct QsvExtBuffers {
    co: mfxExtCodingOption,
    co2: mfxExtCodingOption2,
    co3: mfxExtCodingOption3,
    vsi: mfxExtVideoSignalInfo,
    ptrs: [*mut mfxExtBuffer; 4],
    count: usize,
}

impl QsvExtBuffers {
    fn new(codec: Codec, hdr: bool, use_p010: bool) -> Self {
        let mut co = mfxExtCodingOption::default();
        co.MaxDecFrameBuffering = 1;
        co.AUDelimiter = MFX_CODINGOPTION_OFF;
        co.PicTimingSEI = MFX_CODINGOPTION_OFF;
        co.NalHrdConformance = MFX_CODINGOPTION_OFF;
        co.VuiNalHrdParameters = MFX_CODINGOPTION_OFF;

        let mut co2 = mfxExtCodingOption2::default();
        co2.LookAheadDepth = 0;
        co2.BRefType = MFX_B_REF_OFF;
        if codec == Codec::H264 {
            co2.RepeatPPS = MFX_CODINGOPTION_ON;
        }

        let mut co3 = mfxExtCodingOption3::default();
        co3.LowDelayBRC = MFX_CODINGOPTION_ON;
        co3.ScenarioInfo = MFX_SCENARIO_REMOTE_GAMING;
        if codec == Codec::Hevc {
            co3.GPB = MFX_CODINGOPTION_OFF;
        }
        if use_p010 {
            co3.TargetChromaFormatPlus1 = MFX_CHROMAFORMAT_YUV420 + 1;
            co3.TargetBitDepthLuma = 10;
            co3.TargetBitDepthChroma = 10;
        }

        let mut vsi = mfxExtVideoSignalInfo::default();
        vsi.VideoFormat = 5; // Unspecified
        vsi.VideoFullRange = 0; // Studio/TV limited range matching SurfaceConverter
        vsi.ColourDescriptionPresent = 1;
        if hdr && use_p010 {
            vsi.ColourPrimaries = 9; // BT.2020
            vsi.TransferCharacteristics = 16; // SMPTE ST 2084 (PQ)
            vsi.MatrixCoefficients = 9; // BT.2020 NCL
        } else {
            vsi.ColourPrimaries = 1; // BT.709
            vsi.TransferCharacteristics = 1; // BT.709
            vsi.MatrixCoefficients = 1; // BT.709
        }

        Self {
            co,
            co2,
            co3,
            vsi,
            ptrs: [ptr::null_mut(); 4],
            count: 0,
        }
    }

    fn bind_to(&mut self, par: &mut mfxVideoParam, codec: Codec, minimal: bool) {
        self.count = 0;
        if !minimal {
            match codec {
                Codec::H264 | Codec::Hevc => {
                    self.ptrs[self.count] =
                        (&mut self.co as *mut mfxExtCodingOption).cast::<mfxExtBuffer>();
                    self.count += 1;
                    self.ptrs[self.count] =
                        (&mut self.co2 as *mut mfxExtCodingOption2).cast::<mfxExtBuffer>();
                    self.count += 1;
                    self.ptrs[self.count] =
                        (&mut self.co3 as *mut mfxExtCodingOption3).cast::<mfxExtBuffer>();
                    self.count += 1;
                    self.ptrs[self.count] =
                        (&mut self.vsi as *mut mfxExtVideoSignalInfo).cast::<mfxExtBuffer>();
                    self.count += 1;
                }
                Codec::Av1 => {
                    self.ptrs[self.count] =
                        (&mut self.co3 as *mut mfxExtCodingOption3).cast::<mfxExtBuffer>();
                    self.count += 1;
                }
            }
        } else {
            self.ptrs[self.count] =
                (&mut self.co3 as *mut mfxExtCodingOption3).cast::<mfxExtBuffer>();
            self.count += 1;
        }
        par.ExtParam = self.ptrs.as_mut_ptr();
        par.NumExtParam = self.count as u16;
    }

    fn clear_from(par: &mut mfxVideoParam) {
        par.ExtParam = ptr::null_mut();
        par.NumExtParam = 0;
    }
}

fn query_extradata(lib: &QsvLibrary, session: MfxSession, codec: Codec) -> Vec<u8> {
    if codec == Codec::Av1 {
        return Vec::new();
    }
    let mut sps = [0u8; 512];
    let mut pps = [0u8; 512];
    let mut vps = [0u8; 512];

    let mut sps_pps = mfxExtCodingOptionSPSPPS::default();
    sps_pps.SPSBuffer = sps.as_mut_ptr();
    sps_pps.SPSBufSize = sps.len() as u16;
    sps_pps.PPSBuffer = pps.as_mut_ptr();
    sps_pps.PPSBufSize = pps.len() as u16;

    let mut vps_buf = mfxExtCodingOptionVPS::default();
    vps_buf.VPSBuffer = vps.as_mut_ptr();
    vps_buf.VPSBufSize = vps.len() as u16;

    let mut ext_ptrs: [*mut mfxExtBuffer; 2] = [ptr::null_mut(); 2];
    let mut ext_count = 0usize;
    if codec == Codec::Hevc {
        ext_ptrs[ext_count] = (&mut vps_buf as *mut mfxExtCodingOptionVPS).cast::<mfxExtBuffer>();
        ext_count += 1;
    }
    ext_ptrs[ext_count] = (&mut sps_pps as *mut mfxExtCodingOptionSPSPPS).cast::<mfxExtBuffer>();
    ext_count += 1;

    let mut par = mfxVideoParam::default();
    par.ExtParam = ext_ptrs.as_mut_ptr();
    par.NumExtParam = ext_count as u16;

    let status = unsafe { (lib.api.encode_get_video_param)(session, &mut par) };
    if !mfx_succeeded(status) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if codec == Codec::Hevc && vps_buf.VPSBufSize > 0 {
        let len = usize::from(vps_buf.VPSBufSize).min(vps.len());
        out.extend_from_slice(&vps[..len]);
    }
    if sps_pps.SPSBufSize > 0 {
        let len = usize::from(sps_pps.SPSBufSize).min(sps.len());
        out.extend_from_slice(&sps[..len]);
    }
    if sps_pps.PPSBufSize > 0 {
        let len = usize::from(sps_pps.PPSBufSize).min(pps.len());
        out.extend_from_slice(&pps[..len]);
    }
    out
}

fn maybe_prepend_extradata<'a>(
    codec: Codec,
    raw: &'a [u8],
    extradata: &[u8],
    is_keyframe: bool,
    scratch: &'a mut Vec<u8>,
) -> &'a [u8] {
    if !is_keyframe || extradata.is_empty() || raw.is_empty() {
        return raw;
    }
    let has_inband_headers = match codec {
        Codec::H264 => {
            let mut has_sps = false;
            let mut has_pps = false;
            for nalu in nal_units(raw) {
                if let Some(&hdr) = nalu.first() {
                    match hdr & 0x1f {
                        7 => has_sps = true,
                        8 => has_pps = true,
                        _ => {}
                    }
                }
            }
            has_sps && has_pps
        }
        Codec::Hevc => {
            let mut has_vps = false;
            let mut has_sps = false;
            let mut has_pps = false;
            for nalu in nal_units(raw) {
                if let Some(&hdr) = nalu.first() {
                    match (hdr >> 1) & 0x3f {
                        32 => has_vps = true,
                        33 => has_sps = true,
                        34 => has_pps = true,
                        _ => {}
                    }
                }
            }
            has_vps && has_sps && has_pps
        }
        Codec::Av1 => obu::extract_sequence_header(raw).is_some(),
    };
    if has_inband_headers {
        return raw;
    }
    scratch.clear();
    scratch.reserve(extradata.len() + raw.len());
    scratch.extend_from_slice(extradata);
    scratch.extend_from_slice(raw);
    scratch.as_slice()
}

// ---------------------------------------------------------------------------
// Public Probe Helper
// ---------------------------------------------------------------------------

/// Probes whether Intel Quick Sync hardware encoding is supported for `codec`
/// on the provided D3D11 device without allocating a full encode pipeline.
pub(super) fn probe_codec_support(device: &ID3D11Device, codec: Codec) -> bool {
    let Ok(lib) = QsvLibrary::load() else {
        return false;
    };
    let codec_id = codec_to_mfx(codec);
    let Ok(session) = lib.open_hardware_session(Some(codec_id)) else {
        return false;
    };
    if codec == Codec::Av1 && !session.api_version.supports_av1 {
        return false;
    }
    let st =
        unsafe { (lib.api.set_handle)(session.session, MFX_HANDLE_D3D11_DEVICE, device.as_raw()) };
    if !mfx_succeeded(st) {
        return false;
    }

    for low_power in [MFX_CODINGOPTION_ON, MFX_CODINGOPTION_UNKNOWN] {
        let (mut in_par, _) = build_video_param(
            codec,
            1920,
            1080,
            60,
            20_000_000,
            false,
            QsvTargetUsage::Speed,
            QsvRateControlMode::Cbr,
            low_power,
        );
        let mut out_par = in_par;
        let query_st =
            unsafe { (lib.api.encode_query)(session.session, &mut in_par, &mut out_par) };
        if mfx_succeeded(query_st) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Direct Intel QSV D3D11 Hardware Encoder
// ---------------------------------------------------------------------------

pub(super) struct QsvEncoder {
    // Field drop order is significant: session closes BEFORE allocator/textures/library drop.
    encode_initialized: bool,
    session: QsvSession,
    _allocator_state: Box<D3D11AllocatorState>,
    _allocator_vtable: Box<mfxFrameAllocator>,
    registered_inputs: HashMap<usize, (ID3D11Texture2D, Box<QsvD3D11Mid>)>,
    _device: ID3D11Device,
    lib: QsvLibrary,
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    use_p010: bool,
    rc_mode: QsvRateControlMode,
    active_param: mfxVideoParam,
    ext_buffers: Box<QsvExtBuffers>,
    use_ext_buffers: Option<bool>, // None = no ext, Some(false) = full, Some(true) = minimal
    bitstream_buf: Vec<u8>,
    extradata: Vec<u8>,
    packet_scratch: Vec<u8>,
    config_summary: QsvConfigSummary,
}

impl Drop for QsvEncoder {
    fn drop(&mut self) {
        if self.encode_initialized && !self.session.session.is_null() {
            unsafe { (self.lib.api.encode_close)(self.session.session) };
            self.encode_initialized = false;
        }
        self.registered_inputs.clear();
    }
}

impl QsvEncoder {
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
        let lib = QsvLibrary::load()?;
        let codec_id = codec_to_mfx(codec);
        let session = lib.open_hardware_session(Some(codec_id))?;

        if codec == Codec::Av1 && !session.api_version.supports_av1 {
            bail!(
                "Intel QSV AV1 encoding requires oneVPL 2.5+ (detected {}).",
                session.api_version.display_string()
            );
        }

        let st = unsafe {
            (lib.api.set_handle)(session.session, MFX_HANDLE_D3D11_DEVICE, device.as_raw())
        };
        check_mfx(st, "MFXVideoCORE_SetHandle(D3D11_DEVICE)")?;

        let mut allocator_state = Box::new(D3D11AllocatorState {
            device: device.clone(),
            pools: Vec::new(),
        });
        let mut allocator_vtable = Box::new(mfxFrameAllocator {
            reserved: [0; 4],
            pthis: (&mut *allocator_state as *mut D3D11AllocatorState).cast::<c_void>(),
            Alloc: Some(qsv_alloc_cb),
            Lock: Some(qsv_lock_cb),
            Unlock: Some(qsv_unlock_cb),
            GetHDL: Some(qsv_get_hdl_cb),
            Free: Some(qsv_free_cb),
        });
        let st = unsafe { (lib.api.set_frame_allocator)(session.session, &mut *allocator_vtable) };
        check_mfx(st, "MFXVideoCORE_SetFrameAllocator")?;

        let preset = env_qsv_preset();
        let rc_mode = env_qsv_rc_mode();
        let prefer_low_power = env_qsv_low_power();
        let want_p010 =
            hdr && matches!(codec, Codec::Hevc | Codec::Av1) && session.api_version.supports_p010;

        let p010_attempts: &[bool] = if want_p010 { &[true, false] } else { &[false] };
        let low_power_attempts: &[u16] = if prefer_low_power {
            &[MFX_CODINGOPTION_ON, MFX_CODINGOPTION_UNKNOWN]
        } else {
            &[MFX_CODINGOPTION_OFF, MFX_CODINGOPTION_UNKNOWN]
        };
        let ext_modes: &[Option<bool>] = &[Some(false), Some(true), None];

        let mut selected: Option<(
            mfxVideoParam,
            QsvBrcParams,
            Box<QsvExtBuffers>,
            Option<bool>,
            bool,
            bool,
        )> = None;
        let mut last_err = String::new();

        'outer: for &use_p010 in p010_attempts {
            for &low_power in low_power_attempts {
                for &ext_mode in ext_modes {
                    let (mut par, brc) = build_video_param(
                        codec, width, height, fps, bitrate, use_p010, preset, rc_mode, low_power,
                    );
                    let mut ext = Box::new(QsvExtBuffers::new(codec, hdr, use_p010));
                    match ext_mode {
                        Some(minimal) => ext.bind_to(&mut par, codec, minimal),
                        None => QsvExtBuffers::clear_from(&mut par),
                    }

                    // Query IO surface requirements (also validates parameter support).
                    let mut req = mfxFrameAllocRequest::default();
                    let _ = unsafe {
                        (lib.api.encode_query_io_surf)(session.session, &mut par, &mut req)
                    };

                    let init_st = unsafe { (lib.api.encode_init)(session.session, &mut par) };
                    if mfx_succeeded(init_st) {
                        selected = Some((
                            par,
                            brc,
                            ext,
                            ext_mode,
                            use_p010,
                            low_power == MFX_CODINGOPTION_ON,
                        ));
                        break 'outer;
                    }
                    last_err = format!(
                        "MFXVideoENCODE_Init(codec={codec:?}, p010={use_p010}, low_power={low_power}, ext={ext_mode:?}): {} ({init_st})",
                        mfx_status_name(init_st)
                    );
                }
            }
        }

        let Some((active_param, brc, ext_buffers, use_ext_buffers, use_p010, low_power_active)) =
            selected
        else {
            bail!("Intel QSV encoder initialization failed ({last_err}).");
        };

        let extradata = query_extradata(&lib, session.session, codec);
        let summary = QsvConfigSummary {
            api_version: session.api_version.display_string(),
            runtime_dll: lib.dll_name,
            preset: preset.name(),
            rc_mode: rc_mode.name(),
            multipass: "off",
            vbv_kb: brc.effective_vbv_kb,
            intra_refresh: false,
            p010: use_p010,
            low_power: low_power_active,
        };

        if log_enabled {
            eprintln!(
                "[remoters:qsv] initialized dll={} api={} codec={codec:?} {}x{}@{} preset={} rc={} p010={} low_power={} vbv={}KiB extradata={}B",
                summary.runtime_dll,
                summary.api_version,
                width,
                height,
                fps,
                summary.preset,
                summary.rc_mode,
                summary.p010,
                summary.low_power,
                summary.vbv_kb,
                extradata.len(),
            );
        }

        Ok(Self {
            encode_initialized: true,
            session,
            _allocator_state: allocator_state,
            _allocator_vtable: allocator_vtable,
            registered_inputs: HashMap::with_capacity(8),
            _device: device.clone(),
            lib,
            codec,
            width,
            height,
            fps,
            use_p010,
            rc_mode,
            active_param,
            ext_buffers,
            use_ext_buffers,
            bitstream_buf: vec![0u8; QSV_INITIAL_BITSTREAM_BYTES],
            extradata,
            packet_scratch: Vec::new(),
            config_summary: summary,
        })
    }

    pub(super) fn uses_p010(&self) -> bool {
        self.use_p010
    }

    pub(super) fn config_summary(&self) -> &QsvConfigSummary {
        &self.config_summary
    }

    #[allow(dead_code)]
    pub(super) fn extradata(&self) -> &[u8] {
        &self.extradata
    }

    pub(super) fn flush(&mut self) {
        self.registered_inputs.clear();
    }

    /// Dynamically updates target bitrate, peak bitrate, and low-latency VBV
    /// via `MFXVideoENCODE_Reset` without tearing down the session.
    pub(super) fn set_bitrate(&mut self, bitrate: u32) -> Result<u32> {
        let brc = compute_qsv_brc_params(bitrate, self.fps, self.rc_mode);
        let mut next_param = self.active_param;
        next_param.mfx.BRCParamMultiplier = brc.multiplier;
        next_param.mfx.TargetKbps = brc.target_kbps;
        next_param.mfx.MaxKbps = brc.max_kbps;
        next_param.mfx.BufferSizeInKB = brc.buffer_size_kb;
        next_param.mfx.InitialDelayInKB = brc.initial_delay_kb;

        match self.use_ext_buffers {
            Some(minimal) => self
                .ext_buffers
                .bind_to(&mut next_param, self.codec, minimal),
            None => QsvExtBuffers::clear_from(&mut next_param),
        }

        let status = unsafe { (self.lib.api.encode_reset)(self.session.session, &mut next_param) };
        check_mfx(status, "MFXVideoENCODE_Reset (dynamic bitrate)")?;

        self.active_param = next_param;
        self.config_summary.vbv_kb = brc.effective_vbv_kb;
        Ok(brc.effective_vbv_kb)
    }

    fn get_or_register_input_mid(&mut self, texture: &ID3D11Texture2D) -> MfxMemId {
        let raw = texture.as_raw();
        let key = raw as usize;
        let entry = self.registered_inputs.entry(key).or_insert_with(|| {
            (
                texture.clone(),
                Box::new(QsvD3D11Mid {
                    texture: raw,
                    subresource: 0,
                }),
            )
        });
        (&mut *entry.1 as *mut QsvD3D11Mid).cast::<c_void>()
    }

    /// Zero-copy submits an `ID3D11Texture2D` (NV12 or P010) to Intel QSV and
    /// synchronizes the bitstream output immediately (`AsyncDepth = 1`).
    pub(super) fn encode_texture<F>(
        &mut self,
        texture: &ID3D11Texture2D,
        dxgi_format: i32,
        timestamp_100ns: i64,
        _duration_100ns: i64,
        force_keyframe: bool,
        on_packet: F,
    ) -> Result<bool>
    where
        F: FnOnce(&[u8], i64, QsvFrameInfo),
    {
        let expected_fourcc = if self.use_p010 {
            MFX_FOURCC_P010
        } else {
            MFX_FOURCC_NV12
        };
        if let Some(actual_fourcc) = dxgi_format_to_mfx_fourcc(dxgi_format) {
            ensure!(
                actual_fourcc == expected_fourcc,
                "QSV input texture format mismatch (expected FourCC=0x{expected_fourcc:08x}, got 0x{actual_fourcc:08x})."
            );
        }

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let mid = self.get_or_register_input_mid(texture);

        let mut surface = mfxFrameSurface1::default();
        surface.Info = build_frame_info(self.width, self.height, self.fps, self.use_p010);
        // Match the actual allocated texture dimensions while keeping visible crop at stream size.
        surface.Info.Width = desc.Width.max(self.width).min(u32::from(u16::MAX)) as u16;
        surface.Info.Height = desc.Height.max(self.height).min(u32::from(u16::MAX)) as u16;
        surface.Data.MemId = mid;
        surface.Data.MemType = MFX_MEMTYPE_EXTERNAL_FRAME
            | MFX_MEMTYPE_VIDEO_MEMORY_DECODER_TARGET
            | MFX_MEMTYPE_FROM_ENCODE;
        surface.Data.TimeStamp = pts_100ns_to_90khz(timestamp_100ns);

        let mut ctrl = mfxEncodeCtrl::default();
        let ctrl_ptr = if force_keyframe {
            ctrl.FrameType = MFX_FRAMETYPE_FORCE_IDR;
            &mut ctrl as *mut mfxEncodeCtrl
        } else {
            ptr::null_mut()
        };

        let deadline = Instant::now() + Duration::from_millis(u64::from(QSV_SYNC_TIMEOUT_MS));
        let mut bs = mfxBitstream::default();
        bs.CodecId = codec_to_mfx(self.codec);

        let syncp = loop {
            bs.Data = self.bitstream_buf.as_mut_ptr();
            bs.DataOffset = 0;
            bs.DataLength = 0;
            bs.MaxLength = self.bitstream_buf.len() as u32;
            let mut syncp: MfxSyncPoint = ptr::null_mut();

            let status = unsafe {
                (self.lib.api.encode_frame_async)(
                    self.session.session,
                    ctrl_ptr,
                    &mut surface,
                    &mut bs,
                    &mut syncp,
                )
            };

            match status {
                MFX_WRN_DEVICE_BUSY => {
                    if Instant::now() >= deadline {
                        bail!(
                            "QSV EncodeFrameAsync timed out after {} ms (MFX_WRN_DEVICE_BUSY).",
                            QSV_SYNC_TIMEOUT_MS
                        );
                    }
                    thread::sleep(Duration::from_micros(QSV_BUSY_RETRY_SLEEP_US));
                    continue;
                }
                MFX_ERR_NOT_ENOUGH_BUFFER => {
                    let next_len = (self.bitstream_buf.len() * 2).min(QSV_MAX_BITSTREAM_BYTES);
                    ensure!(
                        next_len > self.bitstream_buf.len(),
                        "QSV encoded frame exceeded maximum bitstream buffer ({QSV_MAX_BITSTREAM_BYTES} bytes)."
                    );
                    self.bitstream_buf.resize(next_len, 0);
                    continue;
                }
                MFX_ERR_MORE_DATA => {
                    return Ok(false);
                }
                st if mfx_succeeded(st) => break syncp,
                st => {
                    check_mfx(st, "MFXVideoENCODE_EncodeFrameAsync")?;
                    return Ok(false);
                }
            }
        };

        if syncp.is_null() {
            return Ok(false);
        }

        let sync_st = unsafe {
            (self.lib.api.sync_operation)(self.session.session, syncp, QSV_SYNC_TIMEOUT_MS)
        };
        check_mfx(sync_st, "MFXVideoCORE_SyncOperation")?;

        let start = bs.DataOffset as usize;
        let len = bs.DataLength as usize;
        ensure!(
            start.saturating_add(len) <= self.bitstream_buf.len(),
            "QSV returned out-of-bounds bitstream range ({start}..{} > {}).",
            start.saturating_add(len),
            self.bitstream_buf.len()
        );
        let raw_slice = &self.bitstream_buf[start..start + len];
        let is_keyframe =
            force_keyframe || (bs.FrameType & (MFX_FRAMETYPE_IDR | MFX_FRAMETYPE_I)) != 0;
        let out_time = if bs.TimeStamp > 0 {
            pts_90khz_to_100ns(bs.TimeStamp)
        } else {
            timestamp_100ns
        };
        let payload = maybe_prepend_extradata(
            self.codec,
            raw_slice,
            &self.extradata,
            is_keyframe,
            &mut self.packet_scratch,
        );
        let info = QsvFrameInfo {
            bytes: payload.len(),
            is_keyframe,
            frame_type: bs.FrameType,
            avg_qp: None,
        };
        on_packet(payload, out_time, info);
        Ok(true)
    }
}
