use std::fmt;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering},
};

use anyhow::{Context as _, Result, ensure};
use blade_graphics as gpu;

use super::BladePipelines;

const ROW_PITCH_ALIGNMENT: u32 = 256;
const PLANE_OFFSET_ALIGNMENT: u64 = 4096;
const BUFFER_SIZE_ALIGNMENT: u64 = 65_536;
const MAX_VIDEO_DIMENSION: u32 = 16_384;

/// Color matrix selector passed to the Blade YCbCr->RGB surface shader.
pub const LINUX_SURFACE_COLOR_SPACE_BT709: u32 = 0;
/// BT.601 color matrix selector for the Blade YCbCr->RGB surface shader.
pub const LINUX_SURFACE_COLOR_SPACE_BT601: u32 = 1;
/// BT.2020 NCL color matrix selector for the Blade YCbCr->RGB surface shader.
pub const LINUX_SURFACE_COLOR_SPACE_BT2020: u32 = 2;

const fn align_up_u32(value: u32, align: u32) -> u32 {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

const fn align_up_u64(value: u64, align: u64) -> u64 {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

/// Handle to GPUI's Vulkan/Blade GPU context on Linux, safe to share with the background
/// video decode thread so hardware decoders can allocate Vulkan external-memory surfaces
/// directly on GPUI's presentation device.
#[derive(Clone)]
pub struct LinuxGpuDevice {
    gpu: Arc<gpu::Context>,
}

impl fmt::Debug for LinuxGpuDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let info = self.gpu.device_information();
        f.debug_struct("LinuxGpuDevice")
            .field("device_name", &info.device_name)
            .field("driver_name", &info.driver_name)
            .field("is_software_emulated", &info.is_software_emulated)
            .finish()
    }
}

impl LinuxGpuDevice {
    pub(crate) fn from_arc(gpu: Arc<gpu::Context>) -> Self {
        Self { gpu }
    }

    /// Initializes a headless Vulkan/Blade context (no windowing system required) for
    /// hardware zero-copy testing and offscreen verification.
    pub fn new_headless() -> Result<Self> {
        let gpu = Arc::new(
            unsafe {
                gpu::Context::init(gpu::ContextDesc {
                    presentation: false,
                    validation: false,
                    ..Default::default()
                })
            }
            .map_err(|err| anyhow::anyhow!("Failed to initialize headless Blade GPU: {err:?}"))?,
        );
        Ok(Self { gpu })
    }

    /// Returns `true` when the underlying Vulkan adapter is software-emulated (e.g. llvmpipe).
    pub fn is_software_emulated(&self) -> bool {
        self.gpu.device_information().is_software_emulated
    }

    /// Returns the Vulkan physical device name.
    pub fn device_name(&self) -> &str {
        &self.gpu.device_information().device_name
    }

    /// Returns the Vulkan driver name.
    pub fn driver_name(&self) -> &str {
        &self.gpu.device_information().driver_name
    }

