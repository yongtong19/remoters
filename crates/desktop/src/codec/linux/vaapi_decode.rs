//! Linux VA-API hardware video decode -> DRM_PRIME_2 DMA-BUF -> Vulkan
//! `VK_EXT_external_memory_dma_buf` zero-copy pipeline into GPUI's Blade
//! `LinuxSurface` (`fs_surface`).
//!
//! Zero build-time C dependencies: dynamically loads `libva.so.2`,
//! `libva-drm.so.2`, `libdrm.so.2`, `libvulkan.so.1`, and `libavcodec.so` at
//! runtime via `dlopen`/`dlsym`.
//!
//! All VA-API C ABI structs, DRM_PRIME_2 FourCC/modifier parsers, H.264/HEVC/AV1
//! profile selection helpers, and backend priority resolvers are pure Rust so
//! unit tests run cleanly cross-platform (including macOS via `cargo test` and
//! `rustc --edition 2024 --test -D warnings crates/desktop/src/codec/linux/vaapi_decode.rs`).

#![allow(dead_code)]

use core::ffi::{c_char, c_int, c_uint, c_void};

// ---------------------------------------------------------------------------
// VA-API 1.x C ABI Constants & Types (`va/va.h`, `va/va_drmcommon.h`, LP64)
// ---------------------------------------------------------------------------

pub type VaDisplay = *mut c_void;
pub type VaStatus = c_int;
pub type VaProfile = c_int;
pub type VaEntrypoint = c_int;
pub type VaConfigId = c_uint;
pub type VaContextId = c_uint;
pub type VaSurfaceId = c_uint;

pub const VA_STATUS_SUCCESS: VaStatus = 0x0000_0000;
pub const VA_INVALID_ID: c_uint = 0xffff_ffff;

/// `VAEntrypointVLD` — Variable Length Decoding (hardware bitstream decode).
pub const VA_ENTRYPOINT_VLD: VaEntrypoint = 1;

/// `VAProfile` values from `va/va.h`.
pub const VA_PROFILE_H264_MAIN: VaProfile = 6;
pub const VA_PROFILE_H264_HIGH: VaProfile = 7;
pub const VA_PROFILE_H264_CONSTRAINED_BASELINE: VaProfile = 13;
pub const VA_PROFILE_HEVC_MAIN: VaProfile = 17;
pub const VA_PROFILE_HEVC_MAIN10: VaProfile = 18;
pub const VA_PROFILE_AV1_PROFILE0: VaProfile = 32;

/// `VA_RT_FORMAT_*` surface chroma/bit-depth masks.
pub const VA_RT_FORMAT_YUV420: u32 = 0x0000_0001;
pub const VA_RT_FORMAT_YUV420_10: u32 = 0x0000_0100;

/// `vaExportSurfaceHandle` memory type & flags (`va/va.h`, `va/va_drmcommon.h`).
pub const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;
pub const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
pub const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;
pub const VA_EXPORT_SURFACE_COMPOSED_LAYERS: u32 = 0x0008;

/// FourCC helpers and DRM / VA pixel formats.
pub const fn drm_fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const VA_FOURCC_NV12: u32 = drm_fourcc(b'N', b'V', b'1', b'2');
pub const VA_FOURCC_P010: u32 = drm_fourcc(b'P', b'0', b'1', b'0');
pub const DRM_FORMAT_NV12: u32 = VA_FOURCC_NV12;
pub const DRM_FORMAT_P010: u32 = VA_FOURCC_P010;
pub const DRM_FORMAT_R8: u32 = drm_fourcc(b'R', b'8', b' ', b' ');
pub const DRM_FORMAT_GR88: u32 = drm_fourcc(b'G', b'R', b'8', b'8');
pub const DRM_FORMAT_R16: u32 = drm_fourcc(b'R', b'1', b'6', b' ');
pub const DRM_FORMAT_GR1616: u32 = drm_fourcc(b'G', b'R', b'3', b'2');

/// DRM format modifier constants (`drm_fourcc.h`).
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Vendor-prefixed DRM format modifier vendor byte (`modifier >> 56`).
pub const DRM_FORMAT_MOD_VENDOR_NONE: u8 = 0x00;
pub const DRM_FORMAT_MOD_VENDOR_INTEL: u8 = 0x01;
pub const DRM_FORMAT_MOD_VENDOR_AMD: u8 = 0x02;
pub const DRM_FORMAT_MOD_VENDOR_NVIDIA: u8 = 0x03;

/// Candidate DRM render nodes probed when opening a VA-API hardware display.
pub const DRM_RENDER_NODE_CANDIDATES: &[&str] = &[
    "/dev/dri/renderD128",
    "/dev/dri/renderD129",
    "/dev/dri/renderD130",
    "/dev/dri/renderD131",
    "/dev/dri/renderD132",
    "/dev/dri/renderD133",
    "/dev/dri/renderD134",
    "/dev/dri/renderD135",
];

/// `VAConfigAttrib` (`va/va.h`, size = 8, align = 4).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VaConfigAttrib {
    pub attrib_type: c_int,
    pub value: u32,
}

/// `VAGenericValue` (`va/va.h`, size = 16, align = 8 on LP64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VaGenericValue {
    pub value_type: c_int,
    pub _pad: c_int,
    pub value: u64,
}

/// `VASurfaceAttrib` (`va/va.h`, size = 24, align = 8 on LP64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VaSurfaceAttrib {
    pub attrib_type: c_int,
    pub flags: u32,
    pub value: VaGenericValue,
}

/// Object entry inside `VADRMPRIMESurfaceDescriptor` (`va/va_drmcommon.h`, size = 16).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VaDrmPrimeObject {
    pub fd: c_int,
    pub size: u32,
    pub drm_format_modifier: u64,
}

/// Layer entry inside `VADRMPRIMESurfaceDescriptor` (`va/va_drmcommon.h`, size = 56).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VaDrmPrimeLayer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

/// `VADRMPRIMESurfaceDescriptor` (`va/va_drmcommon.h`, size = 312, align = 8).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VaDrmPrimeSurfaceDescriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [VaDrmPrimeObject; 4],
    pub num_layers: u32,
    pub layers: [VaDrmPrimeLayer; 4],
}

/// `drmVersion` returned by `drmGetVersion` (`xf86drm.h`, LP64).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DrmVersion {
    pub version_major: c_int,
    pub version_minor: c_int,
    pub version_patchlevel: c_int,
    pub name_len: c_int,
    pub name: *mut c_char,
    pub date_len: c_int,
    pub _pad0: c_int,
    pub date: *mut c_char,
    pub desc_len: c_int,
    pub _pad1: c_int,
    pub desc: *mut c_char,
}

// ---------------------------------------------------------------------------
// Pure-Rust Codec Profiles, DRM_PRIME_2 Parsing & Backend Priority Selection
// ---------------------------------------------------------------------------

/// Pure-Rust codec selector mirroring `remoters_core::video::Codec` so tests run
/// standalone without external crate dependencies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaapiCodec {
    H264,
    Hevc,
    Av1,
}

#[cfg(target_os = "linux")]
impl From<remoters_core::video::Codec> for VaapiCodec {
    fn from(codec: remoters_core::video::Codec) -> Self {
        match codec {
            remoters_core::video::Codec::H264 => Self::H264,
            remoters_core::video::Codec::Hevc => Self::Hevc,
            remoters_core::video::Codec::Av1 => Self::Av1,
        }
    }
}

/// Pixel format exported from VA-API via `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaapiPixelFormat {
    Nv12,
    P010,
}

impl VaapiPixelFormat {
    pub const fn from_fourcc(fourcc: u32) -> Option<Self> {
        match fourcc {
            VA_FOURCC_NV12 => Some(Self::Nv12),
            VA_FOURCC_P010 => Some(Self::P010),
            _ => None,
        }
    }

    pub const fn bytes_per_component(self) -> u32 {
        match self {
            Self::Nv12 => 1,
            Self::P010 => 2,
        }
    }
}

/// Returns ordered candidate `VAProfile`s to query for `VAEntrypointVLD` decode support.
pub const fn candidate_va_profiles(codec: VaapiCodec, ten_bit: bool) -> &'static [VaProfile] {
    match (codec, ten_bit) {
        (VaapiCodec::H264, _) => &[
            VA_PROFILE_H264_HIGH,
            VA_PROFILE_H264_MAIN,
            VA_PROFILE_H264_CONSTRAINED_BASELINE,
        ],
        (VaapiCodec::Hevc, true) => &[VA_PROFILE_HEVC_MAIN10],
        (VaapiCodec::Hevc, false) => &[VA_PROFILE_HEVC_MAIN, VA_PROFILE_HEVC_MAIN10],
        (VaapiCodec::Av1, _) => &[VA_PROFILE_AV1_PROFILE0],
    }
}

/// Selects the best supported `VAProfile` for `codec` given the driver's reported
/// profile list (filtering out unsupported profiles in priority order).
pub fn select_va_profile(
    codec: VaapiCodec,
    ten_bit: bool,
    supported_profiles: &[VaProfile],
) -> Option<VaProfile> {
    candidate_va_profiles(codec, ten_bit)
        .iter()
        .copied()
        .find(|cand| supported_profiles.contains(cand))
}

/// Returns whether a DRM format modifier represents linear (non-tiled) memory.
pub const fn drm_modifier_is_linear(modifier: u64) -> bool {
    modifier == DRM_FORMAT_MOD_LINEAR || modifier == DRM_FORMAT_MOD_INVALID
}

/// Returns the vendor identifier byte embedded in the top 8 bits of a DRM modifier.
pub const fn drm_modifier_vendor(modifier: u64) -> u8 {
    if modifier == DRM_FORMAT_MOD_INVALID {
        return DRM_FORMAT_MOD_VENDOR_NONE;
    }
    (modifier >> 56) as u8
}

/// Parsed single plane extracted from a `VADRMPRIMESurfaceDescriptor`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DrmPrimePlane {
    pub fd: c_int,
    pub object_index: u32,
    pub object_size: u32,
    pub offset: u32,
    pub pitch: u32,
    pub modifier: u64,
    pub is_linear: bool,
    pub drm_format: u32,
}

/// Validated two-plane (Y + interleaved CbCr) DMA-BUF surface ready for Vulkan import.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParsedDrmPrimeSurface {
    pub pixel_format: VaapiPixelFormat,
    pub width: u32,
    pub height: u32,
    pub y_plane: DrmPrimePlane,
    pub uv_plane: DrmPrimePlane,
}

/// Validates and parses a `VADRMPRIMESurfaceDescriptor` returned by
/// `vaExportSurfaceHandle(VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)` in either
/// `SEPARATE_LAYERS` (2 layers x 1 plane) or `COMPOSED_LAYERS` (1 layer x 2 planes) form.
pub fn parse_drm_prime_surface_descriptor(
    desc: &VaDrmPrimeSurfaceDescriptor,
) -> std::result::Result<ParsedDrmPrimeSurface, &'static str> {
    if desc.width < 2 || desc.height < 2 || desc.width > 16_384 || desc.height > 16_384 {
        return Err("DRM_PRIME_2 descriptor dimensions out of range");
    }
    let pixel_format = VaapiPixelFormat::from_fourcc(desc.fourcc)
        .ok_or("DRM_PRIME_2 descriptor FourCC is neither NV12 nor P010")?;
    if desc.num_objects == 0 || desc.num_objects > 4 {
        return Err("DRM_PRIME_2 descriptor num_objects must be in 1..=4");
    }
    if desc.num_layers == 0 || desc.num_layers > 4 {
        return Err("DRM_PRIME_2 descriptor num_layers must be in 1..=4");
    }

    let extract_plane = |layer: &VaDrmPrimeLayer,
                         plane_idx: usize,
                         expected_fmt: u32|
     -> std::result::Result<DrmPrimePlane, &'static str> {
        let obj_idx = layer.object_index[plane_idx];
        if obj_idx >= desc.num_objects {
            return Err("DRM_PRIME_2 plane object_index out of bounds");
        }
        let obj = desc.objects[obj_idx as usize];
        if obj.fd < 0 {
            return Err("DRM_PRIME_2 object contains negative fd");
        }
        let pitch = layer.pitch[plane_idx];
        let offset = layer.offset[plane_idx];
        if pitch == 0 {
            return Err("DRM_PRIME_2 plane pitch is zero");
        }
        if obj.size > 0 && offset >= obj.size {
            return Err("DRM_PRIME_2 plane offset exceeds object size");
        }
        Ok(DrmPrimePlane {
            fd: obj.fd,
            object_index: obj_idx,
            object_size: obj.size,
            offset,
            pitch,
            modifier: obj.drm_format_modifier,
            is_linear: drm_modifier_is_linear(obj.drm_format_modifier),
            drm_format: if layer.drm_format != 0 {
                layer.drm_format
            } else {
                expected_fmt
            },
        })
    };

    let (expected_y_fmt, expected_uv_fmt) = match pixel_format {
        VaapiPixelFormat::Nv12 => (DRM_FORMAT_R8, DRM_FORMAT_GR88),
        VaapiPixelFormat::P010 => (DRM_FORMAT_R16, DRM_FORMAT_GR1616),
    };

    let (y_plane, uv_plane) = if desc.num_layers >= 2 {
        // VA_EXPORT_SURFACE_SEPARATE_LAYERS: layer 0 = Y, layer 1 = UV.
        if desc.layers[0].num_planes < 1 || desc.layers[1].num_planes < 1 {
            return Err("DRM_PRIME_2 separate layers missing planes");
        }
        (
            extract_plane(&desc.layers[0], 0, expected_y_fmt)?,
            extract_plane(&desc.layers[1], 0, expected_uv_fmt)?,
        )
    } else {
        // VA_EXPORT_SURFACE_COMPOSED_LAYERS: layer 0 has plane 0 (Y) and plane 1 (UV).
        if desc.layers[0].num_planes < 2 {
            return Err("DRM_PRIME_2 composed layer must have at least 2 planes");
        }
        let mut y = extract_plane(&desc.layers[0], 0, expected_y_fmt)?;
        let mut uv = extract_plane(&desc.layers[0], 1, expected_uv_fmt)?;
        y.drm_format = expected_y_fmt;
        uv.drm_format = expected_uv_fmt;
        (y, uv)
    };

    Ok(ParsedDrmPrimeSurface {
        pixel_format,
        width: desc.width,
        height: desc.height,
        y_plane,
        uv_plane,
    })
}

