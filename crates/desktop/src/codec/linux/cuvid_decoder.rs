//! True zero-copy NVIDIA NVDEC (CUVID) hardware video decoder -> Vulkan `OPAQUE_FD` GPU surface.
//!
//! Dynamically loads `libcuda.so.1` and `libnvcuvid.so.1` via `dlopen`/`dlsym` at runtime
//! (zero build-time CUDA headers, zero extra Cargo dependencies). Decoded NV12 frames stay
//! 100% inside GPU VRAM: NVDEC decodes into VRAM, `cuMemcpy2DAsync_v2` (DEVICE -> DEVICE)
//! copies Y and CbCr planes directly into GPUI's Vulkan-exported `OPAQUE_FD` staging buffer,
//! and GPUI's `BladeRenderer` performs a GPU-side transfer + YCbCr->RGB fragment draw with
//! zero CPU pixel readback.

#[cfg(target_os = "linux")]
use core::ffi::{CStr, c_char, c_int, c_void};
#[cfg(target_os = "linux")]
use std::{
    collections::VecDeque,
    ptr,
    sync::{Arc, Mutex, OnceLock},
};

#[cfg(target_os = "linux")]
use anyhow::{Context, Result, anyhow, bail, ensure};
#[cfg(target_os = "linux")]
use remoters_core::video::Codec;

#[cfg(target_os = "linux")]
use super::cuvid_ffi::*;

#[cfg(target_os = "linux")]
const SURFACE_POOL_INITIAL_SLOTS: usize = 4;
#[cfg(target_os = "linux")]
const SURFACE_POOL_MAX_SLOTS: usize = 6;
#[cfg(target_os = "linux")]
const RTLD_NOW: c_int = 2;

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn close(fd: c_int) -> c_int;
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

