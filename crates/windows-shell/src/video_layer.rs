//! Zero-copy D3D11 + DirectComposition Flip-Discard video presentation layer with a
//! dedicated `THREAD_PRIORITY_HIGHEST` present thread.
//!
//! # Zero-Drop Drag Invariant (#495 & #500)
//! - Win32 window drag/resize (`WM_NCLBUTTONDOWN(HTCAPTION)` -> `WM_ENTERSIZEMOVE`) runs a
//!   modal OS loop on the UI thread.
//! - `VideoLayer` enables `ID3D10Multithread::SetMultithreadProtected(TRUE)` on the shared
//!   `ID3D11Device` and runs a dedicated `VideoPresentThread` sleeping on a Win32 OS Event
//!   (`0%` idle CPU).
//! - When `desktop-engine`'s `video_wake` callback fires, `signal_new_frame()` calls
//!   `SetEvent(wake_event)` directly (zero heap allocations, zero UI message-pump coupling),
//!   waking `VideoPresentThread` to acquire the latest `ID3D11Texture2D`, blit (`CopyResource` /
//!   `CopySubresourceRegion` / `VideoProcessorBlt`), and `IDXGISwapChain1::Present(0, 0)` at
//!   full 120/144/360 Hz — completely unaffected by `WM_ENTERSIZEMOVE` or Direct2D UI layout.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, RECT, TRUE},
        Graphics::{
            Direct3D10::ID3D10Multithread,
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
                D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
                D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
                D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
                D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
                ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
                ID3D11VideoProcessorEnumerator,
            },
            DirectComposition::{
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR, IDCompositionDevice,
                IDCompositionVisual,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_SAMPLE_DESC,
                },
                DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
                DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain1, IDXGISwapChain3,
            },
        },
        System::Threading::{
            CreateEventW, GetCurrentThread, INFINITE, SetEvent, SetThreadPriority,
            THREAD_PRIORITY_HIGHEST, WaitForSingleObject,
        },
    },
    core::Interface,
};

use crate::{
    engine_bridge::{EngineBridge, FrameSource},
    video_math::{TransferPath, ViewportPx, aspect_fit_rect, select_transfer_path},
};

const SWAPCHAIN_BUFFER_COUNT: u32 = 3;

pub type CoherenceBroadcastFn = Arc<dyn Fn(&ID3D11Texture2D, u32, u32) + Send + Sync>;

struct RawEventHandle(usize);

impl RawEventHandle {
    fn as_handle(&self) -> HANDLE {
        HANDLE(self.0 as *mut std::ffi::c_void)
    }
}

impl Drop for RawEventHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                let _ = CloseHandle(self.as_handle());
            }
            self.0 = 0;
        }
    }
}

struct VideoSwapchainState {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: Option<ID3D11VideoDevice>,
    video_context: Option<ID3D11VideoContext>,
    dxgi_factory: IDXGIFactory2,
    dcomp_device: IDCompositionDevice,
    dcomp_lock: Arc<Mutex<()>>,
    video_visual: IDCompositionVisual,

    swapchain: Option<IDXGISwapChain1>,
    swapchain_w: u32,
    swapchain_h: u32,
    swapchain_hdr: bool,

    vp_enum: Option<ID3D11VideoProcessorEnumerator>,
    vp: Option<ID3D11VideoProcessor>,
    vp_dims: (u32, u32, u32, u32),

    cpu_upload_tex: Option<ID3D11Texture2D>,
    cpu_upload_dims: (u32, u32),

    viewport: ViewportPx,
    visible: bool,
}

// SAFETY: `ID3D10Multithread::SetMultithreadProtected(TRUE)` is enabled on `device`,
// and all swapchain/visual mutations are serialized under `Mutex<VideoSwapchainState>`.
unsafe impl Send for VideoSwapchainState {}

impl VideoSwapchainState {
    fn ensure_swapchain(&mut self, width: u32, height: u32, is_hdr: bool) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let fmt = if is_hdr {
            DXGI_FORMAT_R10G10B10A2_UNORM
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };

        if self.swapchain.is_some()
            && self.swapchain_w == width
            && self.swapchain_h == height
            && self.swapchain_hdr == is_hdr
        {
            return true;
        }