/// User override parsed from `REMOTERS_LINUX_DECODER=auto|nvdec|vaapi|ffmpeg`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LinuxDecoderPreference {
    #[default]
    Auto,
    Nvdec,
    Vaapi,
    Ffmpeg,
}

/// Resolved Linux viewer decoder backend selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxZeroCopyChoice {
    Nvdec,
    Vaapi,
    Ffmpeg,
}

/// Parses `REMOTERS_LINUX_DECODER` (`auto`, `nvdec`/`cuvid`, `vaapi`, `ffmpeg`/`software`).
pub fn parse_linux_decoder_preference(raw: Option<&str>) -> LinuxDecoderPreference {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return LinuxDecoderPreference::Auto;
    };
    match v.to_ascii_lowercase().as_str() {
        "nvdec" | "cuvid" => LinuxDecoderPreference::Nvdec,
        "vaapi" | "va-api" | "dmabuf" => LinuxDecoderPreference::Vaapi,
        "ffmpeg" | "software" => LinuxDecoderPreference::Ffmpeg,
        _ => LinuxDecoderPreference::Auto,
    }
}

/// Resolves the ordered Linux zero-copy decoder choice:
/// - Default (`auto`): `NVDEC` (NVIDIA) -> `VA-API DMA-BUF` (AMD/Intel/Mesa) -> `ffmpeg` fallback.
/// - Explicit `nvdec`: `NVDEC` -> `ffmpeg` fallback.
/// - Explicit `vaapi`: `VA-API DMA-BUF` -> `ffmpeg` fallback.
/// - Explicit `ffmpeg`/`software` or zero-copy disabled: `ffmpeg` directly.
pub const fn select_linux_decoder_backend(
    pref: LinuxDecoderPreference,
    zero_copy_enabled: bool,
    nvdec_available: bool,
    vaapi_available: bool,
) -> LinuxZeroCopyChoice {
    if !zero_copy_enabled {
        return LinuxZeroCopyChoice::Ffmpeg;
    }
    match pref {
        LinuxDecoderPreference::Auto => {
            if nvdec_available {
                LinuxZeroCopyChoice::Nvdec
            } else if vaapi_available {
                LinuxZeroCopyChoice::Vaapi
            } else {
                LinuxZeroCopyChoice::Ffmpeg
            }
        }
        LinuxDecoderPreference::Nvdec => {
            if nvdec_available {
                LinuxZeroCopyChoice::Nvdec
            } else {
                LinuxZeroCopyChoice::Ffmpeg
            }
        }
        LinuxDecoderPreference::Vaapi => {
            if vaapi_available {
                LinuxZeroCopyChoice::Vaapi
            } else {
                LinuxZeroCopyChoice::Ffmpeg
            }
        }
        LinuxDecoderPreference::Ffmpeg => LinuxZeroCopyChoice::Ffmpeg,
    }
}

/// Returns whether a DRM kernel driver name is suitable for hardware VA-API decode
/// (filtering out virtual/software DRM devices like `vgem` or `vkms`).
pub fn is_hardware_drm_driver(driver_name: &str) -> bool {
    let lower = driver_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    !matches!(
        lower.as_str(),
        "vgem" | "vkms" | "simpledrm" | "evdi" | "udl" | "ast" | "mgag200" | "bochs-drm"
    )
}