#[cfg(target_os = "linux")]
unsafe fn open_shared_library(names: &[&CStr]) -> Result<*mut c_void> {
    let mut last_err = String::new();
    for name in names {
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if !handle.is_null() {
            return Ok(handle);
        }
        let err_ptr = unsafe { dlerror() };
        if !err_ptr.is_null() {
            last_err = unsafe { CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned();
        }
    }
    bail!("Failed to dlopen library ({last_err})")
}

#[cfg(target_os = "linux")]
unsafe fn load_symbol<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T> {
    let sym = unsafe { dlsym(handle, name.as_ptr()) };
    ensure!(
        !sym.is_null(),
        "Missing symbol {:?} in dynamic library.",
        name
    );
    Ok(unsafe { std::mem::transmute_copy(&sym) })
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct CudaDecodeApi {
    cu_init: unsafe extern "C" fn(u32) -> i32,
    cu_device_get_count: unsafe extern "C" fn(*mut i32) -> i32,
    cu_device_get: unsafe extern "C" fn(*mut i32, i32) -> i32,
    cu_ctx_create_v2: unsafe extern "C" fn(*mut *mut c_void, u32, i32) -> i32,
    cu_ctx_destroy_v2: unsafe extern "C" fn(*mut c_void) -> i32,
    cu_ctx_push_current_v2: unsafe extern "C" fn(*mut c_void) -> i32,
    cu_ctx_pop_current_v2: unsafe extern "C" fn(*mut *mut c_void) -> i32,
    cu_stream_create: unsafe extern "C" fn(*mut *mut c_void, u32) -> i32,
    cu_stream_synchronize: unsafe extern "C" fn(*mut c_void) -> i32,
    cu_stream_destroy_v2: unsafe extern "C" fn(*mut c_void) -> i32,
    cu_import_external_memory:
        unsafe extern "C" fn(*mut *mut c_void, *const CudaExternalMemoryHandleDesc) -> i32,
    cu_destroy_external_memory: unsafe extern "C" fn(*mut c_void) -> i32,
    cu_external_memory_get_mapped_buffer:
        unsafe extern "C" fn(*mut u64, *mut c_void, *const CudaExternalMemoryBufferDesc) -> i32,
    cu_mem_free_v2: unsafe extern "C" fn(u64) -> i32,
    cu_memcpy_2d_async_v2: unsafe extern "C" fn(*const CudaMemcpy2d, *mut c_void) -> i32,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct CuvidApi {
    cuvid_get_decoder_caps: unsafe extern "C" fn(*mut CuvidDecodeCaps) -> i32,
    cuvid_ctx_lock_create: unsafe extern "C" fn(*mut *mut c_void, *mut c_void) -> i32,
    cuvid_ctx_lock_destroy: unsafe extern "C" fn(*mut c_void) -> i32,
    cuvid_create_video_parser:
        unsafe extern "C" fn(*mut *mut c_void, *mut CuvidParserParams) -> i32,
    cuvid_parse_video_data: unsafe extern "C" fn(*mut c_void, *mut CuvidSourceDataPacket) -> i32,
    cuvid_destroy_video_parser: unsafe extern "C" fn(*mut c_void) -> i32,
    cuvid_create_decoder: unsafe extern "C" fn(*mut *mut c_void, *mut CuvidDecodeCreateInfo) -> i32,
    cuvid_destroy_decoder: unsafe extern "C" fn(*mut c_void) -> i32,
    cuvid_decode_picture: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32,
    cuvid_map_video_frame64:
        unsafe extern "C" fn(*mut c_void, i32, *mut u64, *mut u32, *mut CuvidProcParams) -> i32,
    cuvid_unmap_video_frame64: unsafe extern "C" fn(*mut c_void, u64) -> i32,
}

#[cfg(target_os = "linux")]
struct CuvidRuntime {
    cuda: CudaDecodeApi,
    cuvid: CuvidApi,
}

#[cfg(target_os = "linux")]
unsafe impl Send for CuvidRuntime {}
#[cfg(target_os = "linux")]
unsafe impl Sync for CuvidRuntime {}

#[cfg(target_os = "linux")]
fn load_runtime() -> Result<&'static CuvidRuntime> {
    static RUNTIME: OnceLock<std::result::Result<CuvidRuntime, String>> = OnceLock::new();
    match RUNTIME.get_or_init(|| init_runtime().map_err(|err| format!("{err:#}"))) {
        Ok(rt) => Ok(rt),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

#[cfg(target_os = "linux")]
fn init_runtime() -> Result<CuvidRuntime> {
    let cuda_handle = unsafe {
        open_shared_library(&[c"libcuda.so.1", c"libcuda.so"])
            .context("libcuda.so.1 is unavailable")?
    };
    let cuda = unsafe {
        CudaDecodeApi {
            cu_init: load_symbol(cuda_handle, c"cuInit")?,
            cu_device_get_count: load_symbol(cuda_handle, c"cuDeviceGetCount")?,
            cu_device_get: load_symbol(cuda_handle, c"cuDeviceGet")?,
            cu_ctx_create_v2: load_symbol(cuda_handle, c"cuCtxCreate_v2")?,
            cu_ctx_destroy_v2: load_symbol(cuda_handle, c"cuCtxDestroy_v2")?,
            cu_ctx_push_current_v2: load_symbol(cuda_handle, c"cuCtxPushCurrent_v2")?,
            cu_ctx_pop_current_v2: load_symbol(cuda_handle, c"cuCtxPopCurrent_v2")?,
            cu_stream_create: load_symbol(cuda_handle, c"cuStreamCreate")?,
            cu_stream_synchronize: load_symbol(cuda_handle, c"cuStreamSynchronize")?,
            cu_stream_destroy_v2: load_symbol(cuda_handle, c"cuStreamDestroy_v2")?,
            cu_import_external_memory: load_symbol(cuda_handle, c"cuImportExternalMemory")?,
            cu_destroy_external_memory: load_symbol(cuda_handle, c"cuDestroyExternalMemory")?,
            cu_external_memory_get_mapped_buffer: load_symbol(
                cuda_handle,
                c"cuExternalMemoryGetMappedBuffer",
            )?,
            cu_mem_free_v2: load_symbol(cuda_handle, c"cuMemFree_v2")?,
            cu_memcpy_2d_async_v2: load_symbol(cuda_handle, c"cuMemcpy2DAsync_v2")?,
        }
    };
    let rc = unsafe { (cuda.cu_init)(0) };
    ensure!(rc == CU_SUCCESS, "cuInit failed (rc={rc}).");
    let mut count = 0i32;
    let rc = unsafe { (cuda.cu_device_get_count)(&mut count) };
    ensure!(
        rc == CU_SUCCESS && count > 0,
        "No CUDA-capable NVIDIA GPU detected (rc={rc}, count={count})."
    );

    let cuvid_handle = unsafe {
        open_shared_library(&[c"libnvcuvid.so.1", c"libnvcuvid.so"])
            .context("libnvcuvid.so.1 is unavailable")?
    };
    let cuvid = unsafe {
        CuvidApi {
            cuvid_get_decoder_caps: load_symbol(cuvid_handle, c"cuvidGetDecoderCaps")?,
            cuvid_ctx_lock_create: load_symbol(cuvid_handle, c"cuvidCtxLockCreate")?,
            cuvid_ctx_lock_destroy: load_symbol(cuvid_handle, c"cuvidCtxLockDestroy")?,
            cuvid_create_video_parser: load_symbol(cuvid_handle, c"cuvidCreateVideoParser")?,
            cuvid_parse_video_data: load_symbol(cuvid_handle, c"cuvidParseVideoData")?,
            cuvid_destroy_video_parser: load_symbol(cuvid_handle, c"cuvidDestroyVideoParser")?,
            cuvid_create_decoder: load_symbol(cuvid_handle, c"cuvidCreateDecoder")?,
            cuvid_destroy_decoder: load_symbol(cuvid_handle, c"cuvidDestroyDecoder")?,
            cuvid_decode_picture: load_symbol(cuvid_handle, c"cuvidDecodePicture")?,
            cuvid_map_video_frame64: load_symbol(cuvid_handle, c"cuvidMapVideoFrame64")?,
            cuvid_unmap_video_frame64: load_symbol(cuvid_handle, c"cuvidUnmapVideoFrame64")?,
        }
    };

    Ok(CuvidRuntime { cuda, cuvid })
}

/// Shared RAII owner for a CUDA context so imported `LinuxSurface` Vulkan/CUDA cleanup hooks
/// can safely destroy `CUexternalMemory` and `CUdeviceptr` even after the decoder drops.
#[cfg(target_os = "linux")]
struct SharedCudaContext {
    rt: &'static CuvidRuntime,
    ctx: *mut c_void,
}

#[cfg(target_os = "linux")]
unsafe impl Send for SharedCudaContext {}
#[cfg(target_os = "linux")]
unsafe impl Sync for SharedCudaContext {}

#[cfg(target_os = "linux")]
impl SharedCudaContext {
    fn new(rt: &'static CuvidRuntime) -> Result<Arc<Self>> {
        let mut device = 0i32;
        let rc = unsafe { (rt.cuda.cu_device_get)(&mut device, 0) };
        ensure!(rc == CU_SUCCESS, "cuDeviceGet(0) failed (rc={rc}).");
        let mut ctx: *mut c_void = ptr::null_mut();
        // CU_CTX_SCHED_AUTO = 0
        let rc = unsafe { (rt.cuda.cu_ctx_create_v2)(&mut ctx, 0, device) };
        ensure!(
            rc == CU_SUCCESS && !ctx.is_null(),
            "cuCtxCreate_v2 failed (rc={rc})."
        );
        // Pop immediately so the context is explicitly pushed via `CudaCtxGuard` on any thread.
        let mut popped: *mut c_void = ptr::null_mut();
        let _ = unsafe { (rt.cuda.cu_ctx_pop_current_v2)(&mut popped) };
        Ok(Arc::new(Self { rt, ctx }))
    }

    fn push(&self) -> Result<CudaCtxGuard> {
        let rc = unsafe { (self.rt.cuda.cu_ctx_push_current_v2)(self.ctx) };
        ensure!(rc == CU_SUCCESS, "cuCtxPushCurrent_v2 failed (rc={rc}).");
        Ok(CudaCtxGuard { cuda: self.rt.cuda })
    }
}

#[cfg(target_os = "linux")]
impl Drop for SharedCudaContext {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            let _ = unsafe { (self.rt.cuda.cu_ctx_destroy_v2)(self.ctx) };
            self.ctx = ptr::null_mut();
        }
    }
}

#[cfg(target_os = "linux")]
struct CudaCtxGuard {
    cuda: CudaDecodeApi,
}

#[cfg(target_os = "linux")]
impl Drop for CudaCtxGuard {
    fn drop(&mut self) {
        let mut popped: *mut c_void = ptr::null_mut();
        let _ = unsafe { (self.cuda.cu_ctx_pop_current_v2)(&mut popped) };
    }
}

/// Probes whether direct NVDEC (CUVID) hardware decoding is supported for `codec` (8-bit NV12).
#[cfg(target_os = "linux")]
pub fn probe_direct_cuvid(codec: Codec) -> bool {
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
    let supported = probe_direct_cuvid_uncached(codec).unwrap_or(false);
    if let Ok(mut guard) = cache.lock() {
        guard[idx] = Some(supported);
    }
    supported
}

#[cfg(target_os = "linux")]
fn probe_direct_cuvid_uncached(codec: Codec) -> Result<bool> {
    let rt = load_runtime()?;
    let cu_ctx = SharedCudaContext::new(rt)?;
    let _guard = cu_ctx.push()?;
    let mut caps: CuvidDecodeCaps = unsafe { std::mem::zeroed() };
    caps.codec_type = codec_to_cuvid(codec);
    caps.chroma_format = CUDA_VIDEO_CHROMA_420;
    caps.bit_depth_minus8 = 0;
    let rc = unsafe { (rt.cuvid.cuvid_get_decoder_caps)(&mut caps) };
    if rc != CU_SUCCESS {
        return Ok(false);
    }
    let supports_nv12 = (caps.output_format_mask & (1u16 << CUDA_VIDEO_SURFACE_FORMAT_NV12)) != 0;
    Ok(
        caps.is_supported != 0
            && supports_nv12
            && caps.max_width >= 1920
            && caps.max_height >= 1080,
    )
}

/// Diagnostic probe for VA-API DRM runtime libraries (`libva.so.2` + `libva-drm.so.2`).
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub fn probe_vaapi_drm_libs_present() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| unsafe {
        open_shared_library(&[c"libva.so.2", c"libva.so"]).is_ok()
            && open_shared_library(&[c"libva-drm.so.2", c"libva-drm.so"]).is_ok()
    })
}