        if let Some(sc) = &self.swapchain
            && self.swapchain_hdr == is_hdr
        {
            let resized = unsafe {
                sc.ResizeBuffers(
                    SWAPCHAIN_BUFFER_COUNT,
                    width,
                    height,
                    fmt,
                    Default::default(),
                )
            };
            if resized.is_ok() {
                self.swapchain_w = width;
                self.swapchain_h = height;
                return true;
            }
        }
        self.swapchain = None;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: fmt,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: SWAPCHAIN_BUFFER_COUNT,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };

        let Ok(sc) = (unsafe {
            self.dxgi_factory
                .CreateSwapChainForComposition(&self.device, &desc, None)
        }) else {
            return false;
        };

        if let Ok(sc3) = sc.cast::<IDXGISwapChain3>() {
            let cs = if is_hdr {
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
            unsafe {
                let _ = sc3.SetColorSpace1(cs);
            }
        }

        self.swapchain = Some(sc);
        self.swapchain_w = width;
        self.swapchain_h = height;
        self.swapchain_hdr = is_hdr;

        if self.visible
            && let Some(sc) = &self.swapchain
        {
            let _dc = self.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                let _ = self.video_visual.SetContent(sc);
                let _ = self
                    .video_visual
                    .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR);
                let _ = self.dcomp_device.Commit();
            }
        }
        true
    }

    fn ensure_video_processor(&mut self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> bool {
        let Some(vdev) = &self.video_device else {
            return false;
        };
        if self.video_context.is_none() {
            return false;
        }
        if self.vp.is_some()
            && self.vp_enum.is_some()
            && self.vp_dims == (src_w, src_h, dst_w, dst_h)
        {
            return true;
        }
        self.vp = None;
        self.vp_enum = None;

        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputWidth: src_w,
            InputHeight: src_h,
            OutputWidth: dst_w,
            OutputHeight: dst_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            ..Default::default()
        };
        let Ok(enumerator) = (unsafe { vdev.CreateVideoProcessorEnumerator(&desc) }) else {
            return false;
        };
        let Ok(processor) = (unsafe { vdev.CreateVideoProcessor(&enumerator, 0) }) else {
            return false;
        };
        self.vp_enum = Some(enumerator);
        self.vp = Some(processor);
        self.vp_dims = (src_w, src_h, dst_w, dst_h);
        true
    }

    fn present_texture(
        &mut self,
        src_tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        is_hdr: bool,
    ) -> bool {
        if !self.visible || self.viewport.width == 0 || self.viewport.height == 0 {
            return false;
        }
        if !self.ensure_swapchain(self.viewport.width, self.viewport.height, is_hdr) {
            return false;
        }
        let Some(sc) = self.swapchain.clone() else {
            return false;
        };
        let Ok(backbuffer) = (unsafe { sc.GetBuffer::<ID3D11Texture2D>(0) }) else {
            return false;
        };

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        let mut dst_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            src_tex.GetDesc(&mut src_desc);
            backbuffer.GetDesc(&mut dst_desc);
        }

        let Some(fitted) = aspect_fit_rect(src_w, src_h, self.viewport.width, self.viewport.height)
        else {
            return false;
        };

        let path = select_transfer_path(
            src_desc.Width,
            src_desc.Height,
            src_w,
            src_h,
            self.viewport.width,
            self.viewport.height,
            fitted,
            src_desc.Format == dst_desc.Format,
            src_desc.SampleDesc.Count == 1,
        );

        match path {
            TransferPath::CopyResource => unsafe {
                self.context.CopyResource(&backbuffer, src_tex);
            },
            TransferPath::CopySubresourceRegion => {
                let src_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: src_w,
                    bottom: src_h,
                    back: 1,
                };
                unsafe {
                    self.context.CopySubresourceRegion(
                        &backbuffer,
                        0,
                        0,
                        0,
                        0,
                        src_tex,
                        0,
                        Some(&src_box),
                    );
                }
            }
            TransferPath::VideoProcessorBlt => {
                if !self.ensure_video_processor(
                    src_w,
                    src_h,
                    self.viewport.width,
                    self.viewport.height,
                ) {
                    return false;
                }
                let (Some(vdev), Some(vctx), Some(vpenum), Some(vp)) = (
                    &self.video_device,
                    &self.video_context,
                    &self.vp_enum,
                    &self.vp,
                ) else {
                    return false;
                };
                let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0::default(),
                };
                let mut iv = None;
                if unsafe {
                    vdev.CreateVideoProcessorInputView(src_tex, vpenum, &iv_desc, Some(&mut iv))
                }
                .is_err()
                {
                    return false;
                }
                let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut ov = None;
                if unsafe {
                    vdev.CreateVideoProcessorOutputView(
                        &backbuffer,
                        vpenum,
                        &ov_desc,
                        Some(&mut ov),
                    )
                }
                .is_err()
                {
                    return false;
                }
                let bg = D3D11_VIDEO_COLOR {
                    Anonymous: D3D11_VIDEO_COLOR_0 {
                        RGBA: D3D11_VIDEO_COLOR_RGBA {
                            R: 9.0 / 255.0,
                            G: 9.0 / 255.0,
                            B: 11.0 / 255.0,
                            A: 1.0,
                        },
                    },
                };
                let src_rc = RECT {
                    left: 0,
                    top: 0,
                    right: src_w as i32,
                    bottom: src_h as i32,
                };
                let dst_rc = RECT {
                    left: fitted.x as i32,
                    top: fitted.y as i32,
                    right: (fitted.x + fitted.width) as i32,
                    bottom: (fitted.y + fitted.height) as i32,
                };
                let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: TRUE,
                    pInputSurface: std::mem::ManuallyDrop::new(iv),
                    ..Default::default()
                };
                let res = unsafe {
                    vctx.VideoProcessorSetOutputBackgroundColor(vp, false, &bg);
                    vctx.VideoProcessorSetOutputAlphaFillMode(
                        vp,
                        D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
                        0,
                    );
                    vctx.VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&src_rc));
                    vctx.VideoProcessorSetStreamDestRect(vp, 0, true, Some(&dst_rc));
                    vctx.VideoProcessorBlt(
                        vp,
                        ov.as_ref().unwrap(),
                        0,
                        std::slice::from_ref(&stream),
                    )
                };
                // Explicitly drop ManuallyDrop<Option<ID3D11VideoProcessorInputView>> so COM refcount releases immediately.
                let _ = std::mem::ManuallyDrop::into_inner(stream.pInputSurface);
                if res.is_err() {
                    return false;
                }
            }
        }

        unsafe { sc.Present(0, Default::default()).is_ok() }
    }

    fn present_cpu_bgra(
        &mut self,
        data: &[u8],
        stride: u32,
        width: u32,
        height: u32,
    ) -> Option<ID3D11Texture2D> {
        if width == 0 || height == 0 || data.is_empty() {
            return None;
        }
        if self.cpu_upload_tex.is_none() || self.cpu_upload_dims != (width, height) {
            let td = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                ..Default::default()
            };
            let mut tex = None;
            unsafe {
                self.device
                    .CreateTexture2D(&td, None, Some(&mut tex))
                    .ok()?;
            }
            self.cpu_upload_tex = tex;
            self.cpu_upload_dims = (width, height);
        }
        let tex = self.cpu_upload_tex.clone()?;
        unsafe {
            self.context
                .UpdateSubresource(&tex, 0, None, data.as_ptr().cast(), stride, 0);
        }
        if self.present_texture(&tex, width, height, false) {
            Some(tex)
        } else {
            None
        }
    }
}

