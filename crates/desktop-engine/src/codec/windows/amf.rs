//! Direct AMD AMF (Advanced Media Framework) runtime loader & D3D11 hardware
//! video encoder.
//!
//! Dynamically loads `amfrt64.dll` via `LoadLibraryW` / `GetProcAddress`,
//! initializes a D3D11-backed `AMFContext`, wraps `ID3D11Texture2D` surfaces
//! zero-copy via `CreateSurfaceFromDX11Native` (NV12 8-bit SDR and P010 10-bit
//! HDR), and configures ultra-low-latency streaming (zero B-frames, live
//! dynamic bitrate updates, per-frame forced IDR with in-band parameter sets,
//! and optional rolling intra-refresh).

use std::{
    ffi::c_void,
    ptr, thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use remoters_core::video::{Codec, nal_units, obu};
use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows_core::Interface;

use super::amf_ffi::*;

/// Maximum time to wait for AMF `QueryOutput` to yield an encoded frame before
/// failing cleanly (prevents hangs on GPU TDR / device reset).
#[allow(dead_code)]
pub(super) const AMF_QUERY_WAIT_TIMEOUT_MS: u32 = 5_000;
const AMF_INTERNAL_QUERY_TIMEOUT_MS: i64 = 10;
const AMF_MAX_INPUT_FULL_RETRIES: usize = 64;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
}

// ---------------------------------------------------------------------------
// Dynamic Runtime Loader (`amfrt64.dll`)
// ---------------------------------------------------------------------------

struct AmfLibrary {
    module: *mut c_void,
    version: AmfApiVersion,
    factory: *mut AMFFactory,
}

impl AmfLibrary {
    fn load() -> Result<Self> {
        let dll_name: Vec<u16> = "amfrt64.dll\0".encode_utf16().collect();
        let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
        if module.is_null() {
            bail!("amfrt64.dll not found (non-AMD GPU or AMD driver runtime unavailable).");
        }

        let load_result = (|| -> Result<(AmfApiVersion, *mut AMFFactory)> {
            let query_raw = unsafe { GetProcAddress(module, b"AMFQueryVersion\0".as_ptr()) };
            ensure!(
                !query_raw.is_null(),
                "amfrt64.dll missing AMFQueryVersion export."
            );
            let query_version: AMFQueryVersionFn = unsafe { std::mem::transmute(query_raw) };

            let mut runtime_ver = 0u64;
            let res = unsafe { query_version(&mut runtime_ver) };
            check_amf(res, "AMFQueryVersion")?;
            let (maj, min, rel, bld) = amf_decode_version(runtime_ver);
            let version = AmfApiVersion::negotiate(runtime_ver).ok_or_else(|| {
                anyhow!(
                    "Installed AMD AMF runtime {maj}.{min}.{rel}.{bld} is unsupported (requires 1.4+)."
                )
            })?;

            let init_raw = unsafe { GetProcAddress(module, b"AMFInit\0".as_ptr()) };
            ensure!(!init_raw.is_null(), "amfrt64.dll missing AMFInit export.");
            let amf_init: AMFInitFn = unsafe { std::mem::transmute(init_raw) };

            let mut factory: *mut AMFFactory = ptr::null_mut();
            let res = unsafe { amf_init(version.init_version, &mut factory) };
            check_amf(res, "AMFInit")?;
            ensure!(!factory.is_null(), "AMFInit returned a null AMFFactory.");
            Ok((version, factory))
        })();

        match load_result {
            Ok((version, factory)) => Ok(Self {
                module,
                version,
                factory,
            }),
            Err(err) => {
                unsafe { FreeLibrary(module) };
                Err(err)
            }
        }
    }

    fn create_context(&self) -> Result<AmfContextHandle> {
        let mut ctx: *mut AMFContext = ptr::null_mut();
        let res = unsafe { ((*(*self.factory).pVtbl).CreateContext)(self.factory, &mut ctx) };
        check_amf(res, "AMFFactory::CreateContext")?;
        ensure!(!ctx.is_null(), "AMFFactory::CreateContext returned null.");
        Ok(AmfContextHandle(ctx))
    }

    fn create_component(
        &self,
        context: &AmfContextHandle,
        codec_id: &[u16],
    ) -> Result<AmfComponentHandle> {
        let mut comp: *mut AMFComponent = ptr::null_mut();
        let res = unsafe {
            ((*(*self.factory).pVtbl).CreateComponent)(
                self.factory,
                context.0,
                codec_id.as_ptr(),
                &mut comp,
            )
        };
        check_amf(res, "AMFFactory::CreateComponent")?;
        ensure!(
            !comp.is_null(),
            "AMFFactory::CreateComponent returned null."
        );
        Ok(AmfComponentHandle(comp))
    }
}