/// One Vulkan-CUDA shared NV12 surface slot in the zero-copy presentation pool.
#[cfg(target_os = "linux")]
struct SharedSurfaceSlot {
    surface: gpui::LinuxSurface,
    cuda_dev_ptr: u64,
    y_pitch: usize,
    uv_offset: u64,
    uv_pitch: usize,
}

#[cfg(target_os = "linux")]
impl SharedSurfaceSlot {
    fn allocate(
        gpu: &gpui::LinuxGpuDevice,
        cu_ctx: &Arc<SharedCudaContext>,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let surface = gpu
            .create_nv12_surface(width, height)
            .context("Failed to allocate Vulkan external-memory NV12 surface")?;
        let fd = surface
            .take_external_fd()
            .context("Vulkan NV12 surface missing exportable OPAQUE_FD")?;
        let buf_size = surface.buffer_size();

        let mut handle_desc: CudaExternalMemoryHandleDesc = unsafe { std::mem::zeroed() };
        handle_desc.handle_type = CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD;
        handle_desc.fd = fd;
        handle_desc.size = buf_size;

        let mut ext_mem: *mut c_void = ptr::null_mut();
        let rc = unsafe { (cu_ctx.rt.cuda.cu_import_external_memory)(&mut ext_mem, &handle_desc) };
        if rc != CU_SUCCESS || ext_mem.is_null() {
            // Per CUDA spec, ownership of `fd` only transfers on CU_SUCCESS.
            unsafe {
                close(fd);
            }
            bail!("cuImportExternalMemory(OPAQUE_FD, size={buf_size}) failed (rc={rc}).");
        }

        let mut buf_desc: CudaExternalMemoryBufferDesc = unsafe { std::mem::zeroed() };
        buf_desc.offset = 0;
        buf_desc.size = buf_size;
        let mut cuda_dev_ptr = 0u64;
        let rc = unsafe {
            (cu_ctx.rt.cuda.cu_external_memory_get_mapped_buffer)(
                &mut cuda_dev_ptr,
                ext_mem,
                &buf_desc,
            )
        };
        if rc != CU_SUCCESS || cuda_dev_ptr == 0 {
            let _ = unsafe { (cu_ctx.rt.cuda.cu_destroy_external_memory)(ext_mem) };
            bail!("cuExternalMemoryGetMappedBuffer failed (rc={rc}).");
        }

        // Attach CUDA resource cleanup hook to `LinuxSurface` so CUDA unmaps/destroys its
        // external memory handle BEFORE Vulkan frees the underlying `VkBuffer` & `VkDeviceMemory`.
        let cleanup_ctx = Arc::clone(cu_ctx);
        let ext_mem_addr = ext_mem as usize;
        surface.set_external_cleanup(Box::new(move || {
            if let Ok(_guard) = cleanup_ctx.push() {
                if cuda_dev_ptr != 0 {
                    let _ = unsafe { (cleanup_ctx.rt.cuda.cu_mem_free_v2)(cuda_dev_ptr) };
                }
                if ext_mem_addr != 0 {
                    let _ = unsafe {
                        (cleanup_ctx.rt.cuda.cu_destroy_external_memory)(
                            ext_mem_addr as *mut c_void,
                        )
                    };
                }
            }
        }));

        Ok(Self {
            y_pitch: surface.y_pitch() as usize,
            uv_offset: surface.uv_offset(),
            uv_pitch: surface.uv_pitch() as usize,
            surface,
            cuda_dev_ptr,
        })
    }
}