    /// Allocates an NV12 GPU video surface backed by an exportable Vulkan `OPAQUE_FD` staging
    /// buffer (importable directly into CUDA via `cuImportExternalMemory`) paired with
    /// device-local `R8Unorm` (Y) and `Rg8Unorm` (CbCr) sampled textures.
    pub fn create_nv12_surface(&self, width: u32, height: u32) -> Result<LinuxSurface> {
        ensure!(
            !self.is_software_emulated(),
            "Refusing external-memory video surface allocation on software Vulkan adapter '{}'.",
            self.device_name()
        );
        ensure!(
            width >= 2
                && height >= 2
                && width <= MAX_VIDEO_DIMENSION
                && height <= MAX_VIDEO_DIMENSION,
            "Unsupported Linux GPU video surface dimensions ({width}x{height})."
        );

        let y_pitch = align_up_u32(width, ROW_PITCH_ALIGNMENT);
        let uv_width = width.div_ceil(2);
        let uv_height = height.div_ceil(2);
        let uv_pitch = align_up_u32(uv_width.saturating_mul(2), ROW_PITCH_ALIGNMENT);
        let y_plane_bytes = u64::from(y_pitch)
            .checked_mul(u64::from(height))
            .context("Y plane byte size overflow")?;
        let uv_offset = align_up_u64(y_plane_bytes, PLANE_OFFSET_ALIGNMENT);
        let uv_plane_bytes = u64::from(uv_pitch)
            .checked_mul(u64::from(uv_height))
            .context("UV plane byte size overflow")?;
        let total_size = align_up_u64(
            uv_offset
                .checked_add(uv_plane_bytes)
                .context("NV12 total buffer size overflow")?,
            BUFFER_SIZE_ALIGNMENT,
        );

        let nv12_buffer = self.gpu.create_buffer(gpu::BufferDesc {
            name: "linux video nv12 external",
            size: total_size,
            memory: gpu::Memory::External(gpu::ExternalMemorySource::Fd(None)),
        });

        let external_fd = match self.gpu.get_external_buffer_source(nv12_buffer) {
            Some(gpu::ExternalMemorySource::Fd(Some(fd))) if fd >= 0 => fd,
            other => {
                self.gpu.destroy_buffer(nv12_buffer);
                anyhow::bail!(
                    "Vulkan external buffer export did not return a valid POSIX fd ({other:?})."
                );
            }
        };

        let y_texture = self.gpu.create_texture(gpu::TextureDesc {
            name: "linux video y plane",
            format: gpu::TextureFormat::R8Unorm,
            size: gpu::Extent {
                width,
                height,
                depth: 1,
            },
            array_layer_count: 1,
            mip_level_count: 1,
            sample_count: 1,
            dimension: gpu::TextureDimension::D2,
            usage: gpu::TextureUsage::COPY | gpu::TextureUsage::RESOURCE,
            external: None,
        });
        let y_view = self.gpu.create_texture_view(
            y_texture,
            gpu::TextureViewDesc {
                name: "linux video y view",
                format: gpu::TextureFormat::R8Unorm,
                dimension: gpu::ViewDimension::D2,
                subresources: &Default::default(),
            },
        );

        let uv_texture = self.gpu.create_texture(gpu::TextureDesc {
            name: "linux video uv plane",
            format: gpu::TextureFormat::Rg8Unorm,
            size: gpu::Extent {
                width: uv_width,
                height: uv_height,
                depth: 1,
            },
            array_layer_count: 1,
            mip_level_count: 1,
            sample_count: 1,
            dimension: gpu::TextureDimension::D2,
            usage: gpu::TextureUsage::COPY | gpu::TextureUsage::RESOURCE,
            external: None,
        });
        let uv_view = self.gpu.create_texture_view(
            uv_texture,
            gpu::TextureViewDesc {
                name: "linux video uv view",
                format: gpu::TextureFormat::Rg8Unorm,
                dimension: gpu::ViewDimension::D2,
                subresources: &Default::default(),
            },
        );

        Ok(LinuxSurface {
            inner: Arc::new(LinuxSurfaceInner {
                gpu: Arc::clone(&self.gpu),
                nv12_buffer,
                y_texture,
                y_view,
                uv_texture,
                uv_view,
                width,
                height,
                uv_width,
                uv_height,
                y_pitch,
                uv_offset,
                uv_pitch,
                buffer_size: total_size,
                external_fd: AtomicI32::new(external_fd),
                initialized: AtomicBool::new(false),
                generation: AtomicU64::new(0),
                uploaded_generation: AtomicU64::new(0),
                color_space: AtomicU32::new(LINUX_SURFACE_COLOR_SPACE_BT709),
                full_range: AtomicBool::new(false),
                external_cleanup: Mutex::new(None),
            }),
        })
    }