pub struct VideoLayer {
    inner: Arc<Mutex<VideoSwapchainState>>,
    wake_event: Arc<RawEventHandle>,
    stop_flag: Arc<AtomicBool>,
    active_session_id: Arc<AtomicU64>,
    rewind_mode: Arc<AtomicBool>,
    visible_flag: Arc<AtomicBool>,
    present_thread: Option<JoinHandle<()>>,
}

impl VideoLayer {
    pub fn new(
        device: ID3D11Device,
        dxgi_factory: IDXGIFactory2,
        dcomp_device: IDCompositionDevice,
        dcomp_lock: Arc<Mutex<()>>,
        video_visual: IDCompositionVisual,
    ) -> windows::core::Result<Self> {
        // Enable D3D11 multithread protection so `VideoPresentThread` blits & presents
        // concurrently with UI-thread Direct2D rendering without stalling during WM_ENTERSIZEMOVE.
        if let Ok(mt) = device.cast::<ID3D10Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let context = unsafe { device.GetImmediateContext()? };
        let video_device = device.cast::<ID3D11VideoDevice>().ok();
        let video_context = context.cast::<ID3D11VideoContext>().ok();
        let event = unsafe { CreateEventW(None, false, false, None)? };

        Ok(Self {
            inner: Arc::new(Mutex::new(VideoSwapchainState {
                device,
                context,
                video_device,
                video_context,
                dxgi_factory,
                dcomp_device,
                dcomp_lock,
                video_visual,
                swapchain: None,
                swapchain_w: 0,
                swapchain_h: 0,
                swapchain_hdr: false,
                vp_enum: None,
                vp: None,
                vp_dims: (0, 0, 0, 0),
                cpu_upload_tex: None,
                cpu_upload_dims: (0, 0),
                viewport: ViewportPx::default(),
                visible: false,
            })),
            wake_event: Arc::new(RawEventHandle(event.0 as usize)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            active_session_id: Arc::new(AtomicU64::new(0)),
            rewind_mode: Arc::new(AtomicBool::new(false)),
            visible_flag: Arc::new(AtomicBool::new(false)),
            present_thread: None,
        })
    }

    pub fn wake_signal(&self) -> Arc<dyn Fn() + Send + Sync> {
        let ev = Arc::clone(&self.wake_event);
        Arc::new(move || unsafe {
            let _ = SetEvent(ev.as_handle());
        })
    }

    pub fn start_present_thread(
        &mut self,
        bridge: Arc<dyn EngineBridge>,
        coherence_broadcast: CoherenceBroadcastFn,
    ) {
        self.stop_present_thread();
        self.stop_flag.store(false, Ordering::Release);

        let inner = Arc::clone(&self.inner);
        let wake_event = Arc::clone(&self.wake_event);
        let stop_flag = Arc::clone(&self.stop_flag);
        let active_session_id = Arc::clone(&self.active_session_id);
        let rewind_mode = Arc::clone(&self.rewind_mode);
        let visible_flag = Arc::clone(&self.visible_flag);

        self.present_thread = Some(
            thread::Builder::new()
                .name("remoters-video-present".to_owned())
                .spawn(move || {
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                    }
                    let mut last_live_seq = 0u64;
                    let mut last_rewind_seq = 0u64;
                    let mut last_sid = 0u64;
                    let mut last_rewind = false;

                    while !stop_flag.load(Ordering::Acquire) {
                        unsafe {
                            let _ = WaitForSingleObject(wake_event.as_handle(), INFINITE);
                        }
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        if !bridge.is_live_engine() || !visible_flag.load(Ordering::Acquire) {
                            continue;
                        }
                        let sid = active_session_id.load(Ordering::Acquire);
                        if sid == 0 {
                            continue;
                        }
                        if sid != last_sid {
                            last_sid = sid;
                            last_live_seq = 0;
                            last_rewind_seq = 0;
                        }
                        let is_rewind = rewind_mode.load(Ordering::Acquire);
                        if is_rewind != last_rewind {
                            last_rewind = is_rewind;
                            if is_rewind {
                                last_rewind_seq = 0;
                            } else {
                                last_live_seq = 0;
                            }
                        }
                        let source = if is_rewind {
                            FrameSource::Rewind
                        } else {
                            FrameSource::Live
                        };
                        let last_seq = match source {
                            FrameSource::Live => last_live_seq,
                            FrameSource::Rewind => last_rewind_seq,
                        };
                        let Some(frame) = bridge.acquire_video_frame(sid, last_seq, source) else {
                            continue;
                        };
                        match source {
                            FrameSource::Live => last_live_seq = frame.frame_seq,
                            FrameSource::Rewind => last_rewind_seq = frame.frame_seq,
                        }

                        let presented_tex = {
                            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(tex) = &frame.d3d11_texture {
                                guard.present_texture(tex, frame.width, frame.height, frame.is_hdr);
                                Some(tex.clone())
                            } else if let Some((bgra, stride)) = &frame.cpu_bgra {
                                guard.present_cpu_bgra(bgra, *stride, frame.width, frame.height)
                            } else {
                                None
                            }
                        };

                        if let Some(tex) = presented_tex {
                            coherence_broadcast(&tex, frame.width, frame.height);
                        }
                    }
                })
                .expect("spawn VideoPresentThread"),
        );
    }