/// Callback state owned behind a stable heap `Box` for the lifetime of `CUvideoparser`.
#[cfg(target_os = "linux")]
struct ParserState {
    rt: &'static CuvidRuntime,
    cu_ctx: Arc<SharedCudaContext>,
    gpu: gpui::LinuxGpuDevice,
    ctx_lock: *mut c_void,
    stream: *mut c_void,
    decoder: *mut c_void,
    target_width: u32,
    target_height: u32,
    color_space: LinuxColorSpace,
    is_full_range: bool,
    slots: Vec<SharedSurfaceSlot>,
    decoded_frames: VecDeque<(gpui::LinuxSurface, u32, u32)>,
    last_error: Option<String>,
}

#[cfg(target_os = "linux")]
impl ParserState {
    fn destroy_decoder(&mut self) {
        if !self.decoder.is_null() {
            let _ = unsafe { (self.rt.cuvid.cuvid_destroy_decoder)(self.decoder) };
            self.decoder = ptr::null_mut();
        }
    }

    fn handle_sequence(&mut self, fmt: &CuvidVideoFormat) -> Result<i32> {
        let (target_w, target_h) = fmt.target_dimensions();
        ensure!(
            target_w >= 2 && target_h >= 2,
            "CUVID sequence header reported invalid dimensions ({target_w}x{target_h})."
        );
        ensure!(
            fmt.chroma_format == CUDA_VIDEO_CHROMA_420,
            "Unsupported CUVID chroma format {} (expected 4:2:0).",
            fmt.chroma_format
        );
        ensure!(
            fmt.bit_depth_luma_minus8 == 0,
            "Unsupported {}-bit CUVID stream for 8-bit NV12 zero-copy path (falling back).",
            8 + fmt.bit_depth_luma_minus8
        );

        let (color_space, is_full_range) =
            decode_cuvid_color_info(fmt.video_format_flags, fmt.matrix_coefficients);
        self.color_space = color_space;
        self.is_full_range = is_full_range;

        let num_decode_surfaces = u64::from(fmt.min_num_decode_surfaces.max(4))
            .saturating_add(2)
            .min(20);

        if !self.decoder.is_null()
            && self.target_width == target_w
            && self.target_height == target_h
        {
            return Ok(num_decode_surfaces as i32);
        }

        self.destroy_decoder();
        self.slots.clear();

        let mut create_info: CuvidDecodeCreateInfo = unsafe { std::mem::zeroed() };
        create_info.ul_width = u64::from(fmt.coded_width.max(target_w));
        create_info.ul_height = u64::from(fmt.coded_height.max(target_h));
        create_info.ul_num_decode_surfaces = num_decode_surfaces;
        create_info.codec_type = fmt.codec;
        create_info.chroma_format = fmt.chroma_format;
        create_info.ul_creation_flags = u64::from(CUDA_VIDEO_CREATE_PREFER_CUVID);
        create_info.bit_depth_minus8 = u64::from(fmt.bit_depth_luma_minus8);
        create_info.ul_intra_decode_only = 0;
        create_info.ul_max_width = create_info.ul_width;
        create_info.ul_max_height = create_info.ul_height;
        create_info.display_area = CuvidRectI16 {
            left: fmt.display_area.left.clamp(0, i16::MAX as i32) as i16,
            top: fmt.display_area.top.clamp(0, i16::MAX as i32) as i16,
            right: if fmt.display_area.right > fmt.display_area.left {
                fmt.display_area.right.clamp(0, i16::MAX as i32) as i16
            } else {
                target_w.min(i16::MAX as u32) as i16
            },
            bottom: if fmt.display_area.bottom > fmt.display_area.top {
                fmt.display_area.bottom.clamp(0, i16::MAX as i32) as i16
            } else {
                target_h.min(i16::MAX as u32) as i16
            },
        };
        create_info.output_format = CUDA_VIDEO_SURFACE_FORMAT_NV12;
        create_info.deinterlace_mode = CUDA_VIDEO_DEINTERLACE_WEAVE;
        create_info.ul_target_width = u64::from(target_w);
        create_info.ul_target_height = u64::from(target_h);
        create_info.ul_num_output_surfaces = 2;
        create_info.vid_lock = self.ctx_lock;
        create_info.target_rect = CuvidRectI16 {
            left: 0,
            top: 0,
            right: target_w.min(i16::MAX as u32) as i16,
            bottom: target_h.min(i16::MAX as u32) as i16,
        };

        let mut decoder: *mut c_void = ptr::null_mut();
        let rc = unsafe { (self.rt.cuvid.cuvid_create_decoder)(&mut decoder, &mut create_info) };
        ensure!(
            rc == CU_SUCCESS && !decoder.is_null(),
            "cuvidCreateDecoder({target_w}x{target_h}) failed (rc={rc})."
        );
        self.decoder = decoder;
        self.target_width = target_w;
        self.target_height = target_h;

        // Pre-allocate the Vulkan-CUDA shared NV12 surface ring.
        for _ in 0..SURFACE_POOL_INITIAL_SLOTS {
            let slot = SharedSurfaceSlot::allocate(&self.gpu, &self.cu_ctx, target_w, target_h)?;
            self.slots.push(slot);
        }

        Ok(num_decode_surfaces as i32)
    }