// ---------------------------------------------------------------------------
// Linux Runtime Implementation (dlopen libva + libva-drm + libdrm + libvulkan + libavcodec)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod runtime {
    use core::ffi::{CStr, c_char, c_int, c_void};
    use std::{
        ffi::CString,
        ptr,
        sync::{Arc, Mutex, OnceLock},
    };

    use anyhow::{Context, Result, anyhow, bail, ensure};
    use remoters_core::video::Codec;

    use super::*;
    use crate::codec::linux::cuvid_ffi::LinuxColorSpace;

    const RTLD_NOW: c_int = 2;
    const O_RDWR: c_int = 2;
    const O_CLOEXEC: c_int = 0x80000;
    const SURFACE_POOL_INITIAL_SLOTS: usize = 4;
    const SURFACE_POOL_MAX_SLOTS: usize = 6;

    // Vulkan 1.1 + external memory DMA-BUF C ABI constants
    const VK_SUCCESS: i32 = 0;
    const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
    const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
    const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
    const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: u32 = 3;
    const VK_STRUCTURE_TYPE_SUBMIT_INFO: u32 = 4;
    const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO: u32 = 5;
    const VK_STRUCTURE_TYPE_FENCE_CREATE_INFO: u32 = 8;
    const VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO: u32 = 12;
    const VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO: u32 = 14;
    const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: u32 = 39;
    const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
    const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
    const VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER: u32 = 45;
    const VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO: u32 = 1_000_072_001;
    const VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO: u32 = 1_000_072_000;
    const VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR: u32 = 1_000_074_000;
    const VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR: u32 = 1_000_074_001;
    const VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO: u32 = 1_000_127_001;
    const VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT: u32 = 1_000_158_004;

    const VK_API_VERSION_1_1: u32 = (1 << 22) | (1 << 12);
    const VK_QUEUE_GRAPHICS_BIT: u32 = 0x01;
    const VK_QUEUE_TRANSFER_BIT: u32 = 0x04;
    const VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT: u32 = 0x01;
    const VK_BUFFER_USAGE_TRANSFER_DST_BIT: u32 = 0x02;
    const VK_IMAGE_TYPE_2D: u32 = 1;
    const VK_IMAGE_TILING_OPTIMAL: u32 = 0;
    const VK_IMAGE_TILING_LINEAR: u32 = 1;
    const VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT: u32 = 1_000_158_000;
    const VK_IMAGE_USAGE_TRANSFER_SRC_BIT: u32 = 0x01;
    const VK_IMAGE_USAGE_TRANSFER_DST_BIT: u32 = 0x02;
    const VK_SHARING_MODE_EXCLUSIVE: u32 = 0;
    const VK_IMAGE_LAYOUT_UNDEFINED: u32 = 0;
    const VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: u32 = 6;
    const VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: u32 = 7;
    const VK_IMAGE_ASPECT_COLOR_BIT: u32 = 0x01;
    const VK_FORMAT_R8_UNORM: u32 = 9;
    const VK_FORMAT_R8G8_UNORM: u32 = 16;
    const VK_FORMAT_R16_UNORM: u32 = 70;
    const VK_FORMAT_R16G16_UNORM: u32 = 77;
    const VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT: u32 = 0x0001;
    const VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT: u32 = 0x0200;
    const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: u32 = 0x02;
    const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
    const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: u32 = 0x01;
    const VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT: u32 = 0x0001;
    const VK_PIPELINE_STAGE_TRANSFER_BIT: u32 = 0x1000;
    const VK_ACCESS_TRANSFER_READ_BIT: u32 = 0x0800;
    const VK_ACCESS_TRANSFER_WRITE_BIT: u32 = 0x1000;
    const VK_QUEUE_FAMILY_IGNORED: u32 = 0xffff_ffff;
    const VK_FILTER_NEAREST: u32 = 0;

    unsafe extern "C" {
        fn open(pathname: *const c_char, flags: c_int, ...) -> c_int;
        fn close(fd: c_int) -> c_int;
        fn dup(oldfd: c_int) -> c_int;
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    unsafe fn open_so(names: &[&CStr]) -> Result<*mut c_void> {
        let mut last_err = String::new();
        for name in names {
            let h = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
            if !h.is_null() {
                return Ok(h);
            }
            let err_ptr = unsafe { dlerror() };
            if !err_ptr.is_null() {
                last_err = unsafe { CStr::from_ptr(err_ptr) }
                    .to_string_lossy()
                    .into_owned();
            }
        }
        bail!("dlopen failed ({last_err})")
    }

    unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T> {
        let sym = unsafe { dlsym(handle, name.as_ptr()) };
        ensure!(!sym.is_null(), "Missing symbol {:?}", name);
        Ok(unsafe { std::mem::transmute_copy(&sym) })
    }

    unsafe fn load_opt_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
        let sym = unsafe { dlsym(handle, name.as_ptr()) };
        if sym.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute_copy(&sym) })
        }
    }

    // -----------------------------------------------------------------------
    // libva + libva-drm + libdrm Runtime API
    // -----------------------------------------------------------------------

    #[derive(Clone, Copy)]
    struct VaApi {
        va_get_display_drm: unsafe extern "C" fn(c_int) -> VaDisplay,
        va_initialize: unsafe extern "C" fn(VaDisplay, *mut c_int, *mut c_int) -> VaStatus,
        va_terminate: unsafe extern "C" fn(VaDisplay) -> VaStatus,
        va_query_vendor_string: unsafe extern "C" fn(VaDisplay) -> *const c_char,
        va_max_num_profiles: unsafe extern "C" fn(VaDisplay) -> c_int,
        va_query_config_profiles:
            unsafe extern "C" fn(VaDisplay, *mut VaProfile, *mut c_int) -> VaStatus,
        va_max_num_entrypoints: unsafe extern "C" fn(VaDisplay) -> c_int,
        va_query_config_entrypoints:
            unsafe extern "C" fn(VaDisplay, VaProfile, *mut VaEntrypoint, *mut c_int) -> VaStatus,
        va_sync_surface: unsafe extern "C" fn(VaDisplay, VaSurfaceId) -> VaStatus,
        va_export_surface_handle:
            unsafe extern "C" fn(VaDisplay, VaSurfaceId, u32, u32, *mut c_void) -> VaStatus,
        drm_get_version: Option<unsafe extern "C" fn(c_int) -> *mut DrmVersion>,
        drm_free_version: Option<unsafe extern "C" fn(*mut DrmVersion)>,
    }

    unsafe impl Send for VaApi {}
    unsafe impl Sync for VaApi {}

    fn load_va_api() -> Result<&'static VaApi> {
        static API: OnceLock<std::result::Result<VaApi, String>> = OnceLock::new();
        match API.get_or_init(|| init_va_api().map_err(|e| format!("{e:#}"))) {
            Ok(api) => Ok(api),
            Err(msg) => Err(anyhow!("{msg}")),
        }
    }

    fn init_va_api() -> Result<VaApi> {
        let va =
            unsafe { open_so(&[c"libva.so.2", c"libva.so"]).context("libva.so.2 is unavailable")? };
        let va_drm = unsafe {
            open_so(&[c"libva-drm.so.2", c"libva-drm.so"])
                .context("libva-drm.so.2 is unavailable")?
        };
        let drm = unsafe { open_so(&[c"libdrm.so.2", c"libdrm.so"]).ok() };
        let (drm_get_version, drm_free_version) = match drm {
            Some(h) => unsafe {
                (
                    load_opt_sym(h, c"drmGetVersion"),
                    load_opt_sym(h, c"drmFreeVersion"),
                )
            },
            None => (None, None),
        };
        unsafe {
            Ok(VaApi {
                va_get_display_drm: load_sym(va_drm, c"vaGetDisplayDRM")?,
                va_initialize: load_sym(va, c"vaInitialize")?,
                va_terminate: load_sym(va, c"vaTerminate")?,
                va_query_vendor_string: load_sym(va, c"vaQueryVendorString")?,
                va_max_num_profiles: load_sym(va, c"vaMaxNumProfiles")?,
                va_query_config_profiles: load_sym(va, c"vaQueryConfigProfiles")?,
                va_max_num_entrypoints: load_sym(va, c"vaMaxNumEntrypoints")?,
                va_query_config_entrypoints: load_sym(va, c"vaQueryConfigEntrypoints")?,
                va_sync_surface: load_sym(va, c"vaSyncSurface")?,
                va_export_surface_handle: load_sym(va, c"vaExportSurfaceHandle")?,
                drm_get_version,
                drm_free_version,
            })
        }
    }

    struct OwnedVaDisplay {
        api: &'static VaApi,
        drm_fd: c_int,
        display: VaDisplay,
        node_path: String,
        vendor: String,
    }

    impl OwnedVaDisplay {
        fn open_for_codec(codec: Codec) -> Result<Self> {
            let api = load_va_api()?;
            let mut last_err = String::from("no /dev/dri/renderD* node available");
            for &path in DRM_RENDER_NODE_CANDIDATES {
                let Ok(cpath) = CString::new(path) else {
                    continue;
                };
                let fd = unsafe { open(cpath.as_ptr(), O_RDWR | O_CLOEXEC) };
                if fd < 0 {
                    continue;
                }
                if let (Some(get_ver), Some(free_ver)) = (api.drm_get_version, api.drm_free_version)
                {
                    let ver = unsafe { get_ver(fd) };
                    if !ver.is_null() {
                        let drv_name = if unsafe { !(*ver).name.is_null() && (*ver).name_len > 0 } {
                            let bytes = unsafe {
                                std::slice::from_raw_parts(
                                    (*ver).name.cast::<u8>(),
                                    (*ver).name_len as usize,
                                )
                            };
                            String::from_utf8_lossy(bytes).into_owned()
                        } else {
                            String::new()
                        };
                        unsafe { free_ver(ver) };
                        if !drv_name.is_empty() && !is_hardware_drm_driver(&drv_name) {
                            unsafe { close(fd) };
                            continue;
                        }
                    }
                }

                let dpy = unsafe { (api.va_get_display_drm)(fd) };
                if dpy.is_null() {
                    unsafe { close(fd) };
                    last_err = format!("vaGetDisplayDRM({path}) returned null");
                    continue;
                }
                let mut major = 0 as c_int;
                let mut minor = 0 as c_int;
                let st = unsafe { (api.va_initialize)(dpy, &mut major, &mut minor) };
                if st != VA_STATUS_SUCCESS {
                    unsafe {
                        (api.va_terminate)(dpy);
                        close(fd);
                    }
                    last_err = format!("vaInitialize({path}) failed (status=0x{st:x})");
                    continue;
                }
                let vendor = unsafe {
                    let p = (api.va_query_vendor_string)(dpy);
                    if p.is_null() {
                        "unknown".to_owned()
                    } else {
                        CStr::from_ptr(p).to_string_lossy().into_owned()
                    }
                };
                let owned = Self {
                    api,
                    drm_fd: fd,
                    display: dpy,
                    node_path: path.to_owned(),
                    vendor,
                };
                if owned.supports_vld(codec) {
                    return Ok(owned);
                }
                last_err = format!(
                    "VA-API node {path} ({}) lacks VAEntrypointVLD for {codec:?}",
                    owned.vendor
                );
            }
            bail!("VA-API hardware decode unavailable for {codec:?}: {last_err}")
        }

        fn supports_vld(&self, codec: Codec) -> bool {
            let max_profiles = unsafe { (self.api.va_max_num_profiles)(self.display) };
            if max_profiles <= 0 {
                return false;
            }
            let mut profiles = vec![0 as VaProfile; max_profiles as usize];
            let mut num_profiles = 0 as c_int;
            let st = unsafe {
                (self.api.va_query_config_profiles)(
                    self.display,
                    profiles.as_mut_ptr(),
                    &mut num_profiles,
                )
            };
            if st != VA_STATUS_SUCCESS || num_profiles <= 0 {
                return false;
            }
            profiles.truncate(num_profiles as usize);

            let max_eps = unsafe { (self.api.va_max_num_entrypoints)(self.display) };
            if max_eps <= 0 {
                return false;
            }
            let mut eps = vec![0 as VaEntrypoint; max_eps as usize];
            for &prof in candidate_va_profiles(codec.into(), false) {
                if !profiles.contains(&prof) {
                    continue;
                }
                let mut num_eps = 0 as c_int;
                let st = unsafe {
                    (self.api.va_query_config_entrypoints)(
                        self.display,
                        prof,
                        eps.as_mut_ptr(),
                        &mut num_eps,
                    )
                };
                if st == VA_STATUS_SUCCESS
                    && num_eps > 0
                    && eps[..num_eps as usize].contains(&VA_ENTRYPOINT_VLD)
                {
                    return true;
                }
            }
            false
        }
    }

    impl Drop for OwnedVaDisplay {
        fn drop(&mut self) {
            if !self.display.is_null() {
                unsafe { (self.api.va_terminate)(self.display) };
                self.display = ptr::null_mut();
            }
            if self.drm_fd >= 0 {
                unsafe { close(self.drm_fd) };
                self.drm_fd = -1;
            }
        }
    }

    /// Probes whether VA-API hardware decode (`VAEntrypointVLD`) + Vulkan DMA-BUF import
    /// runtime libraries are available for `codec`.
    pub fn probe_vaapi_decode(codec: Codec) -> bool {
        static CACHE: OnceLock<Mutex<[Option<bool>; 3]>> = OnceLock::new();
        let idx = match codec {
            Codec::H264 => 0,
            Codec::Hevc => 1,
            Codec::Av1 => 2,
        };
        let cache = CACHE.get_or_init(|| Mutex::new([None; 3]));
        if let Ok(guard) = cache.lock()
            && let Some(val) = guard[idx]
        {
            return val;
        }
        let ok = OwnedVaDisplay::open_for_codec(codec).is_ok()
            && load_avcodec_api().is_ok()
            && load_vk_loader().is_ok();
        if let Ok(mut guard) = cache.lock() {
            guard[idx] = Some(ok);
        }
        ok
    }

    // -----------------------------------------------------------------------
    // Runtime `libavcodec.so` + `libavutil.so` Bitstream-to-VASurface Parser
    // -----------------------------------------------------------------------

    #[repr(C)]
    struct AvOptionPrefix {
        name: *const c_char,
        help: *const c_char,
        offset: c_int,
        opt_type: c_int,
    }

    #[repr(C)]
    struct AvBufferRefPrefix {
        buffer: *mut c_void,
        data: *mut u8,
    }

    #[repr(C)]
    struct AvHwDeviceContextPrefix {
        av_class: *const c_void,
        internal: *mut c_void,
        dev_type: c_int,
        _pad: c_int,
        hwctx: *mut c_void,
    }

    #[repr(C)]
    struct AvVaapiDeviceContextPrefix {
        display: VaDisplay,
    }

    #[repr(C)]
    struct AvPacketPrefix {
        buf: *mut c_void,
        pts: i64,
        dts: i64,
        data: *mut u8,
        size: c_int,
    }

    #[repr(C)]
    struct AvFramePrefix {
        data: [*mut u8; 8],
        linesize: [c_int; 8],
        extended_data: *mut *mut u8,
        width: c_int,
        height: c_int,
        nb_samples: c_int,
        format: c_int,
    }

    #[derive(Clone, Copy)]
    struct AvCodecApi {
        avcodec_find_decoder_by_name: unsafe extern "C" fn(*const c_char) -> *const c_void,
        avcodec_alloc_context3: unsafe extern "C" fn(*const c_void) -> *mut c_void,
        avcodec_free_context: unsafe extern "C" fn(*mut *mut c_void),
        avcodec_open2: unsafe extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) -> c_int,
        avcodec_send_packet: unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int,
        avcodec_receive_frame: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
        av_packet_alloc: unsafe extern "C" fn() -> *mut c_void,
        av_packet_free: unsafe extern "C" fn(*mut *mut c_void),
        av_new_packet: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        av_packet_unref: unsafe extern "C" fn(*mut c_void),
        av_frame_alloc: unsafe extern "C" fn() -> *mut c_void,
        av_frame_free: unsafe extern "C" fn(*mut *mut c_void),
        av_frame_unref: unsafe extern "C" fn(*mut c_void),
        av_hwdevice_find_type_by_name: unsafe extern "C" fn(*const c_char) -> c_int,
        av_hwdevice_ctx_alloc: unsafe extern "C" fn(c_int) -> *mut c_void,
        av_hwdevice_ctx_init: unsafe extern "C" fn(*mut c_void) -> c_int,
        av_buffer_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        av_buffer_unref: unsafe extern "C" fn(*mut *mut c_void),
        av_get_pix_fmt: unsafe extern "C" fn(*const c_char) -> c_int,
        av_opt_find: unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            *const c_char,
            c_int,
            c_int,
        ) -> *const AvOptionPrefix,
        av_opt_set: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int) -> c_int,
        av_opt_set_int: unsafe extern "C" fn(*mut c_void, *const c_char, i64, c_int) -> c_int,
    }

    unsafe impl Send for AvCodecApi {}
    unsafe impl Sync for AvCodecApi {}

    fn load_avcodec_api() -> Result<&'static AvCodecApi> {
        static API: OnceLock<std::result::Result<AvCodecApi, String>> = OnceLock::new();
        match API.get_or_init(|| init_avcodec_api().map_err(|e| format!("{e:#}"))) {
            Ok(api) => Ok(api),
            Err(msg) => Err(anyhow!("{msg}")),
        }
    }

    fn init_avcodec_api() -> Result<AvCodecApi> {
        let avc = unsafe {
            open_so(&[
                c"libavcodec.so.61",
                c"libavcodec.so.60",
                c"libavcodec.so.59",
                c"libavcodec.so.58",
                c"libavcodec.so",
            ])
            .context("libavcodec.so is unavailable")?
        };
        // `libavcodec.so.N` pulls its matching `libavutil.so.M` via DT_NEEDED, so
        // `dlsym(avc, ...)` resolves the exact ABI-matched `libavutil` symbols.
        unsafe {
            Ok(AvCodecApi {
                avcodec_find_decoder_by_name: load_sym(avc, c"avcodec_find_decoder_by_name")?,
                avcodec_alloc_context3: load_sym(avc, c"avcodec_alloc_context3")?,
                avcodec_free_context: load_sym(avc, c"avcodec_free_context")?,
                avcodec_open2: load_sym(avc, c"avcodec_open2")?,
                avcodec_send_packet: load_sym(avc, c"avcodec_send_packet")?,
                avcodec_receive_frame: load_sym(avc, c"avcodec_receive_frame")?,
                av_packet_alloc: load_sym(avc, c"av_packet_alloc")?,
                av_packet_free: load_sym(avc, c"av_packet_free")?,
                av_new_packet: load_sym(avc, c"av_new_packet")?,
                av_packet_unref: load_sym(avc, c"av_packet_unref")?,
                av_frame_alloc: load_sym(avc, c"av_frame_alloc")?,
                av_frame_free: load_sym(avc, c"av_frame_free")?,
                av_frame_unref: load_sym(avc, c"av_frame_unref")?,
                av_hwdevice_find_type_by_name: load_sym(avc, c"av_hwdevice_find_type_by_name")?,
                av_hwdevice_ctx_alloc: load_sym(avc, c"av_hwdevice_ctx_alloc")?,
                av_hwdevice_ctx_init: load_sym(avc, c"av_hwdevice_ctx_init")?,
                av_buffer_ref: load_sym(avc, c"av_buffer_ref")?,
                av_buffer_unref: load_sym(avc, c"av_buffer_unref")?,
                av_get_pix_fmt: load_sym(avc, c"av_get_pix_fmt")?,
                av_opt_find: load_sym(avc, c"av_opt_find")?,
                av_opt_set: load_sym(avc, c"av_opt_set")?,
                av_opt_set_int: load_sym(avc, c"av_opt_set_int")?,
            })
        }
    }

    // -----------------------------------------------------------------------
    // Runtime `libvulkan.so.1` DMA-BUF (`VK_EXT_external_memory_dma_buf`) Bridge
    // -----------------------------------------------------------------------

    #[repr(C)]
    struct VkApplicationInfo {
        s_type: u32,
        p_next: *const c_void,
        p_application_name: *const c_char,
        application_version: u32,
        p_engine_name: *const c_char,
        engine_version: u32,
        api_version: u32,
    }

    #[repr(C)]
    struct VkInstanceCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        p_application_info: *const VkApplicationInfo,
        enabled_layer_count: u32,
        pp_enabled_layer_names: *const *const c_char,
        enabled_extension_count: u32,
        pp_enabled_extension_names: *const *const c_char,
    }

    #[repr(C)]
    struct VkExtensionProperties {
        extension_name: [c_char; 256],
        spec_version: u32,
    }

    #[repr(C)]
    struct VkQueueFamilyProperties {
        queue_flags: u32,
        queue_count: u32,
        timestamp_valid_bits: u32,
        min_image_transfer_granularity: [u32; 3],
    }

    #[repr(C)]
    struct VkPhysicalDeviceProperties {
        api_version: u32,
        driver_version: u32,
        vendor_id: u32,
        device_id: u32,
        device_type: u32,
        device_name: [c_char; 256],
        pipeline_cache_uuid: [u8; 16],
        _limits_and_sparse: [u8; 536],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VkMemoryType {
        property_flags: u32,
        heap_index: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VkMemoryHeap {
        size: u64,
        flags: u32,
        _pad: u32,
    }

    #[repr(C)]
    struct VkPhysicalDeviceMemoryProperties {
        memory_type_count: u32,
        memory_types: [VkMemoryType; 32],
        memory_heap_count: u32,
        _pad: u32,
        memory_heaps: [VkMemoryHeap; 16],
    }

    #[repr(C)]
    struct VkDeviceQueueCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        queue_family_index: u32,
        queue_count: u32,
        p_queue_priorities: *const f32,
    }

    #[repr(C)]
    struct VkDeviceCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        queue_create_info_count: u32,
        p_queue_create_infos: *const VkDeviceQueueCreateInfo,
        enabled_layer_count: u32,
        pp_enabled_layer_names: *const *const c_char,
        enabled_extension_count: u32,
        pp_enabled_extension_names: *const *const c_char,
        p_enabled_features: *const c_void,
    }

    #[repr(C)]
    struct VkExternalMemoryBufferCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        handle_types: u32,
    }

    #[repr(C)]
    struct VkBufferCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        size: u64,
        usage: u32,
        sharing_mode: u32,
        queue_family_index_count: u32,
        p_queue_family_indices: *const u32,
    }

    #[repr(C)]
    struct VkExternalMemoryImageCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        handle_types: u32,
    }

    #[repr(C)]
    struct VkSubresourceLayout {
        offset: u64,
        size: u64,
        row_pitch: u64,
        array_pitch: u64,
        depth_pitch: u64,
    }

    #[repr(C)]
    struct VkImageDrmFormatModifierExplicitCreateInfoEXT {
        s_type: u32,
        p_next: *const c_void,
        drm_format_modifier: u64,
        drm_format_modifier_plane_count: u32,
        _pad: u32,
        p_plane_layouts: *const VkSubresourceLayout,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VkExtent3D {
        width: u32,
        height: u32,
        depth: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VkOffset3D {
        x: i32,
        y: i32,
        z: i32,
    }

    #[repr(C)]
    struct VkImageCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        image_type: u32,
        format: u32,
        extent: VkExtent3D,
        mip_levels: u32,
        array_layers: u32,
        samples: u32,
        tiling: u32,
        usage: u32,
        sharing_mode: u32,
        queue_family_index_count: u32,
        p_queue_family_indices: *const u32,
        initial_layout: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct VkMemoryRequirements {
        size: u64,
        alignment: u64,
        memory_type_bits: u32,
        _pad: u32,
    }

    #[repr(C)]
    struct VkMemoryFdPropertiesKHR {
        s_type: u32,
        p_next: *mut c_void,
        memory_type_bits: u32,
        _pad: u32,
    }

    #[repr(C)]
    struct VkImportMemoryFdInfoKHR {
        s_type: u32,
        p_next: *const c_void,
        handle_type: u32,
        fd: c_int,
    }

    #[repr(C)]
    struct VkMemoryDedicatedAllocateInfo {
        s_type: u32,
        p_next: *const c_void,
        image: u64,
        buffer: u64,
    }

    #[repr(C)]
    struct VkMemoryAllocateInfo {
        s_type: u32,
        p_next: *const c_void,
        allocation_size: u64,
        memory_type_index: u32,
        _pad: u32,
    }

    #[repr(C)]
    struct VkCommandPoolCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        queue_family_index: u32,
    }

    #[repr(C)]
    struct VkCommandBufferAllocateInfo {
        s_type: u32,
        p_next: *const c_void,
        command_pool: u64,
        level: u32,
        command_buffer_count: u32,
    }

    #[repr(C)]
    struct VkCommandBufferBeginInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
        p_inheritance_info: *const c_void,
    }

    #[repr(C)]
    struct VkFenceCreateInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VkImageSubresourceRange {
        aspect_mask: u32,
        base_mip_level: u32,
        level_count: u32,
        base_array_layer: u32,
        layer_count: u32,
    }

    #[repr(C)]
    struct VkImageMemoryBarrier {
        s_type: u32,
        p_next: *const c_void,
        src_access_mask: u32,
        dst_access_mask: u32,
        old_layout: u32,
        new_layout: u32,
        src_queue_family_index: u32,
        dst_queue_family_index: u32,
        image: u64,
        subresource_range: VkImageSubresourceRange,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VkImageSubresourceLayers {
        aspect_mask: u32,
        mip_level: u32,
        base_array_layer: u32,
        layer_count: u32,
    }

    #[repr(C)]
    struct VkBufferImageCopy {
        buffer_offset: u64,
        buffer_row_length: u32,
        buffer_image_height: u32,
        image_subresource: VkImageSubresourceLayers,
        image_offset: VkOffset3D,
        image_extent: VkExtent3D,
    }

    #[repr(C)]
    struct VkImageBlit {
        src_subresource: VkImageSubresourceLayers,
        src_offsets: [VkOffset3D; 2],
        dst_subresource: VkImageSubresourceLayers,
        dst_offsets: [VkOffset3D; 2],
    }

    #[repr(C)]
    struct VkSubmitInfo {
        s_type: u32,
        p_next: *const c_void,
        wait_semaphore_count: u32,
        p_wait_semaphores: *const u64,
        p_wait_dst_stage_mask: *const u32,
        command_buffer_count: u32,
        p_command_buffers: *const *mut c_void,
        signal_semaphore_count: u32,
        p_signal_semaphores: *const u64,
    }

    type VkGetInstanceProcAddrFn =
        unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_void;
    type VkGetDeviceProcAddrFn = unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_void;

    #[derive(Clone, Copy)]
    struct VkLoader {
        get_instance_proc_addr: VkGetInstanceProcAddrFn,
    }

    unsafe impl Send for VkLoader {}
    unsafe impl Sync for VkLoader {}

    fn load_vk_loader() -> Result<&'static VkLoader> {
        static LOADER: OnceLock<std::result::Result<VkLoader, String>> = OnceLock::new();
        match LOADER.get_or_init(|| {
            let h = unsafe {
                open_so(&[c"libvulkan.so.1", c"libvulkan.so"])
                    .context("libvulkan.so.1 is unavailable")
                    .map_err(|e| format!("{e:#}"))?
            };
            let get_instance_proc_addr = unsafe {
                load_sym::<VkGetInstanceProcAddrFn>(h, c"vkGetInstanceProcAddr")
                    .map_err(|e| format!("{e:#}"))?
            };
            Ok(VkLoader {
                get_instance_proc_addr,
            })
        }) {
            Ok(l) => Ok(l),
            Err(msg) => Err(anyhow!("{msg}")),
        }
    }

    unsafe fn vk_inst_fn<T: Copy>(loader: &VkLoader, inst: *mut c_void, name: &CStr) -> Result<T> {
        let p = unsafe { (loader.get_instance_proc_addr)(inst, name.as_ptr()) };
        ensure!(!p.is_null(), "Missing Vulkan instance function {:?}", name);
        Ok(unsafe { std::mem::transmute_copy(&p) })
    }

    unsafe fn vk_dev_fn<T: Copy>(
        get_dev_proc: VkGetDeviceProcAddrFn,
        dev: *mut c_void,
        name: &CStr,
    ) -> Result<T> {
        let p = unsafe { get_dev_proc(dev, name.as_ptr()) };
        ensure!(!p.is_null(), "Missing Vulkan device function {:?}", name);
        Ok(unsafe { std::mem::transmute_copy(&p) })
    }

    #[derive(Clone, Copy)]
    struct VkDevFns {
        destroy_instance: unsafe extern "C" fn(*mut c_void, *const c_void),
        destroy_device: unsafe extern "C" fn(*mut c_void, *const c_void),
        get_device_queue: unsafe extern "C" fn(*mut c_void, u32, u32, *mut *mut c_void),
        create_buffer: unsafe extern "C" fn(
            *mut c_void,
            *const VkBufferCreateInfo,
            *const c_void,
            *mut u64,
        ) -> i32,
        destroy_buffer: unsafe extern "C" fn(*mut c_void, u64, *const c_void),
        get_buffer_memory_requirements:
            unsafe extern "C" fn(*mut c_void, u64, *mut VkMemoryRequirements),
        bind_buffer_memory: unsafe extern "C" fn(*mut c_void, u64, u64, u64) -> i32,
        create_image: unsafe extern "C" fn(
            *mut c_void,
            *const VkImageCreateInfo,
            *const c_void,
            *mut u64,
        ) -> i32,
        destroy_image: unsafe extern "C" fn(*mut c_void, u64, *const c_void),
        get_image_memory_requirements:
            unsafe extern "C" fn(*mut c_void, u64, *mut VkMemoryRequirements),
        bind_image_memory: unsafe extern "C" fn(*mut c_void, u64, u64, u64) -> i32,
        allocate_memory: unsafe extern "C" fn(
            *mut c_void,
            *const VkMemoryAllocateInfo,
            *const c_void,
            *mut u64,
        ) -> i32,
        free_memory: unsafe extern "C" fn(*mut c_void, u64, *const c_void),
        get_memory_fd_properties_khr:
            unsafe extern "C" fn(*mut c_void, u32, c_int, *mut VkMemoryFdPropertiesKHR) -> i32,
        create_command_pool: unsafe extern "C" fn(
            *mut c_void,
            *const VkCommandPoolCreateInfo,
            *const c_void,
            *mut u64,
        ) -> i32,
        destroy_command_pool: unsafe extern "C" fn(*mut c_void, u64, *const c_void),
        allocate_command_buffers: unsafe extern "C" fn(
            *mut c_void,
            *const VkCommandBufferAllocateInfo,
            *mut *mut c_void,
        ) -> i32,
        reset_command_buffer: unsafe extern "C" fn(*mut c_void, u32) -> i32,
        begin_command_buffer:
            unsafe extern "C" fn(*mut c_void, *const VkCommandBufferBeginInfo) -> i32,
        end_command_buffer: unsafe extern "C" fn(*mut c_void) -> i32,
        cmd_pipeline_barrier: unsafe extern "C" fn(
            *mut c_void,
            u32,
            u32,
            u32,
            u32,
            *const c_void,
            u32,
            *const c_void,
            u32,
            *const VkImageMemoryBarrier,
        ),
        cmd_copy_image_to_buffer:
            unsafe extern "C" fn(*mut c_void, u64, u32, u64, u32, *const VkBufferImageCopy),
        cmd_blit_image:
            unsafe extern "C" fn(*mut c_void, u64, u32, u64, u32, u32, *const VkImageBlit, u32),
        create_fence: unsafe extern "C" fn(
            *mut c_void,
            *const VkFenceCreateInfo,
            *const c_void,
            *mut u64,
        ) -> i32,
        destroy_fence: unsafe extern "C" fn(*mut c_void, u64, *const c_void),
        reset_fences: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> i32,
        wait_for_fences: unsafe extern "C" fn(*mut c_void, u32, *const u64, u32, u64) -> i32,
        queue_submit: unsafe extern "C" fn(*mut c_void, u32, *const VkSubmitInfo, u64) -> i32,
        device_wait_idle: unsafe extern "C" fn(*mut c_void) -> i32,
    }

    struct SharedVulkanBridge {
        instance: *mut c_void,
        device: *mut c_void,
        queue: *mut c_void,
        cmd_pool: u64,
        cmd_buf: *mut c_void,
        fence: u64,
        mem_props: VkPhysicalDeviceMemoryProperties,
        has_drm_modifier_ext: bool,
        has_graphics_queue: bool,
        fns: VkDevFns,
        lock: Mutex<()>,
    }

    unsafe impl Send for SharedVulkanBridge {}
    unsafe impl Sync for SharedVulkanBridge {}

    impl Drop for SharedVulkanBridge {
        fn drop(&mut self) {
            unsafe {
                if !self.device.is_null() {
                    let _ = (self.fns.device_wait_idle)(self.device);
                    if self.fence != 0 {
                        (self.fns.destroy_fence)(self.device, self.fence, ptr::null());
                    }
                    if self.cmd_pool != 0 {
                        (self.fns.destroy_command_pool)(self.device, self.cmd_pool, ptr::null());
                    }
                    (self.fns.destroy_device)(self.device, ptr::null());
                }
                if !self.instance.is_null() {
                    (self.fns.destroy_instance)(self.instance, ptr::null());
                }
            }
        }
    }

    impl SharedVulkanBridge {
        fn new(preferred_device_name: &str) -> Result<Arc<Self>> {
            let loader = load_vk_loader()?;
            let create_instance: unsafe extern "C" fn(
                *const VkInstanceCreateInfo,
                *const c_void,
                *mut *mut c_void,
            ) -> i32 = unsafe { vk_inst_fn(loader, ptr::null_mut(), c"vkCreateInstance")? };

            let app_info = VkApplicationInfo {
                s_type: VK_STRUCTURE_TYPE_APPLICATION_INFO,
                p_next: ptr::null(),
                p_application_name: c"remoters-vaapi-dmabuf".as_ptr(),
                application_version: 1,
                p_engine_name: c"remoters".as_ptr(),
                engine_version: 1,
                api_version: VK_API_VERSION_1_1,
            };
            let inst_ci = VkInstanceCreateInfo {
                s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                p_next: ptr::null(),
                flags: 0,
                p_application_info: &app_info,
                enabled_layer_count: 0,
                pp_enabled_layer_names: ptr::null(),
                enabled_extension_count: 0,
                pp_enabled_extension_names: ptr::null(),
            };
            let mut instance: *mut c_void = ptr::null_mut();
            let rc = unsafe { create_instance(&inst_ci, ptr::null(), &mut instance) };
            ensure!(
                rc == VK_SUCCESS && !instance.is_null(),
                "vkCreateInstance failed (rc={rc})."
            );

            let destroy_instance: unsafe extern "C" fn(*mut c_void, *const c_void) =
                unsafe { vk_inst_fn(loader, instance, c"vkDestroyInstance")? };

            let init_dev = (|| -> Result<Arc<Self>> {
                let enum_phys: unsafe extern "C" fn(
                    *mut c_void,
                    *mut u32,
                    *mut *mut c_void,
                ) -> i32 = unsafe { vk_inst_fn(loader, instance, c"vkEnumeratePhysicalDevices")? };
                let get_phys_props: unsafe extern "C" fn(
                    *mut c_void,
                    *mut VkPhysicalDeviceProperties,
                ) = unsafe { vk_inst_fn(loader, instance, c"vkGetPhysicalDeviceProperties")? };
                let get_mem_props: unsafe extern "C" fn(
                    *mut c_void,
                    *mut VkPhysicalDeviceMemoryProperties,
                ) = unsafe {
                    vk_inst_fn(loader, instance, c"vkGetPhysicalDeviceMemoryProperties")?
                };
                let get_q_props: unsafe extern "C" fn(
                    *mut c_void,
                    *mut u32,
                    *mut VkQueueFamilyProperties,
                ) = unsafe {
                    vk_inst_fn(
                        loader,
                        instance,
                        c"vkGetPhysicalDeviceQueueFamilyProperties",
                    )?
                };
                let enum_dev_exts: unsafe extern "C" fn(
                    *mut c_void,
                    *const c_char,
                    *mut u32,
                    *mut VkExtensionProperties,
                ) -> i32 = unsafe {
                    vk_inst_fn(loader, instance, c"vkEnumerateDeviceExtensionProperties")?
                };
                let create_device: unsafe extern "C" fn(
                    *mut c_void,
                    *const VkDeviceCreateInfo,
                    *const c_void,
                    *mut *mut c_void,
                ) -> i32 = unsafe { vk_inst_fn(loader, instance, c"vkCreateDevice")? };
                let get_dev_proc: VkGetDeviceProcAddrFn =
                    unsafe { vk_inst_fn(loader, instance, c"vkGetDeviceProcAddr")? };

                let mut phys_count = 0u32;
                let rc = unsafe { enum_phys(instance, &mut phys_count, ptr::null_mut()) };
                ensure!(
                    rc == VK_SUCCESS && phys_count > 0,
                    "No Vulkan physical devices available."
                );
                let mut phys_devs = vec![ptr::null_mut(); phys_count as usize];
                let rc = unsafe { enum_phys(instance, &mut phys_count, phys_devs.as_mut_ptr()) };
                ensure!(rc == VK_SUCCESS, "vkEnumeratePhysicalDevices failed.");

                let mut chosen: Option<(*mut c_void, bool, bool, u32, bool)> = None;
                for &pd in &phys_devs {
                    let mut props: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
                    unsafe { get_phys_props(pd, &mut props) };
                    let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
                        .to_string_lossy()
                        .into_owned();

                    let mut ext_count = 0u32;
                    if unsafe { enum_dev_exts(pd, ptr::null(), &mut ext_count, ptr::null_mut()) }
                        != VK_SUCCESS
                    {
                        continue;
                    }
                    let mut exts: Vec<VkExtensionProperties> = (0..ext_count)
                        .map(|_| unsafe { std::mem::zeroed() })
                        .collect();
                    if unsafe { enum_dev_exts(pd, ptr::null(), &mut ext_count, exts.as_mut_ptr()) }
                        != VK_SUCCESS
                    {
                        continue;
                    }
                    let has_ext = |needle: &str| {
                        exts.iter().any(|e| {
                            unsafe { CStr::from_ptr(e.extension_name.as_ptr()) }
                                .to_str()
                                .is_ok_and(|s| s == needle)
                        })
                    };
                    if !has_ext("VK_KHR_external_memory")
                        || !has_ext("VK_KHR_external_memory_fd")
                        || !has_ext("VK_EXT_external_memory_dma_buf")
                    {
                        continue;
                    }
                    let has_mod = has_ext("VK_EXT_image_drm_format_modifier");
                    let has_fmt_list = has_ext("VK_KHR_image_format_list");

                    let mut q_count = 0u32;
                    unsafe { get_q_props(pd, &mut q_count, ptr::null_mut()) };
                    let mut qs: Vec<VkQueueFamilyProperties> = (0..q_count)
                        .map(|_| unsafe { std::mem::zeroed() })
                        .collect();
                    unsafe { get_q_props(pd, &mut q_count, qs.as_mut_ptr()) };
                    let q_idx = qs
                        .iter()
                        .position(|q| (q.queue_flags & VK_QUEUE_GRAPHICS_BIT) != 0)
                        .map(|i| (i as u32, true))
                        .or_else(|| {
                            qs.iter()
                                .position(|q| (q.queue_flags & VK_QUEUE_TRANSFER_BIT) != 0)
                                .map(|i| (i as u32, false))
                        });
                    let Some((q_family, has_gfx)) = q_idx else {
                        continue;
                    };

                    let exact_match = !preferred_device_name.is_empty()
                        && name.eq_ignore_ascii_case(preferred_device_name);
                    if exact_match || chosen.is_none() {
                        chosen = Some((pd, has_mod, has_fmt_list, q_family, has_gfx));
                        if exact_match {
                            break;
                        }
                    }
                }

                let Some((
                    phys,
                    has_drm_modifier_ext,
                    has_image_format_list,
                    queue_family,
                    has_graphics_queue,
                )) = chosen
                else {
                    bail!("No Vulkan adapter exposes VK_EXT_external_memory_dma_buf.");
                };

                let mut mem_props: VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
                unsafe { get_mem_props(phys, &mut mem_props) };

                let mut dev_exts: Vec<*const c_char> = vec![
                    c"VK_KHR_external_memory".as_ptr(),
                    c"VK_KHR_external_memory_fd".as_ptr(),
                    c"VK_EXT_external_memory_dma_buf".as_ptr(),
                ];
                if has_drm_modifier_ext {
                    if has_image_format_list {
                        dev_exts.push(c"VK_KHR_image_format_list".as_ptr());
                    }
                    dev_exts.push(c"VK_EXT_image_drm_format_modifier".as_ptr());
                }

                let prio = 1.0f32;
                let q_ci = VkDeviceQueueCreateInfo {
                    s_type: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                    p_next: ptr::null(),
                    flags: 0,
                    queue_family_index: queue_family,
                    queue_count: 1,
                    p_queue_priorities: &prio,
                };
                let dev_ci = VkDeviceCreateInfo {
                    s_type: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                    p_next: ptr::null(),
                    flags: 0,
                    queue_create_info_count: 1,
                    p_queue_create_infos: &q_ci,
                    enabled_layer_count: 0,
                    pp_enabled_layer_names: ptr::null(),
                    enabled_extension_count: dev_exts.len() as u32,
                    pp_enabled_extension_names: dev_exts.as_ptr(),
                    p_enabled_features: ptr::null(),
                };
                let mut device: *mut c_void = ptr::null_mut();
                let rc = unsafe { create_device(phys, &dev_ci, ptr::null(), &mut device) };
                ensure!(
                    rc == VK_SUCCESS && !device.is_null(),
                    "vkCreateDevice(VK_EXT_external_memory_dma_buf) failed (rc={rc})."
                );

                let fns = unsafe {
                    VkDevFns {
                        destroy_instance,
                        destroy_device: vk_dev_fn(get_dev_proc, device, c"vkDestroyDevice")?,
                        get_device_queue: vk_dev_fn(get_dev_proc, device, c"vkGetDeviceQueue")?,
                        create_buffer: vk_dev_fn(get_dev_proc, device, c"vkCreateBuffer")?,
                        destroy_buffer: vk_dev_fn(get_dev_proc, device, c"vkDestroyBuffer")?,
                        get_buffer_memory_requirements: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkGetBufferMemoryRequirements",
                        )?,
                        bind_buffer_memory: vk_dev_fn(get_dev_proc, device, c"vkBindBufferMemory")?,
                        create_image: vk_dev_fn(get_dev_proc, device, c"vkCreateImage")?,
                        destroy_image: vk_dev_fn(get_dev_proc, device, c"vkDestroyImage")?,
                        get_image_memory_requirements: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkGetImageMemoryRequirements",
                        )?,
                        bind_image_memory: vk_dev_fn(get_dev_proc, device, c"vkBindImageMemory")?,
                        allocate_memory: vk_dev_fn(get_dev_proc, device, c"vkAllocateMemory")?,
                        free_memory: vk_dev_fn(get_dev_proc, device, c"vkFreeMemory")?,
                        get_memory_fd_properties_khr: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkGetMemoryFdPropertiesKHR",
                        )?,
                        create_command_pool: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkCreateCommandPool",
                        )?,
                        destroy_command_pool: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkDestroyCommandPool",
                        )?,
                        allocate_command_buffers: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkAllocateCommandBuffers",
                        )?,
                        reset_command_buffer: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkResetCommandBuffer",
                        )?,
                        begin_command_buffer: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkBeginCommandBuffer",
                        )?,
                        end_command_buffer: vk_dev_fn(get_dev_proc, device, c"vkEndCommandBuffer")?,
                        cmd_pipeline_barrier: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkCmdPipelineBarrier",
                        )?,
                        cmd_copy_image_to_buffer: vk_dev_fn(
                            get_dev_proc,
                            device,
                            c"vkCmdCopyImageToBuffer",
                        )?,
                        cmd_blit_image: vk_dev_fn(get_dev_proc, device, c"vkCmdBlitImage")?,
                        create_fence: vk_dev_fn(get_dev_proc, device, c"vkCreateFence")?,
                        destroy_fence: vk_dev_fn(get_dev_proc, device, c"vkDestroyFence")?,
                        reset_fences: vk_dev_fn(get_dev_proc, device, c"vkResetFences")?,
                        wait_for_fences: vk_dev_fn(get_dev_proc, device, c"vkWaitForFences")?,
                        queue_submit: vk_dev_fn(get_dev_proc, device, c"vkQueueSubmit")?,
                        device_wait_idle: vk_dev_fn(get_dev_proc, device, c"vkDeviceWaitIdle")?,
                    }
                };

                let mut queue: *mut c_void = ptr::null_mut();
                unsafe { (fns.get_device_queue)(device, queue_family, 0, &mut queue) };

                let pool_ci = VkCommandPoolCreateInfo {
                    s_type: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                    p_next: ptr::null(),
                    flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
                    queue_family_index: queue_family,
                };
                let mut cmd_pool = 0u64;
                let rc = unsafe {
                    (fns.create_command_pool)(device, &pool_ci, ptr::null(), &mut cmd_pool)
                };
                ensure!(rc == VK_SUCCESS, "vkCreateCommandPool failed (rc={rc}).");

                let alloc_ci = VkCommandBufferAllocateInfo {
                    s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                    p_next: ptr::null(),
                    command_pool: cmd_pool,
                    level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                    command_buffer_count: 1,
                };
                let mut cmd_buf: *mut c_void = ptr::null_mut();
                let rc = unsafe { (fns.allocate_command_buffers)(device, &alloc_ci, &mut cmd_buf) };
                ensure!(
                    rc == VK_SUCCESS,
                    "vkAllocateCommandBuffers failed (rc={rc})."
                );

                let fence_ci = VkFenceCreateInfo {
                    s_type: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
                    p_next: ptr::null(),
                    flags: 0,
                };
                let mut fence = 0u64;
                let rc = unsafe { (fns.create_fence)(device, &fence_ci, ptr::null(), &mut fence) };
                ensure!(rc == VK_SUCCESS, "vkCreateFence failed (rc={rc}).");

                Ok(Arc::new(Self {
                    instance,
                    device,
                    queue,
                    cmd_pool,
                    cmd_buf,
                    fence,
                    mem_props,
                    has_drm_modifier_ext,
                    has_graphics_queue,
                    fns,
                    lock: Mutex::new(()),
                }))
            })();

            match init_dev {
                Ok(bridge) => Ok(bridge),
                Err(err) => {
                    unsafe { destroy_instance(instance, ptr::null()) };
                    Err(err)
                }
            }
        }

        fn find_memory_type(&self, type_bits: u32, prefer_flags: u32) -> Option<u32> {
            let count = self.mem_props.memory_type_count.min(32);
            for i in 0..count {
                if (type_bits & (1u32 << i)) != 0
                    && (self.mem_props.memory_types[i as usize].property_flags & prefer_flags)
                        == prefer_flags
                {
                    return Some(i);
                }
            }
            for i in 0..count {
                if (type_bits & (1u32 << i)) != 0 {
                    return Some(i);
                }
            }
            None
        }

        fn import_opaque_fd_buffer(&self, fd: c_int, size: u64) -> Result<(u64, u64)> {
            let ext_ci = VkExternalMemoryBufferCreateInfo {
                s_type: VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO,
                p_next: ptr::null(),
                handle_types: VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
            };
            let buf_ci = VkBufferCreateInfo {
                s_type: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                p_next: (&ext_ci as *const VkExternalMemoryBufferCreateInfo).cast(),
                flags: 0,
                size,
                usage: VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
            };
            let mut buffer = 0u64;
            let rc =
                unsafe { (self.fns.create_buffer)(self.device, &buf_ci, ptr::null(), &mut buffer) };
            if rc != VK_SUCCESS {
                unsafe { close(fd) };
                bail!("vkCreateBuffer(OPAQUE_FD) failed (rc={rc}).");
            }

            let mut reqs = VkMemoryRequirements::default();
            unsafe { (self.fns.get_buffer_memory_requirements)(self.device, buffer, &mut reqs) };

            let mem_type = self
                .find_memory_type(reqs.memory_type_bits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)
                .ok_or_else(|| {
                    unsafe {
                        (self.fns.destroy_buffer)(self.device, buffer, ptr::null());
                        close(fd);
                    }
                    anyhow!("No compatible Vulkan memory type for OPAQUE_FD buffer.")
                })?;

            let import_info = VkImportMemoryFdInfoKHR {
                s_type: VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
                p_next: ptr::null(),
                handle_type: VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
                fd,
            };
            let alloc_info = VkMemoryAllocateInfo {
                s_type: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                p_next: (&import_info as *const VkImportMemoryFdInfoKHR).cast(),
                allocation_size: size.max(reqs.size),
                memory_type_index: mem_type,
                _pad: 0,
            };
            let mut mem = 0u64;
            let rc = unsafe {
                (self.fns.allocate_memory)(self.device, &alloc_info, ptr::null(), &mut mem)
            };
            if rc != VK_SUCCESS {
                unsafe {
                    (self.fns.destroy_buffer)(self.device, buffer, ptr::null());
                    close(fd);
                }
                bail!("vkAllocateMemory(OPAQUE_FD) failed (rc={rc}).");
            }

            let rc = unsafe { (self.fns.bind_buffer_memory)(self.device, buffer, mem, 0) };
            if rc != VK_SUCCESS {
                unsafe {
                    (self.fns.free_memory)(self.device, mem, ptr::null());
                    (self.fns.destroy_buffer)(self.device, buffer, ptr::null());
                }
                bail!("vkBindBufferMemory(OPAQUE_FD) failed (rc={rc}).");
            }
            Ok((buffer, mem))
        }

        fn import_dmabuf_plane_image(
            &self,
            plane: &DrmPrimePlane,
            width: u32,
            height: u32,
            vk_format: u32,
        ) -> Result<(u64, u64)> {
            let dup_fd = unsafe { dup(plane.fd) };
            ensure!(dup_fd >= 0, "dup() failed on DMA-BUF fd {}", plane.fd);

            let mut fd_props = VkMemoryFdPropertiesKHR {
                s_type: VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR,
                p_next: ptr::null_mut(),
                memory_type_bits: 0,
                _pad: 0,
            };
            let rc = unsafe {
                (self.fns.get_memory_fd_properties_khr)(
                    self.device,
                    VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                    dup_fd,
                    &mut fd_props,
                )
            };
            if rc != VK_SUCCESS {
                unsafe { close(dup_fd) };
                bail!("vkGetMemoryFdPropertiesKHR(DMA_BUF) failed (rc={rc}).");
            }

            let use_drm_modifier = self.has_drm_modifier_ext
                && (!plane.is_linear || plane.modifier == DRM_FORMAT_MOD_LINEAR);
            if !plane.is_linear && !self.has_drm_modifier_ext {
                unsafe { close(dup_fd) };
                bail!(
                    "DMA-BUF surface has tiled DRM modifier 0x{:016x} but VK_EXT_image_drm_format_modifier is unavailable.",
                    plane.modifier
                );
            }

            let layout = VkSubresourceLayout {
                offset: u64::from(plane.offset),
                size: 0,
                row_pitch: u64::from(plane.pitch),
                array_pitch: 0,
                depth_pitch: 0,
            };
            let mod_ci = VkImageDrmFormatModifierExplicitCreateInfoEXT {
                s_type: VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
                p_next: ptr::null(),
                drm_format_modifier: if plane.modifier == DRM_FORMAT_MOD_INVALID {
                    DRM_FORMAT_MOD_LINEAR
                } else {
                    plane.modifier
                },
                drm_format_modifier_plane_count: 1,
                _pad: 0,
                p_plane_layouts: &layout,
            };
            let ext_ci = VkExternalMemoryImageCreateInfo {
                s_type: VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
                p_next: if use_drm_modifier {
                    (&mod_ci as *const VkImageDrmFormatModifierExplicitCreateInfoEXT).cast()
                } else {
                    ptr::null()
                },
                handle_types: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let img_ci = VkImageCreateInfo {
                s_type: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                p_next: (&ext_ci as *const VkExternalMemoryImageCreateInfo).cast(),
                flags: 0,
                image_type: VK_IMAGE_TYPE_2D,
                format: vk_format,
                extent: VkExtent3D {
                    width,
                    height,
                    depth: 1,
                },
                mip_levels: 1,
                array_layers: 1,
                samples: 1,
                tiling: if use_drm_modifier {
                    VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT
                } else {
                    VK_IMAGE_TILING_LINEAR
                },
                usage: VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
                initial_layout: VK_IMAGE_LAYOUT_UNDEFINED,
            };

            let mut image = 0u64;
            let rc =
                unsafe { (self.fns.create_image)(self.device, &img_ci, ptr::null(), &mut image) };
            if rc != VK_SUCCESS {
                unsafe { close(dup_fd) };
                bail!(
                    "vkCreateImage(DMA_BUF, fmt={vk_format}, mod=0x{:x}) failed (rc={rc}).",
                    plane.modifier
                );
            }

            let mut reqs = VkMemoryRequirements::default();
            unsafe { (self.fns.get_image_memory_requirements)(self.device, image, &mut reqs) };
            let compatible_bits = reqs.memory_type_bits & fd_props.memory_type_bits;
            let Some(mem_type) =
                self.find_memory_type(compatible_bits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)
            else {
                unsafe {
                    (self.fns.destroy_image)(self.device, image, ptr::null());
                    close(dup_fd);
                }
                bail!("No compatible Vulkan memory type for DMA-BUF plane image.");
            };

            let dedicated = VkMemoryDedicatedAllocateInfo {
                s_type: VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
                p_next: ptr::null(),
                image,
                buffer: 0,
            };
            let import_info = VkImportMemoryFdInfoKHR {
                s_type: VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
                p_next: (&dedicated as *const VkMemoryDedicatedAllocateInfo).cast(),
                handle_type: VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                fd: dup_fd,
            };
            let alloc_size = reqs.size.max(u64::from(plane.object_size));
            let alloc_info = VkMemoryAllocateInfo {
                s_type: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                p_next: (&import_info as *const VkImportMemoryFdInfoKHR).cast(),
                allocation_size: alloc_size,
                memory_type_index: mem_type,
                _pad: 0,
            };
            let mut mem = 0u64;
            let rc = unsafe {
                (self.fns.allocate_memory)(self.device, &alloc_info, ptr::null(), &mut mem)
            };
            if rc != VK_SUCCESS {
                unsafe {
                    (self.fns.destroy_image)(self.device, image, ptr::null());
                    close(dup_fd);
                }
                bail!("vkAllocateMemory(DMA_BUF) failed (rc={rc}).");
            }

            let bind_offset = if use_drm_modifier {
                0
            } else {
                u64::from(plane.offset)
            };
            let rc = unsafe { (self.fns.bind_image_memory)(self.device, image, mem, bind_offset) };
            if rc != VK_SUCCESS {
                unsafe {
                    (self.fns.free_memory)(self.device, mem, ptr::null());
                    (self.fns.destroy_image)(self.device, image, ptr::null());
                }
                bail!("vkBindImageMemory(DMA_BUF) failed (rc={rc}).");
            }
            Ok((image, mem))
        }

        fn create_device_image(
            &self,
            width: u32,
            height: u32,
            vk_format: u32,
        ) -> Result<(u64, u64)> {
            let img_ci = VkImageCreateInfo {
                s_type: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                p_next: ptr::null(),
                flags: 0,
                image_type: VK_IMAGE_TYPE_2D,
                format: vk_format,
                extent: VkExtent3D {
                    width,
                    height,
                    depth: 1,
                },
                mip_levels: 1,
                array_layers: 1,
                samples: 1,
                tiling: VK_IMAGE_TILING_OPTIMAL,
                usage: VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
                initial_layout: VK_IMAGE_LAYOUT_UNDEFINED,
            };
            let mut image = 0u64;
            let rc =
                unsafe { (self.fns.create_image)(self.device, &img_ci, ptr::null(), &mut image) };
            ensure!(
                rc == VK_SUCCESS,
                "vkCreateImage(P010->NV12 scratch) failed."
            );
            let mut reqs = VkMemoryRequirements::default();
            unsafe { (self.fns.get_image_memory_requirements)(self.device, image, &mut reqs) };
            let Some(mem_type) =
                self.find_memory_type(reqs.memory_type_bits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)
            else {
                unsafe { (self.fns.destroy_image)(self.device, image, ptr::null()) };
                bail!("No device-local memory for P010->NV12 conversion image.");
            };
            let alloc_info = VkMemoryAllocateInfo {
                s_type: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                p_next: ptr::null(),
                allocation_size: reqs.size,
                memory_type_index: mem_type,
                _pad: 0,
            };
            let mut mem = 0u64;
            let rc = unsafe {
                (self.fns.allocate_memory)(self.device, &alloc_info, ptr::null(), &mut mem)
            };
            if rc != VK_SUCCESS {
                unsafe { (self.fns.destroy_image)(self.device, image, ptr::null()) };
                bail!("vkAllocateMemory(P010->NV12 scratch) failed.");
            }
            let rc = unsafe { (self.fns.bind_image_memory)(self.device, image, mem, 0) };
            if rc != VK_SUCCESS {
                unsafe {
                    (self.fns.free_memory)(self.device, mem, ptr::null());
                    (self.fns.destroy_image)(self.device, image, ptr::null());
                }
                bail!("vkBindImageMemory(P010->NV12 scratch) failed.");
            }
            Ok((image, mem))
        }

        fn copy_dmabuf_to_surface_slot(
            &self,
            parsed: &ParsedDrmPrimeSurface,
            slot: &VaapiSurfaceSlot,
        ) -> Result<()> {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let width = slot.surface.width();
            let height = slot.surface.height();
            let uv_w = width.div_ceil(2);
            let uv_h = height.div_ceil(2);
            let is_p010 = parsed.pixel_format == VaapiPixelFormat::P010;
            if is_p010 {
                ensure!(
                    self.has_graphics_queue,
                    "P010 DMA-BUF GPU conversion requires a Vulkan graphics queue."
                );
            }

            let (y_fmt, uv_fmt) = if is_p010 {
                (VK_FORMAT_R16_UNORM, VK_FORMAT_R16G16_UNORM)
            } else {
                (VK_FORMAT_R8_UNORM, VK_FORMAT_R8G8_UNORM)
            };

            let (y_img, y_mem) =
                self.import_dmabuf_plane_image(&parsed.y_plane, width, height, y_fmt)?;
            let uv_res = self.import_dmabuf_plane_image(&parsed.uv_plane, uv_w, uv_h, uv_fmt);
            let (uv_img, uv_mem) = match uv_res {
                Ok(v) => v,
                Err(err) => {
                    unsafe {
                        (self.fns.destroy_image)(self.device, y_img, ptr::null());
                        (self.fns.free_memory)(self.device, y_mem, ptr::null());
                    }
                    return Err(err);
                }
            };

            let mut p010_tmp: Option<((u64, u64), (u64, u64))> = None;
            let exec_res = (|| -> Result<()> {
                if is_p010 {
                    let y8 = self.create_device_image(width, height, VK_FORMAT_R8_UNORM)?;
                    let uv8 = match self.create_device_image(uv_w, uv_h, VK_FORMAT_R8G8_UNORM) {
                        Ok(v) => v,
                        Err(err) => {
                            unsafe {
                                (self.fns.destroy_image)(self.device, y8.0, ptr::null());
                                (self.fns.free_memory)(self.device, y8.1, ptr::null());
                            }
                            return Err(err);
                        }
                    };
                    p010_tmp = Some((y8, uv8));
                }

                unsafe {
                    let rc = (self.fns.reset_fences)(self.device, 1, &self.fence);
                    ensure!(rc == VK_SUCCESS, "vkResetFences failed.");
                    let rc = (self.fns.reset_command_buffer)(self.cmd_buf, 0);
                    ensure!(rc == VK_SUCCESS, "vkResetCommandBuffer failed.");
                    let begin = VkCommandBufferBeginInfo {
                        s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                        p_next: ptr::null(),
                        flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
                        p_inheritance_info: ptr::null(),
                    };
                    let rc = (self.fns.begin_command_buffer)(self.cmd_buf, &begin);
                    ensure!(rc == VK_SUCCESS, "vkBeginCommandBuffer failed.");
                }

                let subrange = VkImageSubresourceRange {
                    aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                };
                let make_barrier = |image: u64,
                                    src_access: u32,
                                    dst_access: u32,
                                    old_layout: u32,
                                    new_layout: u32| {
                    VkImageMemoryBarrier {
                        s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                        p_next: ptr::null(),
                        src_access_mask: src_access,
                        dst_access_mask: dst_access,
                        old_layout,
                        new_layout,
                        src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
                        dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
                        image,
                        subresource_range: VkImageSubresourceRange { ..subrange },
                    }
                };

                let init_barriers = [
                    make_barrier(
                        y_img,
                        0,
                        VK_ACCESS_TRANSFER_READ_BIT,
                        VK_IMAGE_LAYOUT_UNDEFINED,
                        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    ),
                    make_barrier(
                        uv_img,
                        0,
                        VK_ACCESS_TRANSFER_READ_BIT,
                        VK_IMAGE_LAYOUT_UNDEFINED,
                        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    ),
                ];
                unsafe {
                    (self.fns.cmd_pipeline_barrier)(
                        self.cmd_buf,
                        VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                        VK_PIPELINE_STAGE_TRANSFER_BIT,
                        0,
                        0,
                        ptr::null(),
                        0,
                        ptr::null(),
                        init_barriers.len() as u32,
                        init_barriers.as_ptr(),
                    );
                }

                let (src_y_img, src_uv_img) = if let Some(((y8, _), (uv8, _))) = p010_tmp {
                    let dst_barriers = [
                        make_barrier(
                            y8,
                            0,
                            VK_ACCESS_TRANSFER_WRITE_BIT,
                            VK_IMAGE_LAYOUT_UNDEFINED,
                            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                        ),
                        make_barrier(
                            uv8,
                            0,
                            VK_ACCESS_TRANSFER_WRITE_BIT,
                            VK_IMAGE_LAYOUT_UNDEFINED,
                            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                        ),
                    ];
                    unsafe {
                        (self.fns.cmd_pipeline_barrier)(
                            self.cmd_buf,
                            VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                            VK_PIPELINE_STAGE_TRANSFER_BIT,
                            0,
                            0,
                            ptr::null(),
                            0,
                            ptr::null(),
                            dst_barriers.len() as u32,
                            dst_barriers.as_ptr(),
                        );
                    }
                    let layers = VkImageSubresourceLayers {
                        aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    };
                    let y_blit = VkImageBlit {
                        src_subresource: layers,
                        src_offsets: [
                            VkOffset3D { x: 0, y: 0, z: 0 },
                            VkOffset3D {
                                x: width as i32,
                                y: height as i32,
                                z: 1,
                            },
                        ],
                        dst_subresource: layers,
                        dst_offsets: [
                            VkOffset3D { x: 0, y: 0, z: 0 },
                            VkOffset3D {
                                x: width as i32,
                                y: height as i32,
                                z: 1,
                            },
                        ],
                    };
                    let uv_blit = VkImageBlit {
                        src_subresource: layers,
                        src_offsets: [
                            VkOffset3D { x: 0, y: 0, z: 0 },
                            VkOffset3D {
                                x: uv_w as i32,
                                y: uv_h as i32,
                                z: 1,
                            },
                        ],
                        dst_subresource: layers,
                        dst_offsets: [
                            VkOffset3D { x: 0, y: 0, z: 0 },
                            VkOffset3D {
                                x: uv_w as i32,
                                y: uv_h as i32,
                                z: 1,
                            },
                        ],
                    };
                    unsafe {
                        (self.fns.cmd_blit_image)(
                            self.cmd_buf,
                            y_img,
                            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                            y8,
                            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                            1,
                            &y_blit,
                            VK_FILTER_NEAREST,
                        );
                        (self.fns.cmd_blit_image)(
                            self.cmd_buf,
                            uv_img,
                            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                            uv8,
                            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                            1,
                            &uv_blit,
                            VK_FILTER_NEAREST,
                        );
                    }
                    let to_src = [
                        make_barrier(
                            y8,
                            VK_ACCESS_TRANSFER_WRITE_BIT,
                            VK_ACCESS_TRANSFER_READ_BIT,
                            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                        ),
                        make_barrier(
                            uv8,
                            VK_ACCESS_TRANSFER_WRITE_BIT,
                            VK_ACCESS_TRANSFER_READ_BIT,
                            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                            VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                        ),
                    ];
                    unsafe {
                        (self.fns.cmd_pipeline_barrier)(
                            self.cmd_buf,
                            VK_PIPELINE_STAGE_TRANSFER_BIT,
                            VK_PIPELINE_STAGE_TRANSFER_BIT,
                            0,
                            0,
                            ptr::null(),
                            0,
                            ptr::null(),
                            to_src.len() as u32,
                            to_src.as_ptr(),
                        );
                    }
                    (y8, uv8)
                } else {
                    (y_img, uv_img)
                };

                let layers = VkImageSubresourceLayers {
                    aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                };
                let copy_y = VkBufferImageCopy {
                    buffer_offset: 0,
                    buffer_row_length: slot.surface.y_pitch(),
                    buffer_image_height: 0,
                    image_subresource: layers,
                    image_offset: VkOffset3D { x: 0, y: 0, z: 0 },
                    image_extent: VkExtent3D {
                        width,
                        height,
                        depth: 1,
                    },
                };
                let copy_uv = VkBufferImageCopy {
                    buffer_offset: slot.surface.uv_offset(),
                    buffer_row_length: slot.surface.uv_pitch() / 2,
                    buffer_image_height: 0,
                    image_subresource: layers,
                    image_offset: VkOffset3D { x: 0, y: 0, z: 0 },
                    image_extent: VkExtent3D {
                        width: uv_w,
                        height: uv_h,
                        depth: 1,
                    },
                };

                unsafe {
                    (self.fns.cmd_copy_image_to_buffer)(
                        self.cmd_buf,
                        src_y_img,
                        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                        slot.vk_buffer,
                        1,
                        &copy_y,
                    );
                    (self.fns.cmd_copy_image_to_buffer)(
                        self.cmd_buf,
                        src_uv_img,
                        VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                        slot.vk_buffer,
                        1,
                        &copy_uv,
                    );
                    let rc = (self.fns.end_command_buffer)(self.cmd_buf);
                    ensure!(rc == VK_SUCCESS, "vkEndCommandBuffer failed.");

                    let submit = VkSubmitInfo {
                        s_type: VK_STRUCTURE_TYPE_SUBMIT_INFO,
                        p_next: ptr::null(),
                        wait_semaphore_count: 0,
                        p_wait_semaphores: ptr::null(),
                        p_wait_dst_stage_mask: ptr::null(),
                        command_buffer_count: 1,
                        p_command_buffers: &self.cmd_buf,
                        signal_semaphore_count: 0,
                        p_signal_semaphores: ptr::null(),
                    };
                    let rc = (self.fns.queue_submit)(self.queue, 1, &submit, self.fence);
                    ensure!(rc == VK_SUCCESS, "vkQueueSubmit(DMA_BUF copy) failed.");
                    let rc =
                        (self.fns.wait_for_fences)(self.device, 1, &self.fence, 1, 5_000_000_000);
                    ensure!(rc == VK_SUCCESS, "vkWaitForFences(DMA_BUF copy) timed out.");
                }
                Ok(())
            })();

            unsafe {
                if let Some(((y8, y8m), (uv8, uv8m))) = p010_tmp {
                    (self.fns.destroy_image)(self.device, uv8, ptr::null());
                    (self.fns.free_memory)(self.device, uv8m, ptr::null());
                    (self.fns.destroy_image)(self.device, y8, ptr::null());
                    (self.fns.free_memory)(self.device, y8m, ptr::null());
                }
                (self.fns.destroy_image)(self.device, uv_img, ptr::null());
                (self.fns.free_memory)(self.device, uv_mem, ptr::null());
                (self.fns.destroy_image)(self.device, y_img, ptr::null());
                (self.fns.free_memory)(self.device, y_mem, ptr::null());
            }
            exec_res
        }
    }

    struct VaapiSurfaceSlot {
        surface: gpui::LinuxSurface,
        vk_buffer: u64,
    }

    impl VaapiSurfaceSlot {
        fn allocate(
            gpu: &gpui::LinuxGpuDevice,
            vk: &Arc<SharedVulkanBridge>,
            width: u32,
            height: u32,
        ) -> Result<Self> {
            let surface = gpu
                .create_nv12_surface(width, height)
                .context("Failed to allocate Vulkan external-memory NV12 surface for VA-API")?;
            let fd = surface
                .take_external_fd()
                .context("Vulkan NV12 surface missing exportable OPAQUE_FD")?;
            let (vk_buffer, vk_mem) = vk.import_opaque_fd_buffer(fd, surface.buffer_size())?;
            let cleanup_vk = Arc::clone(vk);
            surface.set_external_cleanup(Box::new(move || {
                let _guard = cleanup_vk.lock.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    let _ = (cleanup_vk.fns.device_wait_idle)(cleanup_vk.device);
                    (cleanup_vk.fns.destroy_buffer)(cleanup_vk.device, vk_buffer, ptr::null());
                    (cleanup_vk.fns.free_memory)(cleanup_vk.device, vk_mem, ptr::null());
                }
            }));
            Ok(Self { surface, vk_buffer })
        }
    }

    struct DrmPrimeFdGuard {
        fds: [c_int; 4],
        count: usize,
    }

    impl Drop for DrmPrimeFdGuard {
        fn drop(&mut self) {
            for &fd in &self.fds[..self.count] {
                if fd >= 0 {
                    unsafe { close(fd) };
                }
            }
        }
    }

    /// Direct hardware zero-copy VA-API -> DRM_PRIME_2 DMA-BUF -> Vulkan `LinuxSurface` decoder.
    pub struct VaapiZeroCopyDecoder {
        codec: Codec,
        va_display: OwnedVaDisplay,
        av: &'static AvCodecApi,
        vaapi_pix_fmt: c_int,
        codec_ctx: *mut c_void,
        hw_device_ctx: *mut c_void,
        packet: *mut c_void,
        frame: *mut c_void,
        gpu: gpui::LinuxGpuDevice,
        vk: Arc<SharedVulkanBridge>,
        slot_width: u32,
        slot_height: u32,
        slots: Vec<VaapiSurfaceSlot>,
    }

    impl Drop for VaapiZeroCopyDecoder {
        fn drop(&mut self) {
            self.slots.clear();
            unsafe {
                if !self.frame.is_null() {
                    (self.av.av_frame_free)(&mut self.frame);
                }
                if !self.packet.is_null() {
                    (self.av.av_packet_free)(&mut self.packet);
                }
                if !self.codec_ctx.is_null() {
                    (self.av.avcodec_free_context)(&mut self.codec_ctx);
                }
                if !self.hw_device_ctx.is_null() {
                    (self.av.av_buffer_unref)(&mut self.hw_device_ctx);
                }
            }
        }
    }

    impl VaapiZeroCopyDecoder {
        pub fn new(codec: Codec, gpu: gpui::LinuxGpuDevice) -> Result<Self> {
            ensure!(
                !gpu.is_software_emulated(),
                "Skipping VA-API DMA-BUF zero-copy decode on software Vulkan adapter '{}'.",
                gpu.device_name()
            );
            let va_display = OwnedVaDisplay::open_for_codec(codec)?;
            let av = load_avcodec_api()?;
            let vk = SharedVulkanBridge::new(gpu.device_name())?;

            let vaapi_pix_fmt = unsafe { (av.av_get_pix_fmt)(c"vaapi".as_ptr()) };
            ensure!(vaapi_pix_fmt >= 0, "libavutil lacks 'vaapi' pixel format.");
            let hw_type = unsafe { (av.av_hwdevice_find_type_by_name)(c"vaapi".as_ptr()) };
            ensure!(hw_type > 0, "libavutil lacks 'vaapi' hwdevice type.");

            let decoder_name = match codec {
                Codec::H264 => c"h264",
                Codec::Hevc => c"hevc",
                Codec::Av1 => c"av1",
            };
            let av_codec = unsafe { (av.avcodec_find_decoder_by_name)(decoder_name.as_ptr()) };
            ensure!(
                !av_codec.is_null(),
                "libavcodec decoder {:?} not found.",
                decoder_name
            );

            // Wrap our OwnedVaDisplay's VADisplay inside an AVHWDeviceContext so libavcodec
            // decodes directly onto the exact DRM render node we probed.
            let mut hw_device_ctx = unsafe { (av.av_hwdevice_ctx_alloc)(hw_type) };
            ensure!(
                !hw_device_ctx.is_null(),
                "av_hwdevice_ctx_alloc(VAAPI) returned null."
            );
            unsafe {
                let buf_ref = &*(hw_device_ctx as *const AvBufferRefPrefix);
                let dev_ctx = &mut *(buf_ref.data as *mut AvHwDeviceContextPrefix);
                let vaapi_ctx = &mut *(dev_ctx.hwctx as *mut AvVaapiDeviceContextPrefix);
                vaapi_ctx.display = va_display.display;
            }
            let rc = unsafe { (av.av_hwdevice_ctx_init)(hw_device_ctx) };
            if rc < 0 {
                unsafe { (av.av_buffer_unref)(&mut hw_device_ctx) };
                bail!("av_hwdevice_ctx_init(VAAPI) failed (rc={rc}).");
            }

            let mut codec_ctx = unsafe { (av.avcodec_alloc_context3)(av_codec) };
            if codec_ctx.is_null() {
                unsafe { (av.av_buffer_unref)(&mut hw_device_ctx) };
                bail!("avcodec_alloc_context3 failed.");
            }

            // Locate `AVCodecContext::hw_device_ctx` via the immediately-following
            // `hwaccel_flags` AVOption (ABI-invariant across FFmpeg 4.x/5.x/6.x/7.x).
            let hwaccel_opt = unsafe {
                (av.av_opt_find)(codec_ctx, c"hwaccel_flags".as_ptr(), ptr::null(), 0, 0)
            };
            if hwaccel_opt.is_null() {
                unsafe {
                    (av.avcodec_free_context)(&mut codec_ctx);
                    (av.av_buffer_unref)(&mut hw_device_ctx);
                }
                bail!("libavcodec AVCodecContext missing hwaccel_flags option.");
            }
            let hwaccel_offset = unsafe { (*hwaccel_opt).offset } as usize;
            let ptr_size = std::mem::size_of::<*mut c_void>();
            if hwaccel_offset < ptr_size || (hwaccel_offset % ptr_size) != 0 {
                unsafe {
                    (av.avcodec_free_context)(&mut codec_ctx);
                    (av.av_buffer_unref)(&mut hw_device_ctx);
                }
                bail!("Unexpected AVCodecContext::hwaccel_flags offset ({hwaccel_offset}).");
            }
            let hw_dev_ref = unsafe { (av.av_buffer_ref)(hw_device_ctx) };
            if hw_dev_ref.is_null() {
                unsafe {
                    (av.avcodec_free_context)(&mut codec_ctx);
                    (av.av_buffer_unref)(&mut hw_device_ctx);
                }
                bail!("av_buffer_ref(VAAPI hw_device_ctx) returned null.");
            }
            unsafe {
                let slot = codec_ctx
                    .cast::<u8>()
                    .add(hwaccel_offset - ptr_size)
                    .cast::<*mut c_void>();
                *slot = hw_dev_ref;
                let _ = (av.av_opt_set)(codec_ctx, c"flags".as_ptr(), c"low_delay".as_ptr(), 0);
                let _ = (av.av_opt_set_int)(codec_ctx, c"threads".as_ptr(), 1, 0);
            }

            let rc = unsafe { (av.avcodec_open2)(codec_ctx, av_codec, ptr::null_mut()) };
            if rc < 0 {
                unsafe {
                    (av.avcodec_free_context)(&mut codec_ctx);
                    (av.av_buffer_unref)(&mut hw_device_ctx);
                }
                bail!("avcodec_open2({codec:?}, VAAPI) failed (rc={rc}).");
            }

            let packet = unsafe { (av.av_packet_alloc)() };
            let frame = unsafe { (av.av_frame_alloc)() };
            if packet.is_null() || frame.is_null() {
                unsafe {
                    let mut f = frame;
                    let mut p = packet;
                    if !f.is_null() {
                        (av.av_frame_free)(&mut f);
                    }
                    if !p.is_null() {
                        (av.av_packet_free)(&mut p);
                    }
                    (av.avcodec_free_context)(&mut codec_ctx);
                    (av.av_buffer_unref)(&mut hw_device_ctx);
                }
                bail!("Failed to allocate AVPacket / AVFrame for VA-API decoder.");
            }

            Ok(Self {
                codec,
                va_display,
                av,
                vaapi_pix_fmt,
                codec_ctx,
                hw_device_ctx,
                packet,
                frame,
                gpu,
                vk,
                slot_width: 0,
                slot_height: 0,
                slots: Vec::with_capacity(SURFACE_POOL_INITIAL_SLOTS),
            })
        }

        pub fn codec(&self) -> Codec {
            self.codec
        }

        pub fn vendor_summary(&self) -> String {
            format!("{} ({})", self.va_display.node_path, self.va_display.vendor)
        }

        fn ensure_slot_pool(&mut self, width: u32, height: u32) -> Result<usize> {
            if self.slot_width != width || self.slot_height != height {
                self.slots.clear();
                for _ in 0..SURFACE_POOL_INITIAL_SLOTS {
                    self.slots.push(VaapiSurfaceSlot::allocate(
                        &self.gpu, &self.vk, width, height,
                    )?);
                }
                self.slot_width = width;
                self.slot_height = height;
            }
            if let Some(idx) = self
                .slots
                .iter()
                .position(|s| s.surface.strong_count() == 1)
            {
                return Ok(idx);
            }
            if self.slots.len() < SURFACE_POOL_MAX_SLOTS {
                self.slots.push(VaapiSurfaceSlot::allocate(
                    &self.gpu, &self.vk, width, height,
                )?);
                return Ok(self.slots.len() - 1);
            }
            bail!(
                "All {SURFACE_POOL_MAX_SLOTS} VA-API DMA-BUF zero-copy surface slots are in flight."
            )
        }

        pub fn decode_packet(
            &mut self,
            packet_bytes: &[u8],
        ) -> Result<Option<crate::platform::VideoFrame>> {
            if packet_bytes.is_empty() {
                return Ok(None);
            }
            let len = c_int::try_from(packet_bytes.len())
                .context("Compressed packet exceeds c_int length")?;
            unsafe { (self.av.av_packet_unref)(self.packet) };
            let rc = unsafe { (self.av.av_new_packet)(self.packet, len) };
            ensure!(rc == 0, "av_new_packet({len}) failed (rc={rc}).");
            unsafe {
                let pkt = &*(self.packet as *const AvPacketPrefix);
                ptr::copy_nonoverlapping(packet_bytes.as_ptr(), pkt.data, packet_bytes.len());
            }

            let send_rc = unsafe { (self.av.avcodec_send_packet)(self.codec_ctx, self.packet) };
            unsafe { (self.av.av_packet_unref)(self.packet) };
            ensure!(
                send_rc >= 0,
                "avcodec_send_packet(VAAPI, {:?}) failed (rc={send_rc}).",
                self.codec
            );

            let mut latest_frame = None;
            loop {
                unsafe { (self.av.av_frame_unref)(self.frame) };
                let recv_rc =
                    unsafe { (self.av.avcodec_receive_frame)(self.codec_ctx, self.frame) };
                if recv_rc < 0 {
                    // AVERROR(EAGAIN) (-11) or AVERROR_EOF means no more ready frames.
                    if recv_rc == -11 {
                        break;
                    }
                    if latest_frame.is_some() {
                        break;
                    }
                    bail!(
                        "avcodec_receive_frame(VAAPI, {:?}) failed (rc={recv_rc}).",
                        self.codec
                    );
                }

                let (surface_id, frame_w, frame_h, pix_fmt) = unsafe {
                    let f = &*(self.frame as *const AvFramePrefix);
                    (
                        f.data[3] as usize as VaSurfaceId,
                        f.width,
                        f.height,
                        f.format,
                    )
                };
                ensure!(
                    pix_fmt == self.vaapi_pix_fmt && surface_id != VA_INVALID_ID,
                    "libavcodec did not output a hardware VA-API surface (pix_fmt={pix_fmt}, expected {}).",
                    self.vaapi_pix_fmt
                );

                let sync_st = unsafe {
                    (self.va_display.api.va_sync_surface)(self.va_display.display, surface_id)
                };
                ensure!(
                    sync_st == VA_STATUS_SUCCESS,
                    "vaSyncSurface(id={surface_id}) failed (status=0x{sync_st:x})."
                );

                let mut prime_desc = VaDrmPrimeSurfaceDescriptor::default();
                let mut export_st = unsafe {
                    (self.va_display.api.va_export_surface_handle)(
                        self.va_display.display,
                        surface_id,
                        VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                        VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
                        (&mut prime_desc as *mut VaDrmPrimeSurfaceDescriptor).cast(),
                    )
                };
                if export_st != VA_STATUS_SUCCESS {
                    prime_desc = VaDrmPrimeSurfaceDescriptor::default();
                    export_st = unsafe {
                        (self.va_display.api.va_export_surface_handle)(
                            self.va_display.display,
                            surface_id,
                            VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                            VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS,
                            (&mut prime_desc as *mut VaDrmPrimeSurfaceDescriptor).cast(),
                        )
                    };
                }
                ensure!(
                    export_st == VA_STATUS_SUCCESS,
                    "vaExportSurfaceHandle(DRM_PRIME_2) failed (status=0x{export_st:x})."
                );

                let mut guard = DrmPrimeFdGuard {
                    fds: [-1; 4],
                    count: (prime_desc.num_objects as usize).min(4),
                };
                for i in 0..guard.count {
                    guard.fds[i] = prime_desc.objects[i].fd;
                }

                let parsed = parse_drm_prime_surface_descriptor(&prime_desc)
                    .map_err(|msg| anyhow!("{msg}"))?;
                let vis_w = if frame_w >= 2 {
                    ((frame_w as u32) + 1) & !1
                } else {
                    parsed.width
                };
                let vis_h = if frame_h >= 2 {
                    ((frame_h as u32) + 1) & !1
                } else {
                    parsed.height
                };
                let slot_idx = self.ensure_slot_pool(vis_w, vis_h)?;
                self.vk
                    .copy_dmabuf_to_surface_slot(&parsed, &self.slots[slot_idx])?;
                drop(guard);

                let color_space = if parsed.pixel_format == VaapiPixelFormat::P010 {
                    LinuxColorSpace::Bt2020
                } else {
                    LinuxColorSpace::Bt709
                };
                let slot = &self.slots[slot_idx];
                slot.surface.mark_updated(color_space.as_u32(), false);
                latest_frame = Some(crate::platform::linux::make_gpu_video_frame(
                    slot.surface.clone(),
                    vis_w,
                    vis_h,
                ));
            }
            unsafe { (self.av.av_frame_unref)(self.frame) };
            Ok(latest_frame)
        }
    }
}