    pub fn stop_present_thread(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(self.wake_event.as_handle());
        }
        if let Some(handle) = self.present_thread.take() {
            let _ = handle.join();
        }
    }

    pub fn set_viewport_px(&self, vp: ViewportPx) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.viewport = vp;
        let _dc = guard.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let _ = guard.video_visual.SetOffsetX2(vp.x as f32);
            let _ = guard.video_visual.SetOffsetY2(vp.y as f32);
            let _ = guard.dcomp_device.Commit();
        }
    }

    pub fn set_active_session(&self, session_id: u64, rewind_mode: bool, visible: bool) {
        self.active_session_id.store(session_id, Ordering::Release);
        self.rewind_mode.store(rewind_mode, Ordering::Release);
        self.visible_flag.store(visible, Ordering::Release);

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.visible = visible;
        {
            let _dc = guard.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                if !visible {
                    let _ = guard.video_visual.SetContent(None);
                } else if let Some(sc) = &guard.swapchain {
                    let _ = guard.video_visual.SetContent(sc);
                }
                let _ = guard.dcomp_device.Commit();
            }
        }
        if visible {
            unsafe {
                let _ = SetEvent(self.wake_event.as_handle());
            }
        }
    }

    /// Synthesizes a smooth studio wallpaper directly onto the opaque DirectComposition
    /// Flip-Discard video swapchain at exact viewport resolution (1:1 `CopyResource`),
    /// proving bottom `video_visual` + premultiplied top `ui_visual` layering in `--ui-fixture`.
    pub fn present_synthetic_fixture(&self, width: u32, height: u32, dark_theme: bool) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let tex_w = width.min(3840);
        let tex_h = height.min(2160);
        let mut pixels = vec![0u8; (tex_w as usize) * (tex_h as usize) * 4];

        for y in 0..tex_h {
            let fy = y as f32 / tex_h as f32;
            for x in 0..tex_w {
                let fx = x as f32 / tex_w as f32;
                let (r, g, b) = if dark_theme {
                    let dx = fx - 0.68;
                    let dy = fy - 0.34;
                    let glow = (1.0 - (dx * dx * 2.8 + dy * dy * 3.5)).max(0.0);
                    (
                        12.0 + 16.0 * fx + 24.0 * glow,
                        15.0 + 18.0 * fy + 44.0 * glow,
                        24.0 + 28.0 * (1.0 - fy) + 86.0 * glow,
                    )
                } else {
                    let dx = fx - 0.32;
                    let dy = fy - 0.28;
                    let glow = (1.0 - (dx * dx * 2.4 + dy * dy * 3.0)).max(0.0);
                    (
                        218.0 + 22.0 * (1.0 - fy) + 12.0 * glow,
                        226.0 + 18.0 * (1.0 - fx) + 14.0 * glow,
                        242.0 + 10.0 * glow,
                    )
                };
                let idx = ((y as usize) * (tex_w as usize) + (x as usize)) * 4;
                pixels[idx] = b.clamp(0.0, 255.0) as u8;
                pixels[idx + 1] = g.clamp(0.0, 255.0) as u8;
                pixels[idx + 2] = r.clamp(0.0, 255.0) as u8;
                pixels[idx + 3] = 255;
            }
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .present_cpu_bgra(&pixels, tex_w * 4, tex_w, tex_h)
            .is_some()
    }
}

impl Drop for VideoLayer {
    fn drop(&mut self) {
        self.stop_present_thread();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            {
                let _dc = guard.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    let _ = guard.video_visual.SetContent(None);
                    let _ = guard.dcomp_device.Commit();
                }
            }
            guard.swapchain = None;
            guard.vp = None;
            guard.vp_enum = None;
            guard.cpu_upload_tex = None;
        }
        // `RawEventHandle::drop` closes the Win32 OS Event only after the final `Arc` clone drops.
    }
}