impl Drop for AmfLibrary {
    fn drop(&mut self) {
        self.factory = ptr::null_mut();
        if !self.module.is_null() {
            unsafe { FreeLibrary(self.module) };
            self.module = ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// RAII Guards for AMF COM-Like Interfaces
// ---------------------------------------------------------------------------

struct AmfContextHandle(*mut AMFContext);

impl AmfContextHandle {
    fn init_dx11(&self, device: &ID3D11Device) -> Result<()> {
        let raw_dev = device.as_raw();
        let mut res = unsafe { ((*(*self.0).pVtbl).InitDX11)(self.0, raw_dev, AMF_DX11_1) };
        if res != AMF_OK && res != AMF_ALREADY_INITIALIZED {
            res = unsafe { ((*(*self.0).pVtbl).InitDX11)(self.0, raw_dev, AMF_DX11_0) };
        }
        if res == AMF_ALREADY_INITIALIZED {
            return Ok(());
        }
        check_amf(res, "AMFContext::InitDX11")
    }

    fn wrap_dx11_texture(&self, texture: &ID3D11Texture2D) -> Result<AmfSurfaceHandle> {
        let mut surface: *mut AMFSurface = ptr::null_mut();
        let res = unsafe {
            ((*(*self.0).pVtbl).CreateSurfaceFromDX11Native)(
                self.0,
                texture.as_raw(),
                &mut surface,
                ptr::null_mut(),
            )
        };
        check_amf(res, "AMFContext::CreateSurfaceFromDX11Native")?;
        ensure!(
            !surface.is_null(),
            "CreateSurfaceFromDX11Native returned a null AMFSurface."
        );
        Ok(AmfSurfaceHandle(surface))
    }
}

impl Drop for AmfContextHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Terminate)(self.0);
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct AmfComponentHandle(*mut AMFComponent);

impl AmfComponentHandle {
    fn set_prop(&self, name: &[u16], value: AMFVariantStruct) -> AmfResult {
        unsafe { ((*(*self.0).pVtbl).SetProperty)(self.0, name.as_ptr(), value) }
    }

    fn set_i64(&self, name: &[u16], value: i64) -> AmfResult {
        self.set_prop(name, AMFVariantStruct::from_i64(value))
    }

    fn set_bool(&self, name: &[u16], value: bool) -> AmfResult {
        self.set_prop(name, AMFVariantStruct::from_bool(value))
    }

    fn set_size(&self, name: &[u16], width: i32, height: i32) -> AmfResult {
        self.set_prop(name, AMFVariantStruct::from_size(width, height))
    }

    fn set_rate(&self, name: &[u16], num: u32, den: u32) -> AmfResult {
        self.set_prop(name, AMFVariantStruct::from_rate(num, den))
    }

    fn get_prop(&self, name: &[u16]) -> Option<AMFVariantStruct> {
        let mut var = AMFVariantStruct::empty();
        let res = unsafe { ((*(*self.0).pVtbl).GetProperty)(self.0, name.as_ptr(), &mut var) };
        (res == AMF_OK).then_some(var)
    }

    fn get_caps(&self) -> Result<AmfCapsHandle> {
        let mut caps: *mut AMFCaps = ptr::null_mut();
        let res = unsafe { ((*(*self.0).pVtbl).GetCaps)(self.0, &mut caps) };
        check_amf(res, "AMFComponent::GetCaps")?;
        ensure!(!caps.is_null(), "AMFComponent::GetCaps returned null.");
        Ok(AmfCapsHandle(caps))
    }

    fn init(&self, format: i32, width: i32, height: i32) -> AmfResult {
        unsafe { ((*(*self.0).pVtbl).Init)(self.0, format, width, height) }
    }

    fn flush(&self) -> AmfResult {
        unsafe { ((*(*self.0).pVtbl).Flush)(self.0) }
    }

    fn submit_input(&self, surface: &AmfSurfaceHandle) -> AmfResult {
        unsafe { ((*(*self.0).pVtbl).SubmitInput)(self.0, surface.0.cast::<AMFData>()) }
    }

    fn query_output(&self) -> (AmfResult, Option<AmfDataHandle>) {
        let mut data: *mut AMFData = ptr::null_mut();
        let res = unsafe { ((*(*self.0).pVtbl).QueryOutput)(self.0, &mut data) };
        let handle = (!data.is_null()).then_some(AmfDataHandle(data));
        (res, handle)
    }
}

impl Drop for AmfComponentHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Flush)(self.0);
                let _ = ((*(*self.0).pVtbl).Terminate)(self.0);
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct AmfCapsHandle(*mut AMFCaps);

impl AmfCapsHandle {
    fn acceleration_type(&self) -> i32 {
        unsafe { ((*(*self.0).pVtbl).GetAccelerationType)(self.0) }
    }

    fn get_i64(&self, name: &[u16]) -> Option<i64> {
        let mut var = AMFVariantStruct::empty();
        let res = unsafe { ((*(*self.0).pVtbl).GetProperty)(self.0, name.as_ptr(), &mut var) };
        if res == AMF_OK { var.as_i64() } else { None }
    }

    fn get_input_caps(&self) -> Option<AmfIoCapsHandle> {
        let mut io: *mut AMFIOCaps = ptr::null_mut();
        let res = unsafe { ((*(*self.0).pVtbl).GetInputCaps)(self.0, &mut io) };
        if res == AMF_OK && !io.is_null() {
            Some(AmfIoCapsHandle(io))
        } else {
            None
        }
    }
}

impl Drop for AmfCapsHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct AmfIoCapsHandle(*mut AMFIOCaps);

impl AmfIoCapsHandle {
    fn supports_surface_format(&self, target: i32) -> bool {
        let count = unsafe { ((*(*self.0).pVtbl).GetNumOfFormats)(self.0) };
        if count <= 0 {
            return false;
        }
        for i in 0..count {
            let mut fmt = AMF_SURFACE_UNKNOWN;
            let mut native = AMF_FALSE;
            let res = unsafe { ((*(*self.0).pVtbl).GetFormatAt)(self.0, i, &mut fmt, &mut native) };
            if res == AMF_OK && fmt == target {
                return true;
            }
        }
        false
    }
}

impl Drop for AmfIoCapsHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct AmfSurfaceHandle(*mut AMFSurface);

impl AmfSurfaceHandle {
    fn set_pts(&self, pts: i64) {
        unsafe { ((*(*self.0).pVtbl).SetPts)(self.0, pts) };
    }

    fn set_duration(&self, duration: i64) {
        unsafe { ((*(*self.0).pVtbl).SetDuration)(self.0, duration) };
    }

    fn set_crop(&self, x: i32, y: i32, width: i32, height: i32) {
        let _ = unsafe { ((*(*self.0).pVtbl).SetCrop)(self.0, x, y, width, height) };
    }

    fn set_i64(&self, name: &[u16], value: i64) -> AmfResult {
        unsafe {
            ((*(*self.0).pVtbl).SetProperty)(
                self.0,
                name.as_ptr(),
                AMFVariantStruct::from_i64(value),
            )
        }
    }