    /// Renders `surface` through the real Blade `fs_surface` YCbCr->RGB pipeline into an
    /// offscreen `Rgba8Unorm` target texture and returns its tightly packed RGBA pixels.
    /// Intended for headless GPU integration verification (never called on the live viewer path).
    pub fn render_surface_offscreen_rgba(
        &self,
        surface: &LinuxSurface,
        dst_width: u32,
        dst_height: u32,
    ) -> Result<Vec<u8>> {
        ensure!(
            dst_width > 0 && dst_height > 0,
            "Offscreen render dimensions must be positive."
        );
        let surface_info = gpu::SurfaceInfo {
            format: gpu::TextureFormat::Rgba8Unorm,
            alpha: gpu::AlphaMode::PreMultiplied,
        };
        let mut pipelines = BladePipelines::new(&self.gpu, surface_info, 1);
        let sampler = self.gpu.create_sampler(gpu::SamplerDesc {
            name: "offscreen surface sampler",
            mag_filter: gpu::FilterMode::Linear,
            min_filter: gpu::FilterMode::Linear,
            ..Default::default()
        });
        let target_texture = self.gpu.create_texture(gpu::TextureDesc {
            name: "offscreen video target",
            format: gpu::TextureFormat::Rgba8Unorm,
            size: gpu::Extent {
                width: dst_width,
                height: dst_height,
                depth: 1,
            },
            array_layer_count: 1,
            mip_level_count: 1,
            sample_count: 1,
            dimension: gpu::TextureDimension::D2,
            usage: gpu::TextureUsage::TARGET | gpu::TextureUsage::COPY,
            external: None,
        });
        let target_view = self.gpu.create_texture_view(
            target_texture,
            gpu::TextureViewDesc {
                name: "offscreen video target view",
                format: gpu::TextureFormat::Rgba8Unorm,
                dimension: gpu::ViewDimension::D2,
                subresources: &Default::default(),
            },
        );
        let readback_pitch = align_up_u32(dst_width * 4, ROW_PITCH_ALIGNMENT);
        let readback_size = u64::from(readback_pitch) * u64::from(dst_height);
        let readback_buf = self.gpu.create_buffer(gpu::BufferDesc {
            name: "offscreen video readback",
            size: readback_size,
            memory: gpu::Memory::Shared,
        });
        let mut encoder = self.gpu.create_command_encoder(gpu::CommandEncoderDesc {
            name: "offscreen video test",
            buffer_count: 1,
        });

        encoder.start();
        encoder.init_texture(target_texture);
        surface.ensure_initialized(&mut encoder);
        if surface.needs_upload() {
            let mut transfer = encoder.transfer("upload video surface");
            surface.record_upload_if_needed(&mut transfer);
        }
        {
            let mut pass = encoder.render(
                "offscreen surface",
                gpu::RenderTargetSet {
                    colors: &[gpu::RenderTarget {
                        view: target_view,
                        init_op: gpu::InitOp::Clear(gpu::TextureColor::TransparentBlack),
                        finish_op: gpu::FinishOp::Store,
                    }],
                    depth_stencil: None,
                },
            );
            super::blade_renderer::draw_single_linux_surface(
                &mut pass,
                &pipelines,
                sampler,
                surface,
                dst_width as f32,
                dst_height as f32,
            );
        }
        {
            let mut transfer = encoder.transfer("readback target");
            transfer.copy_texture_to_buffer(
                gpu::TexturePiece {
                    texture: target_texture,
                    mip_level: 0,
                    array_layer: 0,
                    origin: [0, 0, 0],
                },
                readback_buf.at(0),
                readback_pitch,
                gpu::Extent {
                    width: dst_width,
                    height: dst_height,
                    depth: 1,
                },
            );
        }
        let sp = self.gpu.submit(&mut encoder);
        let ok = self.gpu.wait_for(&sp, 5000);
        let mut rgba = Vec::with_capacity((dst_width * dst_height * 4) as usize);
        if ok {
            let base = readback_buf.data();
            let row_bytes = (dst_width * 4) as usize;
            for y in 0..dst_height as usize {
                let row = unsafe {
                    std::slice::from_raw_parts(
                        base.add(y * readback_pitch as usize),
                        row_bytes,
                    )
                };
                rgba.extend_from_slice(row);
            }
        }

        self.gpu.destroy_command_encoder(&mut encoder);
        self.gpu.destroy_buffer(readback_buf);
        self.gpu.destroy_texture_view(target_view);
        self.gpu.destroy_texture(target_texture);
        self.gpu.destroy_sampler(sampler);
        pipelines.destroy(&self.gpu);

        ensure!(ok, "Timed out waiting for offscreen Vulkan surface render.");
        Ok(rgba)
    }
}