    fn acquire_free_slot_index(&mut self) -> Result<usize> {
        if let Some(idx) = self
            .slots
            .iter()
            .position(|slot| slot.surface.strong_count() == 1)
        {
            return Ok(idx);
        }
        // If our local undisplayed output queue holds older frames, drop the oldest to free its slot.
        while self.decoded_frames.len() > 1 {
            self.decoded_frames.pop_front();
            if let Some(idx) = self
                .slots
                .iter()
                .position(|slot| slot.surface.strong_count() == 1)
            {
                return Ok(idx);
            }
        }
        if self.slots.len() < SURFACE_POOL_MAX_SLOTS {
            let slot = SharedSurfaceSlot::allocate(
                &self.gpu,
                &self.cu_ctx,
                self.target_width,
                self.target_height,
            )?;
            self.slots.push(slot);
            return Ok(self.slots.len() - 1);
        }
        bail!("All {SURFACE_POOL_MAX_SLOTS} zero-copy GPU surface slots are currently in flight.")
    }

    fn handle_display(&mut self, disp: &CuvidParserDispInfo) -> Result<()> {
        ensure!(
            !self.decoder.is_null(),
            "CUVID display callback fired without an active decoder."
        );
        let slot_idx = self.acquire_free_slot_index()?;

        let mut proc_params: CuvidProcParams = unsafe { std::mem::zeroed() };
        proc_params.progressive_frame = disp.progressive_frame;
        proc_params.second_field = 0;
        proc_params.top_field_first = disp.top_field_first;
        proc_params.unpaired_field = 0;
        proc_params.output_stream = self.stream;

        let mut src_ptr = 0u64;
        let mut src_pitch = 0u32;
        let rc = unsafe {
            (self.rt.cuvid.cuvid_map_video_frame64)(
                self.decoder,
                disp.picture_index,
                &mut src_ptr,
                &mut src_pitch,
                &mut proc_params,
            )
        };
        ensure!(
            rc == CU_SUCCESS && src_ptr != 0 && src_pitch > 0,
            "cuvidMapVideoFrame64(pic={}) failed (rc={rc}).",
            disp.picture_index
        );

        let copy_res = (|| -> Result<()> {
            let slot = &self.slots[slot_idx];
            let width = self.target_width as usize;
            let height = self.target_height as usize;
            let uv_width_bytes = (self.target_width.div_ceil(2) * 2) as usize;
            let uv_height = self.target_height.div_ceil(2) as usize;

            // GPU VRAM -> GPU VRAM copy of Y plane (zero CPU bytes touched).
            let copy_y = CudaMemcpy2d {
                src_x_in_bytes: 0,
                src_y: 0,
                src_memory_type: CU_MEMORYTYPE_DEVICE,
                _pad0: 0,
                src_host: ptr::null(),
                src_device: src_ptr,
                src_array: ptr::null_mut(),
                src_pitch: src_pitch as usize,
                dst_x_in_bytes: 0,
                dst_y: 0,
                dst_memory_type: CU_MEMORYTYPE_DEVICE,
                _pad1: 0,
                dst_host: ptr::null_mut(),
                dst_device: slot.cuda_dev_ptr,
                dst_array: ptr::null_mut(),
                dst_pitch: slot.y_pitch,
                width_in_bytes: width,
                height,
            };
            let rc = unsafe { (self.rt.cuda.cu_memcpy_2d_async_v2)(&copy_y, self.stream) };
            ensure!(
                rc == CU_SUCCESS,
                "cuMemcpy2DAsync_v2 (Y plane) failed (rc={rc})."
            );

            // GPU VRAM -> GPU VRAM copy of interleaved CbCr (UV) plane.
            let src_uv_ptr = src_ptr
                .checked_add(u64::from(src_pitch) * u64::from(self.target_height))
                .context("CUVID NV12 UV source pointer overflow")?;
            let copy_uv = CudaMemcpy2d {
                src_x_in_bytes: 0,
                src_y: 0,
                src_memory_type: CU_MEMORYTYPE_DEVICE,
                _pad0: 0,
                src_host: ptr::null(),
                src_device: src_uv_ptr,
                src_array: ptr::null_mut(),
                src_pitch: src_pitch as usize,
                dst_x_in_bytes: 0,
                dst_y: 0,
                dst_memory_type: CU_MEMORYTYPE_DEVICE,
                _pad1: 0,
                dst_host: ptr::null_mut(),
                dst_device: slot.cuda_dev_ptr + slot.uv_offset,
                dst_array: ptr::null_mut(),
                dst_pitch: slot.uv_pitch,
                width_in_bytes: uv_width_bytes,
                height: uv_height,
            };
            let rc = unsafe { (self.rt.cuda.cu_memcpy_2d_async_v2)(&copy_uv, self.stream) };
            ensure!(
                rc == CU_SUCCESS,
                "cuMemcpy2DAsync_v2 (UV plane) failed (rc={rc})."
            );

            // Synchronize the CUDA stream so VRAM writes are 100% visible to Vulkan before handing
            // the `LinuxSurface` handle to GPUI's presentation queue.
            let rc = unsafe { (self.rt.cuda.cu_stream_synchronize)(self.stream) };
            ensure!(rc == CU_SUCCESS, "cuStreamSynchronize failed (rc={rc}).");

            slot.surface
                .mark_updated(self.color_space.as_u32(), self.is_full_range);
            self.decoded_frames.push_back((
                slot.surface.clone(),
                self.target_width,
                self.target_height,
            ));
            Ok(())
        })();

        let _ = unsafe { (self.rt.cuvid.cuvid_unmap_video_frame64)(self.decoder, src_ptr) };
        copy_res
    }
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn on_cuvid_sequence(
    user_data: *mut c_void,
    format: *mut CuvidVideoFormat,
) -> i32 {
    if user_data.is_null() || format.is_null() {
        return 0;
    }
    let state = unsafe { &mut *(user_data as *mut ParserState) };
    let fmt = unsafe { &*format };
    match state.handle_sequence(fmt) {
        Ok(num_surfaces) => num_surfaces,
        Err(err) => {
            state.last_error = Some(format!("{err:#}"));
            0
        }
    }
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn on_cuvid_decode(user_data: *mut c_void, pic_params: *mut c_void) -> i32 {
    if user_data.is_null() || pic_params.is_null() {
        return 0;
    }
    let state = unsafe { &mut *(user_data as *mut ParserState) };
    if state.decoder.is_null() {
        state.last_error = Some("CUVID decode callback fired without active decoder.".into());
        return 0;
    }
    let rc = unsafe { (state.rt.cuvid.cuvid_decode_picture)(state.decoder, pic_params) };
    if rc != CU_SUCCESS {
        state.last_error = Some(format!("cuvidDecodePicture failed (rc={rc})."));
        return 0;
    }
    1
}

#[cfg(target_os = "linux")]
unsafe extern "C" fn on_cuvid_display(
    user_data: *mut c_void,
    disp_info: *mut CuvidParserDispInfo,
) -> i32 {
    if user_data.is_null() {
        return 0;
    }
    if disp_info.is_null() {
        return 1;
    }
    let state = unsafe { &mut *(user_data as *mut ParserState) };
    let disp = unsafe { &*disp_info };
    match state.handle_display(disp) {
        Ok(()) => 1,
        Err(err) => {
            state.last_error = Some(format!("{err:#}"));
            0
        }
    }
}

/// Direct hardware zero-copy NVDEC decoder outputting `gpui::LinuxSurface` GPU frames.
#[cfg(target_os = "linux")]
pub struct CuvidZeroCopyDecoder {
    codec: Codec,
    parser: *mut c_void,
    state: Box<ParserState>,
    frame_timestamp: i64,
}

#[cfg(target_os = "linux")]
impl CuvidZeroCopyDecoder {
    pub fn new(codec: Codec, gpu: gpui::LinuxGpuDevice) -> Result<Self> {
        ensure!(
            !gpu.is_software_emulated(),
            "Skipping CUVID zero-copy decode on software Vulkan adapter '{}'.",
            gpu.device_name()
        );
        ensure!(
            probe_direct_cuvid(codec),
            "NVIDIA NVDEC hardware decode is unavailable for {codec:?}."
        );
        let rt = load_runtime()?;
        let cu_ctx = SharedCudaContext::new(rt)?;
        let _guard = cu_ctx.push()?;

        let mut ctx_lock: *mut c_void = ptr::null_mut();
        let rc = unsafe { (rt.cuvid.cuvid_ctx_lock_create)(&mut ctx_lock, cu_ctx.ctx) };
        ensure!(
            rc == CU_SUCCESS && !ctx_lock.is_null(),
            "cuvidCtxLockCreate failed (rc={rc})."
        );

        let mut stream: *mut c_void = ptr::null_mut();
        // CU_STREAM_NON_BLOCKING = 1
        let rc = unsafe { (rt.cuda.cu_stream_create)(&mut stream, 1) };
        if rc != CU_SUCCESS || stream.is_null() {
            let _ = unsafe { (rt.cuvid.cuvid_ctx_lock_destroy)(ctx_lock) };
            bail!("cuStreamCreate failed (rc={rc}).");
        }

        let mut state = Box::new(ParserState {
            rt,
            cu_ctx,
            gpu,
            ctx_lock,
            stream,
            decoder: ptr::null_mut(),
            target_width: 0,
            target_height: 0,
            color_space: LinuxColorSpace::Bt709,
            is_full_range: false,
            slots: Vec::with_capacity(SURFACE_POOL_INITIAL_SLOTS),
            decoded_frames: VecDeque::with_capacity(4),
            last_error: None,
        });

        let mut params: CuvidParserParams = unsafe { std::mem::zeroed() };
        params.codec_type = codec_to_cuvid(codec);
        params.ul_max_num_decode_surfaces = 16;
        params.ul_clock_rate = 1_000_000;
        params.ul_error_threshold = 100;
        params.ul_max_display_delay = 0;
        params.b_annexb_flags = u32::from(codec_uses_annex_b(codec));
        params.p_user_data = (&mut *state as *mut ParserState).cast::<c_void>();
        params.pfn_sequence_callback = Some(on_cuvid_sequence);
        params.pfn_decode_picture = Some(on_cuvid_decode);
        params.pfn_display_picture = Some(on_cuvid_display);

        let mut parser: *mut c_void = ptr::null_mut();
        let rc = unsafe { (rt.cuvid.cuvid_create_video_parser)(&mut parser, &mut params) };
        if rc != CU_SUCCESS || parser.is_null() {
            let _ = unsafe { (rt.cuda.cu_stream_destroy_v2)(stream) };
            let _ = unsafe { (rt.cuvid.cuvid_ctx_lock_destroy)(ctx_lock) };
            bail!("cuvidCreateVideoParser({codec:?}) failed (rc={rc}).");
        }

        Ok(Self {
            codec,
            parser,
            state,
            frame_timestamp: 0,
        })
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Feeds one encoded access unit into NVDEC and returns the newest decoded zero-copy GPU
    /// frame (if one became ready synchronously).
    pub fn decode_packet(&mut self, bytes: &[u8]) -> Result<Option<crate::platform::VideoFrame>> {
        if bytes.is_empty() {
            return Ok(None);
        }
        let _guard = self.state.cu_ctx.push()?;
        self.state.last_error = None;

        self.frame_timestamp = self.frame_timestamp.wrapping_add(1);
        let mut packet = CuvidSourceDataPacket {
            flags: CUVID_PKT_TIMESTAMP | CUVID_PKT_ENDOFPICTURE,
            payload_size: bytes.len() as u64,
            payload: bytes.as_ptr(),
            timestamp: self.frame_timestamp,
        };
        let rc = unsafe { (self.state.rt.cuvid.cuvid_parse_video_data)(self.parser, &mut packet) };
        if let Some(err) = self.state.last_error.take() {
            bail!("NVDEC decode failed: {err}");
        }
        ensure!(
            rc == CU_SUCCESS,
            "cuvidParseVideoData({:?}) failed (rc={rc}).",
            self.codec
        );

        let mut latest = None;
        while let Some((surface, width, height)) = self.state.decoded_frames.pop_front() {
            latest = Some(crate::platform::linux::make_gpu_video_frame(
                surface, width, height,
            ));
        }
        Ok(latest)
    }
}

#[cfg(target_os = "linux")]
impl Drop for CuvidZeroCopyDecoder {
    fn drop(&mut self) {
        if let Ok(_guard) = self.state.cu_ctx.push() {
            if !self.parser.is_null() {
                let mut eos = CuvidSourceDataPacket {
                    flags: CUVID_PKT_ENDOFSTREAM,
                    payload_size: 0,
                    payload: ptr::null(),
                    timestamp: 0,
                };
                let _ =
                    unsafe { (self.state.rt.cuvid.cuvid_parse_video_data)(self.parser, &mut eos) };
                let _ = unsafe { (self.state.rt.cuvid.cuvid_destroy_video_parser)(self.parser) };
                self.parser = ptr::null_mut();
            }
            self.state.decoded_frames.clear();
            self.state.slots.clear();
            self.state.destroy_decoder();
            if !self.state.stream.is_null() {
                let _ = unsafe { (self.state.rt.cuda.cu_stream_destroy_v2)(self.state.stream) };
                self.state.stream = ptr::null_mut();
            }
            if !self.state.ctx_lock.is_null() {
                let _ =
                    unsafe { (self.state.rt.cuvid.cuvid_ctx_lock_destroy)(self.state.ctx_lock) };
                self.state.ctx_lock = ptr::null_mut();
            }
        }
    }
}
