use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{Arc, Mutex},
};

use anyhow::{Result, bail};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum SurfaceKind {
    #[default]
    None = 0,
    MacosCvPixelBuffer = 1,
    WindowsD3d11Texture2D = 2,
    WindowsDxgiSharedHandle = 3,
    CpuBgra8 = 4,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum FrameSource {
    #[default]
    Live = 0,
    Rewind = 1,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum ColorSpace {
    #[default]
    SdrSrgbBt709 = 0,
    Hdr10Bt2020Pq = 1,
}

/// Returns `true` for 8-bit SDR NV12 FourCC formats (`'420f'` and `'420v'`), excluding 10-bit P010.
pub const fn is_macos_sdr_8bit_fourcc(fourcc: u32) -> bool {
    matches!(fourcc, 0x3432_3066 | 0x3432_3076)
}

#[cfg(target_os = "macos")]
mod macos_cf {
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub fn CFRetain(cf: *const c_void) -> *const c_void;
        pub fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        pub fn CVPixelBufferGetIOSurface(pixel_buffer: *const c_void) -> *mut c_void;
    }
}

/// RAII wrapper holding a `+1` CoreFoundation retain on a macOS `CVPixelBufferRef`.
#[cfg(target_os = "macos")]
pub struct RetainedCvPixelBuffer {
    ptr: *mut c_void,
}

#[cfg(target_os = "macos")]
unsafe impl Send for RetainedCvPixelBuffer {}
#[cfg(target_os = "macos")]
unsafe impl Sync for RetainedCvPixelBuffer {}

#[cfg(target_os = "macos")]
impl RetainedCvPixelBuffer {
    /// Retains a borrowed `CVPixelBufferRef` (`CFRetain`), returning `None` if null.
    ///
    /// # Safety
    /// `ptr` must be a valid `CVPixelBufferRef` (or null).
    pub unsafe fn retain(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        unsafe {
            macos_cf::CFRetain(ptr.cast());
        }
        Some(Self { ptr })
    }

    /// Takes ownership of an already-retained (`+1`) `CVPixelBufferRef`.
    ///
    /// # Safety
    /// `ptr` must hold a `+1` CoreFoundation retain owned by the caller.
    pub unsafe fn from_retained(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self { ptr })
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.ptr
    }

    pub fn io_surface_ptr(&self) -> *mut c_void {
        // SAFETY: `self.ptr` is a retained `CVPixelBufferRef`.
        unsafe { macos_cf::CVPixelBufferGetIOSurface(self.ptr.cast()) }
    }
}