struct LinuxSurfaceInner {
    gpu: Arc<gpu::Context>,
    nv12_buffer: gpu::Buffer,
    y_texture: gpu::Texture,
    y_view: gpu::TextureView,
    uv_texture: gpu::Texture,
    uv_view: gpu::TextureView,
    width: u32,
    height: u32,
    uv_width: u32,
    uv_height: u32,
    y_pitch: u32,
    uv_offset: u64,
    uv_pitch: u32,
    buffer_size: u64,
    external_fd: AtomicI32,
    initialized: AtomicBool,
    generation: AtomicU64,
    uploaded_generation: AtomicU64,
    color_space: AtomicU32,
    full_range: AtomicBool,
    external_cleanup: Mutex<Option<Box<dyn FnOnce() + Send + Sync>>>,
}

impl Drop for LinuxSurfaceInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.external_cleanup.lock()
            && let Some(cleanup) = guard.take()
        {
            cleanup();
        }
        let fd = self.external_fd.swap(-1, Ordering::AcqRel);
        if fd >= 0 {
            // SAFETY: `fd` was exported by `vkGetMemoryFdKHR` and never transferred to an external importer.
            unsafe {
                libc::close(fd);
            }
        }
        self.gpu.destroy_texture_view(self.y_view);
        self.gpu.destroy_texture_view(self.uv_view);
        self.gpu.destroy_texture(self.y_texture);
        self.gpu.destroy_texture(self.uv_texture);
        self.gpu.destroy_buffer(self.nv12_buffer);
    }
}

/// Zero-copy Linux GPU video surface holding Vulkan external-memory NV12 backing storage and
/// sampled Y/CbCr textures for direct rendering inside GPUI's `BladeRenderer`.
#[derive(Clone)]
pub struct LinuxSurface {
    inner: Arc<LinuxSurfaceInner>,
}

impl fmt::Debug for LinuxSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinuxSurface")
            .field("width", &self.inner.width)
            .field("height", &self.inner.height)
            .field("y_pitch", &self.inner.y_pitch)
            .field("uv_offset", &self.inner.uv_offset)
            .field("uv_pitch", &self.inner.uv_pitch)
            .field("generation", &self.inner.generation.load(Ordering::Relaxed))
            .finish()
    }
}

impl LinuxSurface {
    /// Visible video frame width in pixels.
    pub fn width(&self) -> u32 {
        self.inner.width
    }

    /// Visible video frame height in pixels.
    pub fn height(&self) -> u32 {
        self.inner.height
    }

    /// Row stride in bytes of the Y plane inside the shared external NV12 GPU buffer.
    pub fn y_pitch(&self) -> u32 {
        self.inner.y_pitch
    }

    /// Byte offset of the interleaved CbCr (UV) plane inside the shared external NV12 GPU buffer.
    pub fn uv_offset(&self) -> u64 {
        self.inner.uv_offset
    }

    /// Row stride in bytes of the interleaved CbCr (UV) plane inside the shared external NV12 GPU buffer.
    pub fn uv_pitch(&self) -> u32 {
        self.inner.uv_pitch
    }