    fn set_bool(&self, name: &[u16], value: bool) -> AmfResult {
        unsafe {
            ((*(*self.0).pVtbl).SetProperty)(
                self.0,
                name.as_ptr(),
                AMFVariantStruct::from_bool(value),
            )
        }
    }
}

impl Drop for AmfSurfaceHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct AmfDataHandle(*mut AMFData);

impl AmfDataHandle {
    fn into_buffer(self) -> Result<AmfBufferHandle> {
        let mut raw_buf: *mut c_void = ptr::null_mut();
        let res =
            unsafe { ((*(*self.0).pVtbl).QueryInterface)(self.0, &IID_AMF_BUFFER, &mut raw_buf) };
        // `self` drops here and releases the AMFData reference.
        check_amf(res, "AMFData::QueryInterface(AMFBuffer)")?;
        ensure!(
            !raw_buf.is_null(),
            "AMFData::QueryInterface(AMFBuffer) returned null."
        );
        Ok(AmfBufferHandle(raw_buf.cast::<AMFBuffer>()))
    }
}

impl Drop for AmfDataHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct AmfBufferHandle(*mut AMFBuffer);

impl AmfBufferHandle {
    fn as_slice(&self) -> &[u8] {
        let size = unsafe { ((*(*self.0).pVtbl).GetSize)(self.0) };
        let ptr = unsafe { ((*(*self.0).pVtbl).GetNative)(self.0) };
        if ptr.is_null() || size == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) }
        }
    }

    fn pts(&self) -> i64 {
        unsafe { ((*(*self.0).pVtbl).GetPts)(self.0) }
    }

    fn get_i64(&self, name: &[u16]) -> Option<i64> {
        let mut var = AMFVariantStruct::empty();
        let res = unsafe { ((*(*self.0).pVtbl).GetProperty)(self.0, name.as_ptr(), &mut var) };
        if res == AMF_OK { var.as_i64() } else { None }
    }
}

impl Drop for AmfBufferHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = ((*(*self.0).pVtbl).Release)(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn check_amf(res: AmfResult, op: &str) -> Result<()> {
    if res == AMF_OK {
        Ok(())
    } else {
        bail!("{op} failed (AMF_RESULT={res}: {}).", amf_result_name(res))
    }
}

fn codec_to_component_id(codec: Codec) -> &'static [u16] {
    match codec {
        Codec::H264 => &AMF_VIDEO_ENCODER_VCE_AVC,
        Codec::Hevc => &AMF_VIDEO_ENCODER_HEVC,
        Codec::Av1 => &AMF_VIDEO_ENCODER_AV1,
    }
}

fn extract_extradata(encoder: &AmfComponentHandle, codec: Codec) -> Vec<u8> {
    let prop = match codec {
        Codec::H264 => &AMF_VIDEO_ENCODER_EXTRADATA[..],
        Codec::Hevc => &AMF_VIDEO_ENCODER_HEVC_EXTRADATA[..],
        Codec::Av1 => &AMF_VIDEO_ENCODER_AV1_EXTRA_DATA[..],
    };
    let Some(var) = encoder.get_prop(prop) else {
        return Vec::new();
    };
    let Some(iface) = var.as_interface() else {
        return Vec::new();
    };
    let mut raw_buf: *mut c_void = ptr::null_mut();
    let qi = unsafe { ((*(*iface).pVtbl).QueryInterface)(iface, &IID_AMF_BUFFER, &mut raw_buf) };
    unsafe {
        let _ = ((*(*iface).pVtbl).Release)(iface);
    }
    if qi != AMF_OK || raw_buf.is_null() {
        return Vec::new();
    }
    let buf = AmfBufferHandle(raw_buf.cast::<AMFBuffer>());
    buf.as_slice().to_vec()
}

/// Ensures keyframe bitstreams always carry in-band sequence headers (SPS/PPS
/// for H.264, VPS/SPS/PPS for HEVC, Sequence Header OBU for AV1) when AMF only
/// exposed them via `ExtraData`.
fn maybe_prepend_extradata<'a>(
    codec: Codec,
    picture: &'a [u8],
    extradata: &[u8],
    is_keyframe: bool,
    scratch: &'a mut Vec<u8>,
) -> &'a [u8] {
    if !is_keyframe || extradata.is_empty() || picture.is_empty() {
        return picture;
    }
    match codec {
        Codec::Av1 => {
            if obu::extract_sequence_header(picture).is_some() {
                return picture;
            }
            let Some(seq_obu) = obu::extract_sequence_header(extradata) else {
                return picture;
            };
            scratch.clear();
            scratch.reserve(seq_obu.len() + picture.len());
            scratch.extend_from_slice(seq_obu);
            scratch.extend_from_slice(picture);
            scratch.as_slice()
        }
        Codec::H264 => {
            let mut mask = 0u8;
            for nal in nal_units(picture) {
                match nal[0] & 31 {
                    7 => mask |= 1,
                    8 => mask |= 2,
                    _ => {}
                }
            }
            if mask == 3 {
                return picture;
            }
            scratch.clear();
            for nal in nal_units(extradata) {
                let kind = nal[0] & 31;
                if (kind == 7 && (mask & 1) == 0) || (kind == 8 && (mask & 2) == 0) {
                    scratch.extend_from_slice(&[0, 0, 0, 1]);
                    scratch.extend_from_slice(nal);
                }
            }
            if scratch.is_empty() {
                return picture;
            }
            scratch.extend_from_slice(picture);
            scratch.as_slice()
        }
        Codec::Hevc => {
            let mut mask = 0u8;
            for nal in nal_units(picture) {
                match (nal[0] >> 1) & 0x3f {
                    32 => mask |= 1,
                    33 => mask |= 2,
                    34 => mask |= 4,
                    _ => {}
                }
            }
            if mask == 7 {
                return picture;
            }
            scratch.clear();
            for nal in nal_units(extradata) {
                let kind = (nal[0] >> 1) & 0x3f;
                if (kind == 32 && (mask & 1) == 0)
                    || (kind == 33 && (mask & 2) == 0)
                    || (kind == 34 && (mask & 4) == 0)
                {
                    scratch.extend_from_slice(&[0, 0, 0, 1]);
                    scratch.extend_from_slice(nal);
                }
            }
            if scratch.is_empty() {
                return picture;
            }
            scratch.extend_from_slice(picture);
            scratch.as_slice()
        }
    }
}