#[cfg(target_os = "macos")]
impl Clone for RetainedCvPixelBuffer {
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` is a live retained `CVPixelBufferRef`.
        unsafe {
            macos_cf::CFRetain(self.ptr.cast());
        }
        Self { ptr: self.ptr }
    }
}

#[cfg(target_os = "macos")]
impl Drop for RetainedCvPixelBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: Matches the `+1` retain acquired in `retain`/`from_retained`/`clone`.
            unsafe {
                macos_cf::CFRelease(self.ptr.cast());
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

/// RAII wrapper for an owned Windows DXGI NT shared `HANDLE` (`CloseHandle` on drop).
#[cfg(target_os = "windows")]
pub struct OwnedWindowsHandle(pub windows::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
unsafe impl Send for OwnedWindowsHandle {}
#[cfg(target_os = "windows")]
unsafe impl Sync for OwnedWindowsHandle {}

#[cfg(target_os = "windows")]
impl Drop for OwnedWindowsHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.0);
            }
            self.0 = windows::Win32::Foundation::HANDLE(std::ptr::null_mut());
        }
    }
}

/// Platform-native zero-copy GPU surface or CPU BGRA8 fallback payload.
#[derive(Clone)]
pub enum VideoSurfacePayload {
    #[cfg(target_os = "macos")]
    MacosCvPixelBuffer(RetainedCvPixelBuffer),
    #[cfg(target_os = "windows")]
    WindowsD3d11Texture {
        texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        shared_handle: Option<Arc<OwnedWindowsHandle>>,
    },
    CpuBgra8 {
        data: Arc<Vec<u8>>,
        stride: u32,
    },
}

impl VideoSurfacePayload {
    pub fn surface_kind(&self) -> SurfaceKind {
        match self {
            #[cfg(target_os = "macos")]
            Self::MacosCvPixelBuffer(_) => SurfaceKind::MacosCvPixelBuffer,
            #[cfg(target_os = "windows")]
            Self::WindowsD3d11Texture { .. } => SurfaceKind::WindowsD3d11Texture2D,
            Self::CpuBgra8 { .. } => SurfaceKind::CpuBgra8,
        }
    }

    pub fn native_surface_ptr(&self) -> *mut c_void {
        match self {
            #[cfg(target_os = "macos")]
            Self::MacosCvPixelBuffer(buf) => buf.as_ptr(),
            #[cfg(target_os = "windows")]
            Self::WindowsD3d11Texture { texture, .. } => {
                use windows_core::Interface;
                texture.as_raw()
            }
            Self::CpuBgra8 { .. } => std::ptr::null_mut(),
        }
    }

    pub fn native_aux_handle_ptr(&self) -> *mut c_void {
        match self {
            #[cfg(target_os = "macos")]
            Self::MacosCvPixelBuffer(buf) => buf.io_surface_ptr(),
            #[cfg(target_os = "windows")]
            Self::WindowsD3d11Texture { shared_handle, .. } => shared_handle
                .as_ref()
                .map_or(std::ptr::null_mut(), |h| h.0.0),
            Self::CpuBgra8 { .. } => std::ptr::null_mut(),
        }
    }

    pub fn cpu_bgra(&self) -> (*const u8, usize, u32) {
        match self {
            Self::CpuBgra8 { data, stride } => (data.as_ptr(), data.len(), *stride),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            _ => (std::ptr::null(), 0, 0),
        }
    }
}

/// Immutable, cheaply cloneable (refcounted GPU handle) video frame snapshot.
#[derive(Clone)]
pub struct VideoFrameSnapshot {
    pub session_id: u64,
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    pub frame_source: FrameSource,
    pub color_space: ColorSpace,
    pub pixel_format: u32,
    pub is_hdr: bool,
    pub is_sdr_8bit: bool,
    pub timestamp_us: u64,
    pub payload: VideoSurfacePayload,
}

#[derive(Default)]
struct VideoMailboxState {
    queue: VecDeque<VideoFrameSnapshot>,
    last_acquired_seq: u64,
}

/// Lock-isolated bounded frame mailbox (never contended by account/control/network locks).
///
/// Supports both latest-frame replacement (`capacity = 1` + `acquire_if_newer`, for lowest latency)
/// and bounded FIFO buffering (`capacity > 1` + `acquire_next_after`, for Vsync-aligned pacing).
#[derive(Default)]
pub struct VideoMailbox {
    state: Mutex<VideoMailboxState>,
}

impl VideoMailbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes `frame` into the mailbox capped at `max_frames.max(1)`.
    /// Returns `true` when an unconsumed frame (`frame_seq > last_acquired_seq`) was evicted.
    pub fn publish_with_capacity(&self, frame: VideoFrameSnapshot, max_frames: usize) -> bool {
        let cap = max_frames.max(1);
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut overwritten = false;
        while guard.queue.len() >= cap {
            if let Some(evicted) = guard.queue.pop_front()
                && evicted.frame_seq > guard.last_acquired_seq
            {
                overwritten = true;
            }
        }
        guard.queue.push_back(frame);
        overwritten
    }

    /// Publishes `frame` into the single-slot latest-frame mailbox.
    /// Returns `true` when an unconsumed frame (`frame_seq > last_acquired_seq`) was overwritten.
    pub fn publish(&self, frame: VideoFrameSnapshot) -> bool {
        self.publish_with_capacity(frame, 1)
    }

    pub fn clear(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.queue.clear();
        guard.last_acquired_seq = 0;
    }

    /// Acquires a refcounted clone only when `latest.frame_seq != last_seen_seq`.
    pub fn acquire_if_newer(&self, last_seen_seq: u64) -> Option<VideoFrameSnapshot> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let frame = guard.queue.back()?.clone();
        if frame.frame_seq == last_seen_seq {
            return None;
        }
        guard.queue.clear();
        guard.queue.push_back(frame.clone());
        guard.last_acquired_seq = frame.frame_seq;
        Some(frame)
    }

    /// Acquires the oldest queued frame whose `frame_seq > last_seen_seq` in FIFO order so bursts
    /// are drained smoothly across Vsync ticks without overwriting intermediate frames.
    pub fn acquire_next_after(&self, last_seen_seq: u64) -> Option<VideoFrameSnapshot> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        while guard.queue.len() > 1
            && guard
                .queue
                .front()
                .is_some_and(|f| f.frame_seq <= last_seen_seq)
        {
            guard.queue.pop_front();
        }
        let pos = guard
            .queue
            .iter()
            .position(|f| f.frame_seq > last_seen_seq)?;
        let frame = guard.queue[pos].clone();
        guard.last_acquired_seq = frame.frame_seq;
        // Remove consumed prefix when more queued frames remain so the next acquire pops the next
        // frame; keep the sole frame resident on steady state just like `acquire_if_newer`.
        if pos + 1 < guard.queue.len() {
            guard.queue.drain(..=pos);
        } else if pos > 0 {
            guard.queue.drain(..pos);
        }
        Some(frame)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct StaticPatchRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Clone)]
pub struct StaticOverlaySnapshot {
    pub session_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub stride_bytes: u32,
    pub bgra: Arc<Vec<u8>>,
    pub dirty_rects: Arc<Vec<StaticPatchRect>>,
}

/// Zero-idle-RAM static RGB overlay mailbox (`None` during motion = 0 bytes allocated).
#[derive(Default)]
pub struct StaticOverlayMailbox {
    active: Mutex<Option<StaticOverlaySnapshot>>,
}

impl StaticOverlayMailbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&self, overlay: StaticOverlaySnapshot) {
        *self.active.lock().unwrap_or_else(|p| p.into_inner()) = Some(overlay);
    }

    pub fn clear(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .is_some()
    }

    pub fn is_active(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    /// Returns `(active, changed, Option<StaticOverlaySnapshot>)`.
    pub fn acquire(
        &self,
        last_seen_generation: u64,
    ) -> (bool, bool, Option<StaticOverlaySnapshot>) {
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            None => (false, last_seen_generation != 0, None),
            Some(overlay) => {
                if overlay.generation == last_seen_generation {
                    (true, false, None)
                } else {
                    (true, true, Some(overlay.clone()))
                }
            }
        }
    }
}

/// Shared GPU context bound to the engine (Windows D3D11 device handoff for zero-copy MFT decode).
#[derive(Default)]
pub struct EngineGpuContext {
    #[cfg(target_os = "windows")]
    d3d11_device: Mutex<Option<windows::Win32::Graphics::Direct3D11::ID3D11Device>>,
}

impl EngineGpuContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores a caller-provided `ID3D11Device*` (COM `AddRef` on store, `Release` on replace/drop).
    ///
    /// # Safety
    /// On Windows, `raw_device` must be either null or a valid `ID3D11Device*` COM pointer.
    pub unsafe fn set_d3d11_device(&self, raw_device: *mut c_void) -> Result<()> {
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Graphics::Direct3D11::ID3D11Device;
            use windows_core::Interface;

            let mut guard = self.d3d11_device.lock().unwrap_or_else(|p| p.into_inner());
            if raw_device.is_null() {
                *guard = None;
                return Ok(());
            }
            let borrowed = unsafe { ID3D11Device::from_raw_borrowed(&raw_device) };
            let Some(dev) = borrowed else {
                bail!("Invalid null ID3D11Device pointer.");
            };
            *guard = Some(dev.clone());
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = raw_device;
            Ok(())
        }
    }

    /// Exports an `AddRef()`'d `ID3D11Device*` (or null if none is bound).
    pub fn get_d3d11_device_raw(&self) -> Result<*mut c_void> {
        #[cfg(target_os = "windows")]
        {
            use windows_core::Interface;
            let guard = self.d3d11_device.lock().unwrap_or_else(|p| p.into_inner());
            Ok(guard
                .as_ref()
                .map_or(std::ptr::null_mut(), |dev| dev.clone().into_raw()))
        }
        #[cfg(not(target_os = "windows"))]
        {
            bail!("D3D11 device binding is only supported on Windows.")
        }
    }

    /// Pure-Rust Windows API: binds or clears a caller-owned `ID3D11Device` without raw pointers.
    #[cfg(target_os = "windows")]
    pub fn set_d3d11_device_rust(
        &self,
        device: Option<windows::Win32::Graphics::Direct3D11::ID3D11Device>,
    ) {
        *self.d3d11_device.lock().unwrap_or_else(|p| p.into_inner()) = device;
    }

    /// Pure-Rust Windows API: returns a cloned (COM `AddRef`'d) `ID3D11Device` if bound.
    #[cfg(target_os = "windows")]
    pub fn d3d11_device(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        self.d3d11_device
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn clear(&self) {
        #[cfg(target_os = "windows")]
        {
            *self.d3d11_device.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
    }

    /// Returns the bound `ID3D11Device` or lazily creates a multithread-protected hardware
    /// `ID3D11Device` (`VIDEO_SUPPORT | BGRA_SUPPORT`) for Windows MFT/D3D11 hardware decoding.
    #[cfg(target_os = "windows")]
    pub fn ensure_d3d11_device(
        &self,
    ) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        use windows::Win32::Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D10::ID3D10Multithread,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
            },
        };
        use windows_core::Interface;

        let mut guard = self.d3d11_device.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(dev) = guard.as_ref() {
            return Ok(dev.clone());
        }
        let mut device: Option<ID3D11Device> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
        }
        let dev = device.ok_or_else(|| anyhow::anyhow!("D3D11CreateDevice returned null."))?;
        if let Ok(mt) = dev.cast::<ID3D10Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        *guard = Some(dev.clone());
        Ok(dev)
    }
}

impl VideoFrameSnapshot {
    /// Zero-copy conversion from a decoded hardware [`crate::platform::VideoFrame`] into a
    /// refcounted [`VideoFrameSnapshot`] ready for `VideoMailbox` / C-ABI handoff.
    pub fn from_platform_frame(
        session_id: u64,
        frame_seq: u64,
        frame_source: FrameSource,
        timestamp_us: u64,
        is_hdr: bool,
        frame: &crate::platform::VideoFrame,
    ) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            #[link(name = "CoreVideo", kind = "framework")]
            unsafe extern "C" {
                fn CVPixelBufferGetPixelFormatType(pixel_buffer: *const c_void) -> u32;
            }
            let raw_ptr = frame.surface.as_ptr().cast::<c_void>();
            let retained = unsafe { RetainedCvPixelBuffer::retain(raw_ptr)? };
            let fourcc = unsafe { CVPixelBufferGetPixelFormatType(raw_ptr.cast()) };
            let sdr_8bit = is_macos_sdr_8bit_fourcc(fourcc);
            let hdr = is_hdr && !sdr_8bit;
            Some(Self {
                session_id,
                frame_seq,
                width: frame.width,
                height: frame.height,
                frame_source,
                color_space: if hdr {
                    ColorSpace::Hdr10Bt2020Pq
                } else {
                    ColorSpace::SdrSrgbBt709
                },
                pixel_format: fourcc,
                is_hdr: hdr,
                is_sdr_8bit: sdr_8bit,
                timestamp_us,
                payload: VideoSurfacePayload::MacosCvPixelBuffer(retained),
            })
        }
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                frame.surface.GetDesc(&mut desc);
            }
            let dxgi_fmt = desc.Format.0 as u32;
            Some(Self {
                session_id,
                frame_seq,
                width: frame.width,
                height: frame.height,
                frame_source,
                color_space: if is_hdr {
                    ColorSpace::Hdr10Bt2020Pq
                } else {
                    ColorSpace::SdrSrgbBt709
                },
                pixel_format: dxgi_fmt,
                is_hdr,
                is_sdr_8bit: !is_hdr,
                timestamp_us,
                payload: VideoSurfacePayload::WindowsD3d11Texture {
                    texture: frame.surface.clone(),
                    shared_handle: None,
                },
            })
        }
        #[cfg(target_os = "linux")]
        {
            let stride = frame.width.saturating_mul(4);
            Some(Self {
                session_id,
                frame_seq,
                width: frame.width,
                height: frame.height,
                frame_source,
                color_space: ColorSpace::SdrSrgbBt709,
                pixel_format: 0,
                is_hdr: false,
                is_sdr_8bit: true,
                timestamp_us,
                payload: VideoSurfacePayload::CpuBgra8 {
                    data: Arc::clone(&frame.surface.0),
                    stride,
                },
            })
        }
    }
}