    /// Total Vulkan external memory allocation size in bytes.
    pub fn buffer_size(&self) -> u64 {
        self.inner.buffer_size
    }

    /// Transfers sole ownership of the exported `OPAQUE_FD` handle to an external GPU API
    /// (such as CUDA `cuImportExternalMemory`). Subsequent calls return `None`.
    pub fn take_external_fd(&self) -> Option<i32> {
        let fd = self.inner.external_fd.swap(-1, Ordering::AcqRel);
        (fd >= 0).then_some(fd)
    }

    /// Registers a cleanup callback invoked before Vulkan destroys the underlying external
    /// buffer and device memory (used to release CUDA external memory mappings in strict order).
    pub fn set_external_cleanup(&self, cleanup: Box<dyn FnOnce() + Send + Sync>) {
        if let Ok(mut guard) = self.inner.external_cleanup.lock() {
            *guard = Some(cleanup);
        }
    }

    /// Marks the external NV12 GPU buffer as freshly written by the hardware decoder so
    /// `BladeRenderer` performs a GPU-side VRAM copy into the sampled Y/CbCr textures.
    pub fn mark_updated(&self, color_space: u32, full_range: bool) {
        self.inner.color_space.store(color_space, Ordering::Relaxed);
        self.inner.full_range.store(full_range, Ordering::Relaxed);
        self.inner.generation.fetch_add(1, Ordering::Release);
    }

    /// Returns the monotonic frame generation written to this surface.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// Returns the number of live clones sharing this GPU surface slot.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    pub(crate) fn ptr_id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    pub(crate) fn ensure_initialized(&self, encoder: &mut gpu::CommandEncoder) {
        if !self.inner.initialized.swap(true, Ordering::AcqRel) {
            encoder.init_texture(self.inner.y_texture);
            encoder.init_texture(self.inner.uv_texture);
        }
    }

    pub(crate) fn needs_upload(&self) -> bool {
        let generation = self.inner.generation.load(Ordering::Acquire);
        generation > 0 && self.inner.uploaded_generation.load(Ordering::Acquire) != generation
    }

    pub(crate) fn record_upload_if_needed(&self, transfers: &mut gpu::TransferCommandEncoder) {
        let generation = self.inner.generation.load(Ordering::Acquire);
        if generation == 0 || self.inner.uploaded_generation.load(Ordering::Acquire) == generation {
            return;
        }
        transfers.copy_buffer_to_texture(
            self.inner.nv12_buffer.at(0),
            self.inner.y_pitch,
            gpu::TexturePiece {
                texture: self.inner.y_texture,
                mip_level: 0,
                array_layer: 0,
                origin: [0, 0, 0],
            },
            gpu::Extent {
                width: self.inner.width,
                height: self.inner.height,
                depth: 1,
            },
        );
        transfers.copy_buffer_to_texture(
            self.inner.nv12_buffer.at(self.inner.uv_offset),
            self.inner.uv_pitch,
            gpu::TexturePiece {
                texture: self.inner.uv_texture,
                mip_level: 0,
                array_layer: 0,
                origin: [0, 0, 0],
            },
            gpu::Extent {
                width: self.inner.uv_width,
                height: self.inner.uv_height,
                depth: 1,
            },
        );
        self.inner
            .uploaded_generation
            .store(generation, Ordering::Release);
    }

    pub(crate) fn y_view(&self) -> gpu::TextureView {
        self.inner.y_view
    }

    pub(crate) fn uv_view(&self) -> gpu::TextureView {
        self.inner.uv_view
    }

    pub(crate) fn color_space(&self) -> u32 {
        self.inner.color_space.load(Ordering::Relaxed)
    }

    pub(crate) fn is_full_range(&self) -> bool {
        self.inner.full_range.load(Ordering::Relaxed)
    }
}