// ---------------------------------------------------------------------------
// Hardware Capability Probe
// ---------------------------------------------------------------------------

/// Probes whether direct AMD AMF supports hardware video encoding for `codec`
/// on the supplied `ID3D11Device`.
///
/// Fast no-op (`false`) on non-AMD GPUs or AMD GPUs without hardware support
/// for the requested codec (e.g. AV1 on VCN 3.x / Raphael iGPUs).
pub(super) fn probe_codec_support(device: &ID3D11Device, codec: Codec) -> bool {
    let Ok(lib) = AmfLibrary::load() else {
        return false;
    };
    let Ok(context) = lib.create_context() else {
        return false;
    };
    if context.init_dx11(device).is_err() {
        return false;
    }
    let Ok(component) = lib.create_component(&context, codec_to_component_id(codec)) else {
        return false;
    };
    let Ok(caps) = component.get_caps() else {
        return false;
    };
    if caps.acceleration_type() != AMF_ACCEL_HARDWARE {
        return false;
    }
    caps.get_input_caps()
        .is_none_or(|io| io.supports_surface_format(AMF_SURFACE_NV12))
}

// ---------------------------------------------------------------------------
// Configuration Summary & Public Encoder Struct
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(dead_code)]
pub(super) struct AmfConfigSummary {
    pub api_version: String,
    pub preset: &'static str,
    pub rc_mode: &'static str,
    pub multipass: &'static str,
    pub vbv_kb: u32,
    pub intra_refresh: bool,
    pub ir_units_per_slot: u32,
    pub p010: bool,
}

pub(super) struct AmfEncoder {
    // Field drop order is CRITICAL:
    // 1. `encoder` (Flush -> Terminate -> Release)
    // 2. `context` (Terminate -> Release)
    // 3. `_device` (ID3D11Device COM Release)
    // 4. `_lib` (FreeLibrary(amfrt64.dll)) LAST!
    encoder: AmfComponentHandle,
    context: AmfContextHandle,
    _device: ID3D11Device,
    _lib: AmfLibrary,
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    active_bitrate: u32,
    use_p010: bool,
    rc_mode: AmfRateControlMode,
    vbv_override_kb: Option<u32>,
    query_timeout_supported: bool,
    extradata: Vec<u8>,
    packet_scratch: Vec<u8>,
    config_summary: AmfConfigSummary,
}