#[cfg(target_os = "linux")]
pub use runtime::{VaapiZeroCopyDecoder, probe_vaapi_decode};

// ---------------------------------------------------------------------------
// Cross-Platform Pure-Rust Unit Tests (macOS + Linux)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use core::mem::{align_of, offset_of, size_of};

    use super::*;

    #[test]
    fn vaapi_drm_prime_2_abi_layouts_match_libva_headers() {
        assert_eq!(size_of::<VaConfigAttrib>(), 8);
        assert_eq!(offset_of!(VaConfigAttrib, attrib_type), 0);
        assert_eq!(offset_of!(VaConfigAttrib, value), 4);

        assert_eq!(size_of::<VaGenericValue>(), 16);
        assert_eq!(align_of::<VaGenericValue>(), 8);
        assert_eq!(offset_of!(VaGenericValue, value), 8);

        assert_eq!(size_of::<VaSurfaceAttrib>(), 24);
        assert_eq!(align_of::<VaSurfaceAttrib>(), 8);
        assert_eq!(offset_of!(VaSurfaceAttrib, flags), 4);
        assert_eq!(offset_of!(VaSurfaceAttrib, value), 8);

        assert_eq!(size_of::<VaDrmPrimeObject>(), 16);
        assert_eq!(offset_of!(VaDrmPrimeObject, fd), 0);
        assert_eq!(offset_of!(VaDrmPrimeObject, size), 4);
        assert_eq!(offset_of!(VaDrmPrimeObject, drm_format_modifier), 8);

        assert_eq!(size_of::<VaDrmPrimeLayer>(), 56);
        assert_eq!(offset_of!(VaDrmPrimeLayer, drm_format), 0);
        assert_eq!(offset_of!(VaDrmPrimeLayer, num_planes), 4);
        assert_eq!(offset_of!(VaDrmPrimeLayer, object_index), 8);
        assert_eq!(offset_of!(VaDrmPrimeLayer, offset), 24);
        assert_eq!(offset_of!(VaDrmPrimeLayer, pitch), 40);

        assert_eq!(size_of::<VaDrmPrimeSurfaceDescriptor>(), 312);
        assert_eq!(align_of::<VaDrmPrimeSurfaceDescriptor>(), 8);
        assert_eq!(offset_of!(VaDrmPrimeSurfaceDescriptor, fourcc), 0);
        assert_eq!(offset_of!(VaDrmPrimeSurfaceDescriptor, width), 4);
        assert_eq!(offset_of!(VaDrmPrimeSurfaceDescriptor, height), 8);
        assert_eq!(offset_of!(VaDrmPrimeSurfaceDescriptor, num_objects), 12);
        assert_eq!(offset_of!(VaDrmPrimeSurfaceDescriptor, objects), 16);
        assert_eq!(offset_of!(VaDrmPrimeSurfaceDescriptor, num_layers), 80);
        assert_eq!(offset_of!(VaDrmPrimeSurfaceDescriptor, layers), 84);

        assert_eq!(VA_FOURCC_NV12, 0x3231_564e);
        assert_eq!(VA_FOURCC_P010, 0x3031_3050);
        assert_eq!(VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2, 0x4000_0000);
        assert_eq!(VA_ENTRYPOINT_VLD, 1);
    }

    #[test]
    fn parses_drm_prime_2_separate_and_composed_nv12_and_p010_descriptors() {
        // 1. Separate layers NV12 with Intel Y-tiled modifier on a single shared DMA-BUF object.
        let intel_y_tiled = (u64::from(DRM_FORMAT_MOD_VENDOR_INTEL) << 56) | 2;
        let mut sep = VaDrmPrimeSurfaceDescriptor {
            fourcc: VA_FOURCC_NV12,
            width: 1920,
            height: 1080,
            num_objects: 1,
            num_layers: 2,
            ..Default::default()
        };
        sep.objects[0] = VaDrmPrimeObject {
            fd: 42,
            size: 3_133_440,
            drm_format_modifier: intel_y_tiled,
        };
        sep.layers[0] = VaDrmPrimeLayer {
            drm_format: DRM_FORMAT_R8,
            num_planes: 1,
            object_index: [0, 0, 0, 0],
            offset: [0, 0, 0, 0],
            pitch: [1920, 0, 0, 0],
        };
        sep.layers[1] = VaDrmPrimeLayer {
            drm_format: DRM_FORMAT_GR88,
            num_planes: 1,
            object_index: [0, 0, 0, 0],
            offset: [2_088_960, 0, 0, 0],
            pitch: [1920, 0, 0, 0],
        };
        let parsed = parse_drm_prime_surface_descriptor(&sep).unwrap();
        assert_eq!(parsed.pixel_format, VaapiPixelFormat::Nv12);
        assert_eq!(parsed.y_plane.fd, 42);
        assert_eq!(parsed.y_plane.pitch, 1920);
        assert!(!parsed.y_plane.is_linear);
        assert_eq!(
            drm_modifier_vendor(parsed.y_plane.modifier),
            DRM_FORMAT_MOD_VENDOR_INTEL
        );
        assert_eq!(parsed.uv_plane.offset, 2_088_960);
        assert_eq!(parsed.uv_plane.drm_format, DRM_FORMAT_GR88);

        // 2. Composed layer P010 with linear modifier across 2 separate DMA-BUF objects.
        let mut comp = VaDrmPrimeSurfaceDescriptor {
            fourcc: VA_FOURCC_P010,
            width: 3840,
            height: 2160,
            num_objects: 2,
            num_layers: 1,
            ..Default::default()
        };
        comp.objects[0] = VaDrmPrimeObject {
            fd: 10,
            size: 3840 * 2 * 2160,
            drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
        };
        comp.objects[1] = VaDrmPrimeObject {
            fd: 11,
            size: 3840 * 2 * 1080,
            drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
        };
        comp.layers[0] = VaDrmPrimeLayer {
            drm_format: DRM_FORMAT_P010,
            num_planes: 2,
            object_index: [0, 1, 0, 0],
            offset: [0, 0, 0, 0],
            pitch: [7680, 7680, 0, 0],
        };
        let parsed_p010 = parse_drm_prime_surface_descriptor(&comp).unwrap();
        assert_eq!(parsed_p010.pixel_format, VaapiPixelFormat::P010);
        assert_eq!(parsed_p010.pixel_format.bytes_per_component(), 2);
        assert!(parsed_p010.y_plane.is_linear);
        assert_eq!(parsed_p010.y_plane.drm_format, DRM_FORMAT_R16);
        assert_eq!(parsed_p010.uv_plane.fd, 11);
        assert_eq!(parsed_p010.uv_plane.drm_format, DRM_FORMAT_GR1616);

        // 3. Rejects invalid FourCC, negative fd, and out-of-bounds object index.
        let mut bad_fourcc = sep;
        bad_fourcc.fourcc = drm_fourcc(b'B', b'G', b'R', b'A');
        assert!(parse_drm_prime_surface_descriptor(&bad_fourcc).is_err());

        let mut bad_fd = sep;
        bad_fd.objects[0].fd = -1;
        assert!(parse_drm_prime_surface_descriptor(&bad_fd).is_err());

        let mut bad_obj = sep;
        bad_obj.layers[1].object_index[0] = 3;
        assert!(parse_drm_prime_surface_descriptor(&bad_obj).is_err());
    }

    #[test]
    fn selects_h264_hevc_and_av1_vaapi_vld_profiles_in_priority_order() {
        let driver_profiles = [
            VA_PROFILE_H264_CONSTRAINED_BASELINE,
            VA_PROFILE_H264_MAIN,
            VA_PROFILE_H264_HIGH,
            VA_PROFILE_HEVC_MAIN,
            VA_PROFILE_HEVC_MAIN10,
            VA_PROFILE_AV1_PROFILE0,
        ];
        assert_eq!(
            select_va_profile(VaapiCodec::H264, false, &driver_profiles),
            Some(VA_PROFILE_H264_HIGH)
        );
        assert_eq!(
            select_va_profile(VaapiCodec::Hevc, false, &driver_profiles),
            Some(VA_PROFILE_HEVC_MAIN)
        );
        assert_eq!(
            select_va_profile(VaapiCodec::Hevc, true, &driver_profiles),
            Some(VA_PROFILE_HEVC_MAIN10)
        );
        assert_eq!(
            select_va_profile(VaapiCodec::Av1, false, &driver_profiles),
            Some(VA_PROFILE_AV1_PROFILE0)
        );

        // Older GPU without High/AV1 falls back to H.264 Main and rejects AV1 cleanly.
        let legacy = [VA_PROFILE_H264_MAIN, VA_PROFILE_HEVC_MAIN];
        assert_eq!(
            select_va_profile(VaapiCodec::H264, false, &legacy),
            Some(VA_PROFILE_H264_MAIN)
        );
        assert_eq!(select_va_profile(VaapiCodec::Hevc, true, &legacy), None);
        assert_eq!(select_va_profile(VaapiCodec::Av1, false, &legacy), None);
    }

    #[test]
    fn resolves_linux_decoder_backend_priority_and_env_overrides() {
        assert_eq!(
            parse_linux_decoder_preference(None),
            LinuxDecoderPreference::Auto
        );
        assert_eq!(
            parse_linux_decoder_preference(Some("auto")),
            LinuxDecoderPreference::Auto
        );
        assert_eq!(
            parse_linux_decoder_preference(Some("NVDEC")),
            LinuxDecoderPreference::Nvdec
        );
        assert_eq!(
            parse_linux_decoder_preference(Some("cuvid")),
            LinuxDecoderPreference::Nvdec
        );
        assert_eq!(
            parse_linux_decoder_preference(Some("vaapi")),
            LinuxDecoderPreference::Vaapi
        );
        assert_eq!(
            parse_linux_decoder_preference(Some("ffmpeg")),
            LinuxDecoderPreference::Ffmpeg
        );
        assert_eq!(
            parse_linux_decoder_preference(Some("software")),
            LinuxDecoderPreference::Ffmpeg
        );

        // Auto priority: NVDEC -> VA-API DMA-BUF -> ffmpeg
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Auto, true, true, true),
            LinuxZeroCopyChoice::Nvdec
        );
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Auto, true, false, true),
            LinuxZeroCopyChoice::Vaapi
        );
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Auto, true, false, false),
            LinuxZeroCopyChoice::Ffmpeg
        );

        // Explicit overrides
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Vaapi, true, true, true),
            LinuxZeroCopyChoice::Vaapi
        );
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Vaapi, true, true, false),
            LinuxZeroCopyChoice::Ffmpeg
        );
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Nvdec, true, false, true),
            LinuxZeroCopyChoice::Ffmpeg
        );
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Ffmpeg, true, true, true),
            LinuxZeroCopyChoice::Ffmpeg
        );
        assert_eq!(
            select_linux_decoder_backend(LinuxDecoderPreference::Auto, false, true, true),
            LinuxZeroCopyChoice::Ffmpeg
        );

        // Hardware DRM driver filter
        assert!(is_hardware_drm_driver("amdgpu"));
        assert!(is_hardware_drm_driver("i915"));
        assert!(is_hardware_drm_driver("xe"));
        assert!(!is_hardware_drm_driver("vgem"));
        assert!(!is_hardware_drm_driver("vkms"));
        assert!(!is_hardware_drm_driver(""));
    }
}