#[allow(clippy::too_many_arguments)]
fn configure_and_init_component(
    encoder: &AmfComponentHandle,
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    vbv_bits: u32,
    preset: AmfQualityPreset,
    rc_mode: AmfRateControlMode,
    use_p010: bool,
    want_intra_refresh: bool,
) -> Result<(bool, bool, u32)> {
    let w = i32::try_from(width).context("AMF encode width out of range.")?;
    let h = i32::try_from(height).context("AMF encode height out of range.")?;
    let fps = fps.max(1);
    let peak_bitrate = amf_max_bitrate(bitrate, rc_mode);
    let surface_format = if use_p010 {
        AMF_SURFACE_P010
    } else {
        AMF_SURFACE_NV12
    };

    match codec {
        Codec::H264 => {
            // 1. Usage FIRST (initializes baseline low-latency parameter bundle).
            check_amf(
                encoder.set_i64(
                    &AMF_VIDEO_ENCODER_USAGE,
                    AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY,
                ),
                "SetProperty(Usage=UltraLowLatency)",
            )?;
            let _ = encoder.set_size(&AMF_VIDEO_ENCODER_FRAMESIZE, w, h);
            let _ = encoder.set_rate(&AMF_VIDEO_ENCODER_FRAMERATE, fps, 1);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_PROFILE, AMF_VIDEO_ENCODER_PROFILE_HIGH);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_SCANTYPE,
                AMF_VIDEO_ENCODER_SCANTYPE_PROGRESSIVE,
            );
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_QUALITY_PRESET, preset.h264_enum());
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_LOWLATENCY_MODE, true);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_B_PIC_PATTERN, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_MAX_CONSECUTIVE_BPICTURES, 0);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_ADAPTIVE_MINIGOP, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_PRE_ANALYSIS_ENABLE, false);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_PREENCODE_ENABLE,
                AMF_VIDEO_ENCODER_PREENCODE_DISABLED,
            );

            // Color space: 8-bit SDR NV12 BT.709 full range (matching VideoProcessor output).
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_COLOR_BIT_DEPTH, AMF_COLOR_BIT_DEPTH_8);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_OUTPUT_COLOR_PROFILE,
                AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_709,
            );
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_INPUT_FULL_RANGE_COLOR, true);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_OUTPUT_FULL_RANGE_COLOR, true);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_OUTPUT_COLOR_PRIMARIES,
                AMF_COLOR_PRIMARIES_BT709,
            );
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_OUTPUT_TRANSFER_CHARACTERISTIC,
                AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709,
            );
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_OUTPUT_MATRIX_COEFF,
                AMF_COLOR_MATRIX_COEFF_BT_709,
            );

            // GOP / IDR / Intra-refresh (set both pre-Init and post-Init so
            // UltraLowLatency defaults like IDRPeriod=240 and IntraRefresh=255
            // are cleanly overridden).
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_IDR_PERIOD, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_INTRA_PERIOD, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEADER_INSERTION_SPACING, 0);
            if !want_intra_refresh {
                let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_INTRA_REFRESH_NUM_MBS_PER_SLOT, 0);
            }

            // Rate control & VBV
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD, rc_mode.h264_enum());
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_TARGET_BITRATE, i64::from(bitrate));
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_PEAK_BITRATE, i64::from(peak_bitrate));
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_VBV_BUFFER_SIZE, i64::from(vbv_bits));
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_INITIAL_VBV_BUFFER_FULLNESS, 64);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_ENABLE_VBAQ, false);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_QUERY_TIMEOUT,
                AMF_INTERNAL_QUERY_TIMEOUT_MS,
            );
        }
        Codec::Hevc => {
            check_amf(
                encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_USAGE,
                    AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY,
                ),
                "SetProperty(HevcUsage=UltraLowLatency)",
            )?;
            let _ = encoder.set_size(&AMF_VIDEO_ENCODER_HEVC_FRAMESIZE, w, h);
            let _ = encoder.set_rate(&AMF_VIDEO_ENCODER_HEVC_FRAMERATE, fps, 1);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET, preset.hevc_enum());
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_LOWLATENCY_MODE, true);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_PRE_ANALYSIS_ENABLE, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_PREENCODE_ENABLE, false);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_HEVC_TIER,
                AMF_VIDEO_ENCODER_HEVC_TIER_HIGH,
            );

            if use_p010 {
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_COLOR_BIT_DEPTH,
                    AMF_COLOR_BIT_DEPTH_10,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_PROFILE,
                    AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN_10,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE,
                    AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020,
                );
                let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_INPUT_FULL_RANGE_COLOR, false);
                if encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, false)
                    != AMF_OK
                {
                    let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, 0);
                }
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES,
                    AMF_COLOR_PRIMARIES_BT2020,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC,
                    AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_MATRIX_COEFF,
                    AMF_COLOR_MATRIX_COEFF_BT_2020_NCL,
                );
            } else {
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_COLOR_BIT_DEPTH,
                    AMF_COLOR_BIT_DEPTH_8,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_PROFILE,
                    AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE,
                    AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_709,
                );
                let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_INPUT_FULL_RANGE_COLOR, true);
                if encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, true) != AMF_OK
                {
                    let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, 1);
                }
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES,
                    AMF_COLOR_PRIMARIES_BT709,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC,
                    AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_OUTPUT_MATRIX_COEFF,
                    AMF_COLOR_MATRIX_COEFF_BT_709,
                );
            }

            // GOP / headers / deblocking (keep deblocking ON -> disable=false).
            // GOPSize=0 + GOPSPerIDR=0 disables automatic periodic IDRs while
            // still encoding frame 0 as an IDR and honoring HevcForcePictureType=IDR.
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_NUM_GOPS_PER_IDR, 0);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE,
                AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED,
            );
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_DE_BLOCKING_FILTER_DISABLE, false);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_SLICES_PER_FRAME, 1);

            // Rate control & VBV
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD,
                rc_mode.hevc_enum(),
            );
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE, i64::from(bitrate));
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE,
                i64::from(peak_bitrate),
            );
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_VBV_BUFFER_SIZE, i64::from(vbv_bits));
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_INITIAL_VBV_BUFFER_FULLNESS, 64);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_ENABLE_VBAQ, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_ENFORCE_HRD, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_FILLER_DATA_ENABLE, false);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_HEVC_QUERY_TIMEOUT,
                AMF_INTERNAL_QUERY_TIMEOUT_MS,
            );
        }
        Codec::Av1 => {
            check_amf(
                encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_USAGE,
                    AMF_VIDEO_ENCODER_AV1_USAGE_ULTRA_LOW_LATENCY,
                ),
                "SetProperty(Av1Usage=UltraLowLatency)",
            )?;
            let _ = encoder.set_size(&AMF_VIDEO_ENCODER_AV1_FRAMESIZE, w, h);
            let _ = encoder.set_rate(&AMF_VIDEO_ENCODER_AV1_FRAMERATE, fps, 1);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_AV1_PROFILE,
                AMF_VIDEO_ENCODER_AV1_PROFILE_MAIN,
            );
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET, preset.av1_enum());
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE,
                AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_LOWEST_LATENCY,
            );
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE,
                AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_NO_RESTRICTIONS,
            );
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_PRE_ANALYSIS_ENABLE, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_PREENCODE, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_SCREEN_CONTENT_TOOLS, true);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_B_PIC_PATTERN, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_MAX_CONSECUTIVE_BPICTURES, 0);

            if use_p010 {
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_COLOR_BIT_DEPTH,
                    AMF_COLOR_BIT_DEPTH_10,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PROFILE,
                    AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020,
                );
                let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_INPUT_FULL_RANGE_COLOR, false);
                let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_OUTPUT_FULL_RANGE_COLOR, false);
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PRIMARIES,
                    AMF_COLOR_PRIMARIES_BT2020,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_TRANSFER_CHARACTERISTIC,
                    AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_MATRIX_COEFF,
                    AMF_COLOR_MATRIX_COEFF_BT_2020_NCL,
                );
            } else {
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_COLOR_BIT_DEPTH,
                    AMF_COLOR_BIT_DEPTH_8,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PROFILE,
                    AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_709,
                );
                let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_INPUT_FULL_RANGE_COLOR, true);
                let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_OUTPUT_FULL_RANGE_COLOR, true);
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PRIMARIES,
                    AMF_COLOR_PRIMARIES_BT709,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_TRANSFER_CHARACTERISTIC,
                    AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709,
                );
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_OUTPUT_MATRIX_COEFF,
                    AMF_COLOR_MATRIX_COEFF_BT_709,
                );
            }

            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_GOP_SIZE, 0);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE,
                AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_KEY_FRAME_ALIGNED,
            );
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD,
                rc_mode.av1_enum(),
            );
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_TARGET_BITRATE, i64::from(bitrate));
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_PEAK_BITRATE, i64::from(peak_bitrate));
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_VBV_BUFFER_SIZE, i64::from(vbv_bits));
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_AV1_INITIAL_VBV_BUFFER_FULLNESS, 64);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_ENFORCE_HRD, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_FILLER_DATA, false);
            let _ = encoder.set_i64(
                &AMF_VIDEO_ENCODER_AV1_QUERY_TIMEOUT,
                AMF_INTERNAL_QUERY_TIMEOUT_MS,
            );
        }
    }

    let query_timeout_prop = match codec {
        Codec::H264 => &AMF_VIDEO_ENCODER_QUERY_TIMEOUT[..],
        Codec::Hevc => &AMF_VIDEO_ENCODER_HEVC_QUERY_TIMEOUT[..],
        Codec::Av1 => &AMF_VIDEO_ENCODER_AV1_QUERY_TIMEOUT[..],
    };
    let query_timeout_supported = encoder
        .get_prop(query_timeout_prop)
        .and_then(|v| v.as_i64())
        .is_some_and(|ms| ms > 0);

    check_amf(encoder.init(surface_format, w, h), "AMFComponent::Init")?;

    // Post-Init dynamic properties (AMF requires several dynamic flags to be
    // applied after Init() to override usage defaults reliably).
    let mut ir_enabled = false;
    let mut ir_units = 0u32;
    match codec {
        Codec::H264 => {
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_ENFORCE_HRD, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_FILLER_DATA_ENABLE, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_RATE_CONTROL_SKIP_FRAME_ENABLE, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_DE_BLOCKING_FILTER, true);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_IDR_PERIOD, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_INTRA_PERIOD, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEADER_INSERTION_SPACING, 0);
            let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_SLICES_PER_FRAME, 1);
            if want_intra_refresh {
                let units = amf_intra_refresh_units_per_slot(width, height, fps, 16);
                if encoder.set_i64(
                    &AMF_VIDEO_ENCODER_INTRA_REFRESH_NUM_MBS_PER_SLOT,
                    i64::from(units),
                ) == AMF_OK
                {
                    ir_enabled = true;
                    ir_units = units;
                }
            } else {
                // UltraLowLatency defaults IntraRefreshMBsNumberPerSlot to 255;
                // explicitly disable it when intra-refresh is not requested.
                let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_INTRA_REFRESH_NUM_MBS_PER_SLOT, 0);
            }
        }
        Codec::Hevc => {
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_ENFORCE_HRD, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_HEVC_FILLER_DATA_ENABLE, false);
            let _ = encoder.set_bool(
                &AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_SKIP_FRAME_ENABLE,
                false,
            );
            if want_intra_refresh {
                let units = amf_intra_refresh_units_per_slot(width, height, fps, 64);
                if encoder.set_i64(
                    &AMF_VIDEO_ENCODER_HEVC_INTRA_REFRESH_NUM_CTBS_PER_SLOT,
                    i64::from(units),
                ) == AMF_OK
                {
                    ir_enabled = true;
                    ir_units = units;
                }
            } else {
                let _ = encoder.set_i64(&AMF_VIDEO_ENCODER_HEVC_INTRA_REFRESH_NUM_CTBS_PER_SLOT, 0);
            }
        }
        Codec::Av1 => {
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_ENFORCE_HRD, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_FILLER_DATA, false);
            let _ = encoder.set_bool(&AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_SKIP_FRAME, false);
            if want_intra_refresh {
                let stripes = (fps / 3).clamp(4, 30);
                if encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE,
                    AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE_CONTINUOUS,
                ) == AMF_OK
                    && encoder.set_i64(
                        &AMF_VIDEO_ENCODER_AV1_INTRAREFRESH_STRIPES,
                        i64::from(stripes),
                    ) == AMF_OK
                {
                    ir_enabled = true;
                    ir_units = stripes;
                }
            } else {
                let _ = encoder.set_i64(
                    &AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE,
                    AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE_DISABLED,
                );
            }
        }
    }

    Ok((query_timeout_supported, ir_enabled, ir_units))
}

impl AmfEncoder {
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
            env_amf_intra_refresh(),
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
        want_intra_refresh: bool,
    ) -> Result<Self> {
        let lib = AmfLibrary::load()?;
        let context = lib.create_context()?;
        context.init_dx11(device)?;

        let codec_id = codec_to_component_id(codec);
        let probe_comp = lib.create_component(&context, codec_id)?;
        let caps = probe_comp.get_caps()?;
        let accel = caps.acceleration_type();
        ensure!(
            accel == AMF_ACCEL_HARDWARE,
            "AMD GPU does not support hardware AMF encoding for {codec:?} (accel={accel})."
        );

        let want_p010 = hdr && matches!(codec, Codec::Hevc | Codec::Av1);
        let caps_p010_surface = caps
            .get_input_caps()
            .is_some_and(|io| io.supports_surface_format(AMF_SURFACE_P010));
        let caps_p010_profile = match codec {
            Codec::Hevc => caps
                .get_i64(&AMF_VIDEO_ENCODER_HEVC_CAP_MAX_PROFILE)
                .is_none_or(|p| p >= AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN_10),
            Codec::Av1 => true,
            Codec::H264 => false,
        };
        let try_p010 =
            want_p010 && lib.version.supports_p010 && caps_p010_surface && caps_p010_profile;
        if want_p010 && !try_p010 && log_enabled {
            eprintln!(
                "[remoters:win] amf 10-bit P010 unavailable for {codec:?} (runtime={} surface_cap={} profile_cap={}); falling back to 8-bit NV12 SDR",
                lib.version.display_string(),
                caps_p010_surface,
                caps_p010_profile,
            );
        }
        drop(caps);
        drop(probe_comp);

        let preset = env_amf_preset();
        let initial_rc = env_amf_rc_mode();
        let vbv_override_kb = env_amf_vbv_kb();
        let fps = fps.max(1);
        let vbv_bits = amf_effective_vbv_bits(bitrate, fps, vbv_override_kb);

        let rc_plan = amf_init_rc_fallback_plan(initial_rc);
        let p010_attempts: &[bool] = if try_p010 { &[true, false] } else { &[false] };

        let mut selected: Option<(
            AmfComponentHandle,
            bool,
            AmfRateControlMode,
            bool,
            bool,
            u32,
        )> = None;
        let mut last_err: Option<anyhow::Error> = None;

        'outer: for &use_p010 in p010_attempts {
            for &rc_mode in &rc_plan {
                let comp = lib.create_component(&context, codec_id)?;
                match configure_and_init_component(
                    &comp,
                    codec,
                    width,
                    height,
                    fps,
                    bitrate,
                    vbv_bits,
                    preset,
                    rc_mode,
                    use_p010,
                    want_intra_refresh,
                ) {
                    Ok((query_timeout_supported, ir_enabled, ir_units)) => {
                        selected = Some((
                            comp,
                            use_p010,
                            rc_mode,
                            query_timeout_supported,
                            ir_enabled,
                            ir_units,
                        ));
                        break 'outer;
                    }
                    Err(err) => {
                        if log_enabled {
                            eprintln!(
                                "[remoters:win] amf init failed for {codec:?} rc={} p010={}: {err:#}",
                                rc_mode.as_str(),
                                use_p010,
                            );
                        }
                        last_err = Some(err);
                    }
                }
            }
        }

        let (encoder, use_p010, rc_mode, query_timeout_supported, ir_enabled, ir_units) =
            match selected {
                Some(ok) => ok,
                None => {
                    return Err(last_err
                        .unwrap_or_else(|| anyhow!("AMFComponent::Init failed for {codec:?}.")));
                }
            };

        let extradata = extract_extradata(&encoder, codec);
        let api_version = lib.version.display_string();
        let summary = AmfConfigSummary {
            api_version,
            preset: preset.as_str(),
            rc_mode: rc_mode.as_str(),
            multipass: "off",
            vbv_kb: vbv_bits / (8 * 1024),
            intra_refresh: ir_enabled,
            ir_units_per_slot: ir_units,
            p010: use_p010,
        };

        if log_enabled {
            eprintln!(
                "[remoters:win] selected_encoder=amf api={} codec={codec:?} {}x{}@{}fps preset={} rc={} p010={} vbv_kb={} ir={}({}) query_timeout={} extradata={}B",
                summary.api_version,
                width,
                height,
                fps,
                summary.preset,
                summary.rc_mode,
                summary.p010,
                summary.vbv_kb,
                summary.intra_refresh,
                summary.ir_units_per_slot,
                query_timeout_supported,
                extradata.len(),
            );
        }

        Ok(Self {
            encoder,
            context,
            _device: device.clone(),
            _lib: lib,
            codec,
            width,
            height,
            fps,
            active_bitrate: bitrate,
            use_p010,
            rc_mode,
            vbv_override_kb,
            query_timeout_supported,
            extradata,
            packet_scratch: Vec::new(),
            config_summary: summary,
        })
    }

    pub(super) fn uses_p010(&self) -> bool {
        self.use_p010
    }

    pub(super) fn config_summary(&self) -> &AmfConfigSummary {
        &self.config_summary
    }

    #[allow(dead_code)]
    pub(super) fn extradata(&self) -> &[u8] {
        &self.extradata
    }

    #[allow(dead_code)]
    pub(super) fn flush(&mut self) {
        let _ = self.encoder.flush();
    }

    /// Dynamically updates target bitrate, peak bitrate, and VBV buffer size
    /// without reinitializing the AMF encoder component. Returns the updated
    /// VBV buffer size in KiB.
    pub(super) fn set_bitrate(&mut self, bitrate: u32) -> Result<u32> {
        let vbv_bits = amf_effective_vbv_bits(bitrate, self.fps, self.vbv_override_kb);
        let vbv_kb = vbv_bits / (8 * 1024);
        let peak_bitrate = amf_max_bitrate(bitrate, self.rc_mode);

        let (target_prop, peak_prop, vbv_prop) = match self.codec {
            Codec::H264 => (
                &AMF_VIDEO_ENCODER_TARGET_BITRATE[..],
                &AMF_VIDEO_ENCODER_PEAK_BITRATE[..],
                &AMF_VIDEO_ENCODER_VBV_BUFFER_SIZE[..],
            ),
            Codec::Hevc => (
                &AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE[..],
                &AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE[..],
                &AMF_VIDEO_ENCODER_HEVC_VBV_BUFFER_SIZE[..],
            ),
            Codec::Av1 => (
                &AMF_VIDEO_ENCODER_AV1_TARGET_BITRATE[..],
                &AMF_VIDEO_ENCODER_AV1_PEAK_BITRATE[..],
                &AMF_VIDEO_ENCODER_AV1_VBV_BUFFER_SIZE[..],
            ),
        };

        // Preserve AMF's PeakBitrate >= TargetBitrate invariant during live updates:
        // raise PeakBitrate before raising TargetBitrate, or lower TargetBitrate
        // before lowering PeakBitrate.
        if bitrate >= self.active_bitrate {
            let _ = self.encoder.set_i64(peak_prop, i64::from(peak_bitrate));
            check_amf(
                self.encoder.set_i64(target_prop, i64::from(bitrate)),
                "AMF dynamic TargetBitrate update",
            )?;
        } else {
            check_amf(
                self.encoder.set_i64(target_prop, i64::from(bitrate)),
                "AMF dynamic TargetBitrate update",
            )?;
            let _ = self.encoder.set_i64(peak_prop, i64::from(peak_bitrate));
        }
        let _ = self.encoder.set_i64(vbv_prop, i64::from(vbv_bits));

        self.active_bitrate = bitrate;
        self.config_summary.vbv_kb = vbv_kb;
        Ok(vbv_kb)
    }

    /// Zero-copy submits an `ID3D11Texture2D` (NV12 or P010) to AMF and awaits
    /// the encoded bitstream buffer synchronously for minimum latency.
    ///
    /// Returns `Ok(true)` if an encoded frame was delivered to `on_packet`, or
    /// `Ok(false)` if AMF requested more input (`AMF_NEED_MORE_INPUT`).
    pub(super) fn encode_texture<F>(
        &mut self,
        texture: &ID3D11Texture2D,
        _dxgi_format: i32,
        timestamp_100ns: i64,
        duration_100ns: i64,
        force_keyframe: bool,
        on_packet: F,
    ) -> Result<bool>
    where
        F: FnOnce(&[u8], i64, AmfFrameInfo),
    {
        let surface = self.context.wrap_dx11_texture(texture)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Width != self.width || desc.Height != self.height {
            surface.set_crop(0, 0, self.width as i32, self.height as i32);
        }
        surface.set_pts(timestamp_100ns);
        surface.set_duration(duration_100ns.max(1));
        let _ = surface.set_i64(&AMF_REMOTERS_PTS_PROP, timestamp_100ns);

        // Keep AUD insertion disabled consistently on every frame. Toggling
        // InsertAUD between `false` on forced keyframes and the driver default
        // (`true`) on subsequent frames causes AMD VCN to emit a spurious
        // IDR/CRA frame with headers on the frame immediately following an IDR.
        match self.codec {
            Codec::H264 => {
                let _ = surface.set_bool(&AMF_VIDEO_ENCODER_INSERT_AUD, false);
                if force_keyframe {
                    let _ = surface.set_bool(&AMF_VIDEO_ENCODER_INSERT_SPS, true);
                    let _ = surface.set_bool(&AMF_VIDEO_ENCODER_INSERT_PPS, true);
                    let _ = surface.set_i64(
                        &AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE,
                        AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR,
                    );
                }
            }
            Codec::Hevc => {
                let _ = surface.set_bool(&AMF_VIDEO_ENCODER_HEVC_INSERT_AUD, false);
                if force_keyframe {
                    let _ = surface.set_bool(&AMF_VIDEO_ENCODER_HEVC_INSERT_HEADER, true);
                    let _ = surface.set_i64(
                        &AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE,
                        AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR,
                    );
                }
            }
            Codec::Av1 => {
                if force_keyframe {
                    let _ =
                        surface.set_bool(&AMF_VIDEO_ENCODER_AV1_FORCE_INSERT_SEQUENCE_HEADER, true);
                    let _ = surface.set_i64(
                        &AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE,
                        AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_KEY,
                    );
                }
            }
        }

        // Submit input (handling transient AMF_INPUT_FULL by draining any stale
        // output buffer first).
        let mut submit_res = self.encoder.submit_input(&surface);
        let mut retries = 0usize;
        while submit_res == AMF_INPUT_FULL && retries < AMF_MAX_INPUT_FULL_RETRIES {
            retries += 1;
            let _ = self.encoder.query_output();
            if !self.query_timeout_supported {
                thread::sleep(Duration::from_micros(500));
            }
            submit_res = self.encoder.submit_input(&surface);
        }
        // Release our AMFSurface handle immediately; AMF retains its internal
        // reference until encoding completes.
        drop(surface);

        if submit_res == AMF_NEED_MORE_INPUT {
            return Ok(false);
        }
        check_amf(submit_res, "AMFComponent::SubmitInput")?;

        // Poll QueryOutput until the encoded frame arrives or timeout expires.
        let deadline = Instant::now() + Duration::from_millis(u64::from(AMF_QUERY_WAIT_TIMEOUT_MS));
        let buffer = loop {
            let (qres, maybe_data) = self.encoder.query_output();
            if let Some(data) = maybe_data {
                break data.into_buffer()?;
            }
            match qres {
                AMF_REPEAT | AMF_OK => {
                    if Instant::now() >= deadline {
                        bail!(
                            "AMF QueryOutput timed out after {} ms waiting for {:?} frame.",
                            AMF_QUERY_WAIT_TIMEOUT_MS,
                            self.codec
                        );
                    }
                    if !self.query_timeout_supported {
                        thread::sleep(Duration::from_micros(500));
                    }
                }
                AMF_EOF => return Ok(false),
                err => {
                    check_amf(err, "AMFComponent::QueryOutput")?;
                    return Ok(false);
                }
            }
        };

        let (output_data_type, is_keyframe, avg_qp) = match self.codec {
            Codec::H264 => {
                let dt = buffer
                    .get_i64(&AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE)
                    .unwrap_or(-1);
                let qp = buffer
                    .get_i64(&AMF_VIDEO_ENCODER_STATISTIC_AVERAGE_QP)
                    .and_then(|v| u32::try_from(v).ok());
                (
                    dt,
                    force_keyframe || dt == AMF_VIDEO_ENCODER_OUTPUT_DATA_TYPE_IDR,
                    qp,
                )
            }
            Codec::Hevc => {
                let dt = buffer
                    .get_i64(&AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE)
                    .unwrap_or(-1);
                let qp = buffer
                    .get_i64(&AMF_VIDEO_ENCODER_HEVC_STATISTIC_AVERAGE_QP)
                    .and_then(|v| u32::try_from(v).ok());
                (
                    dt,
                    force_keyframe || dt == AMF_VIDEO_ENCODER_HEVC_OUTPUT_DATA_TYPE_IDR,
                    qp,
                )
            }
            Codec::Av1 => {
                let dt = buffer
                    .get_i64(&AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE)
                    .unwrap_or(-1);
                let qp = buffer
                    .get_i64(&AMF_VIDEO_ENCODER_AV1_STATISTIC_AVERAGE_Q_INDEX)
                    .and_then(av1_qindex_to_qp);
                (
                    dt,
                    force_keyframe || dt == AMF_VIDEO_ENCODER_AV1_OUTPUT_FRAME_TYPE_KEY,
                    qp,
                )
            }
        };

        let out_time = buffer.get_i64(&AMF_REMOTERS_PTS_PROP).unwrap_or_else(|| {
            let pts = buffer.pts();
            if pts >= 0 { pts } else { timestamp_100ns }
        });

        let raw_slice = buffer.as_slice();
        let payload = maybe_prepend_extradata(
            self.codec,
            raw_slice,
            &self.extradata,
            is_keyframe,
            &mut self.packet_scratch,
        );
        let info = AmfFrameInfo {
            bytes: payload.len(),
            is_keyframe,
            output_data_type,
            avg_qp,
        };
        on_packet(payload, out_time, info);
        drop(buffer);
        Ok(true)
    }
}
