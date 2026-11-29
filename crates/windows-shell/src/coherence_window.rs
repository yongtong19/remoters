//! Native borderless Coherence projected `HWND` windows (`WS_POPUP | WS_THICKFRAME`).
//!
//! - Uses Windows 11 rounded corners (`DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`),
//!   native `WM_NCHITTEST` drag/resize, and a dedicated DirectComposition Flip-Discard
//!   swapchain updated directly from `VideoPresentThread` (zero drops while dragging).
//! - Handles BOTH matching `DXGI_FORMAT_B8G8R8A8_UNORM` frames (fast `CopySubresourceRegion`)
//!   AND YUV/HDR frames (`NV12` / `P010` / `R10G10B10A2` via `ID3D11VideoContext::VideoProcessorBlt`
//!   crop blit) per #505.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, Once},
};

use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, TRUE, WPARAM},
        Graphics::{
            Direct3D11::{
                D3D11_BOX, D3D11_TEXTURE2D_DESC, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
                D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
                D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
                D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
                ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
                ID3D11VideoProcessorEnumerator,
            },
            DirectComposition::{IDCompositionDevice, IDCompositionTarget, IDCompositionVisual},
            Dwm::{
                DWM_WINDOW_CORNER_PREFERENCE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
            },
            Dxgi::{
                Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
                DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain1,
            },
        },
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
                DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, GetWindowRect,
                HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP,
                HTTOPLEFT, HTTOPRIGHT, IDC_ARROW, LoadCursorW, RegisterClassExW, SW_HIDE,
                SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
                ShowWindow, WM_CLOSE, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
                WM_NCCALCSIZE, WM_NCCREATE, WM_NCHITTEST, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE,
                WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
                WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_THICKFRAME, WS_VISIBLE,
            },
        },
    },
    core::{BOOL, Interface, PCWSTR, w},
};

use crate::{
    app_state::CoherenceWindowItem,
    engine_bridge::{EngineBridge, MouseButton},
    video_math::{compute_coherence_crop_src, dip_to_px, map_coherence_local_to_host_normalized},
};

const RESIZE_BORDER_DIP: f32 = 6.0;
const DRAG_CAPTION_DIP: f32 = 28.0;

static REGISTER_CLASS: Once = Once::new();

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn signed_lo_word(lp: LPARAM) -> i32 {
    (lp.0 as u16) as i16 as i32
}

fn signed_hi_word(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) as u16) as i16 as i32
}

struct CoherenceInner {
    desc: CoherenceWindowItem,
    host_screen_w: u32,
    host_screen_h: u32,
    client_w: u32,
    client_h: u32,
    dpi: u32,
    dcomp_target: Option<IDCompositionTarget>,
    visual: Option<IDCompositionVisual>,
    swapchain: Option<IDXGISwapChain1>,
    sc_dims: (u32, u32),
    vp_enum: Option<ID3D11VideoProcessorEnumerator>,
    vp: Option<ID3D11VideoProcessor>,
    vp_dims: (u32, u32, u32, u32),
}

// SAFETY: Synchronized via `Mutex<CoherenceInner>` + `dcomp_lock` + D3D11 multithread protection.
unsafe impl Send for CoherenceInner {}

pub struct CoherenceWindow {
    session_id: u64,
    hwnd: HWND,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: Option<ID3D11VideoDevice>,
    video_context: Option<ID3D11VideoContext>,
    dxgi_factory: IDXGIFactory2,
    dcomp_device: IDCompositionDevice,
    dcomp_lock: Arc<Mutex<()>>,
    bridge: Arc<dyn EngineBridge>,
    inner: Mutex<CoherenceInner>,
}

// SAFETY: `HWND` creation/destruction runs on the UI thread; `present_cropped_frame` only
// accesses D3D11/DComp COM interfaces serialized under `inner` + `dcomp_lock`.
unsafe impl Send for CoherenceWindow {}
unsafe impl Sync for CoherenceWindow {}

impl CoherenceWindow {
    #[allow(clippy::too_many_arguments)]
    fn create(
        hinstance: HINSTANCE,
        session_id: u64,
        desc: CoherenceWindowItem,
        host_screen_w: u32,
        host_screen_h: u32,
        dark_mode: bool,
        device: ID3D11Device,
        dxgi_factory: IDXGIFactory2,
        dcomp_device: IDCompositionDevice,
        dcomp_lock: Arc<Mutex<()>>,
        bridge: Arc<dyn EngineBridge>,
    ) -> Option<Box<Self>> {
        REGISTER_CLASS.call_once(|| unsafe {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("RemotersCoherenceProjectedWnd"),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
        });

        let context = unsafe { device.GetImmediateContext().ok()? };
        let video_device = device.cast::<ID3D11VideoDevice>().ok();
        let video_context = context.cast::<ID3D11VideoContext>().ok();

        let title_w = to_wide_null(&desc.title);
        let style = if desc.is_popup {
            WS_POPUP | WS_VISIBLE
        } else {
            WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_VISIBLE
        };
        let ex_style = WS_EX_NOREDIRECTIONBITMAP
            | if desc.is_popup {
                WS_EX_TOOLWINDOW
            } else {
                WS_EX_APPWINDOW
            };

        let w = (desc.bounds.width as i32).max(240);
        let h = (desc.bounds.height as i32).max(160);
        let x = desc.bounds.x.max(40);
        let y = desc.bounds.y.max(40);

        let mut win = Box::new(Self {
            session_id,
            hwnd: HWND::default(),
            device,
            context,
            video_device,
            video_context,
            dxgi_factory,
            dcomp_device,
            dcomp_lock,
            bridge,
            inner: Mutex::new(CoherenceInner {
                desc,
                host_screen_w,
                host_screen_h,
                client_w: w as u32,
                client_h: h as u32,
                dpi: 96,
                dcomp_target: None,
                visual: None,
                swapchain: None,
                sc_dims: (0, 0),
                vp_enum: None,
                vp: None,
                vp_dims: (0, 0, 0, 0),
            }),
        });

        let raw_ptr: *mut Self = &mut *win;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                w!("RemotersCoherenceProjectedWnd"),
                PCWSTR(title_w.as_ptr()),
                style,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hinstance),
                Some(raw_ptr.cast()),
            )
            .ok()?
        };
        win.hwnd = hwnd;

        unsafe {
            let dpi = GetDpiForWindow(hwnd);
            let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);

            let mut guard = win.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.dpi = if dpi == 0 { 96 } else { dpi };
            guard.client_w = (rc.right - rc.left).max(1) as u32;
            guard.client_h = (rc.bottom - rc.top).max(1) as u32;

            let _dc = win.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(target) = win.dcomp_device.CreateTargetForHwnd(hwnd, true)
                && let Ok(visual) = win.dcomp_device.CreateVisual()
            {
                let _ = target.SetRoot(&visual);
                let _ = win.dcomp_device.Commit();
                guard.dcomp_target = Some(target);
                guard.visual = Some(visual);
            }
        }
        win.set_dark_mode(dark_mode);
        Some(win)
    }

    fn set_dark_mode(&self, dark_mode: bool) {
        if self.hwnd.0.is_null() {
            return;
        }
        let dark = BOOL(i32::from(dark_mode));
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const BOOL).cast(),
                std::mem::size_of::<BOOL>() as u32,
            );
        }
    }

    fn update_descriptor(&self, desc: CoherenceWindowItem, host_screen_w: u32, host_screen_h: u32) {
        let title_w = to_wide_null(&desc.title);
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.desc = desc;
            guard.host_screen_w = host_screen_w;
            guard.host_screen_h = host_screen_h;
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetWindowTextW(self.hwnd, PCWSTR(title_w.as_ptr()));
            }
        }
    }

    fn ensure_swapchain_locked(&self, inner: &mut CoherenceInner, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 || inner.visual.is_none() {
            return false;
        }
        if inner.swapchain.is_some() && inner.sc_dims == (width, height) {
            return true;
        }
        if let Some(sc) = &inner.swapchain {
            if unsafe {
                sc.ResizeBuffers(
                    3,
                    width,
                    height,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    Default::default(),
                )
            }
            .is_ok()
            {
                inner.sc_dims = (width, height);
                return true;
            }
        }
        inner.swapchain = None;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let Ok(sc) = (unsafe {
            self.dxgi_factory
                .CreateSwapChainForComposition(&self.device, &desc, None)
        }) else {
            return false;
        };
        if let Some(visual) = &inner.visual {
            let _dc = self.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                let _ = visual.SetContent(&sc);
                let _ = self.dcomp_device.Commit();
            }
        }
        inner.swapchain = Some(sc);
        inner.sc_dims = (width, height);
        true
    }

    /// Thread-safe crop presentation called from `VideoPresentThread`.
    /// Uses `CopySubresourceRegion` for matching `BGRA8` and falls back to `VideoProcessorBlt`
    /// for `NV12`/`P010`/`R10G10B10A2` YUV/HDR frames (#505).
    pub fn present_cropped_frame(&self, full_frame: &ID3D11Texture2D, frame_w: u32, frame_h: u32) {
        if frame_w == 0 || frame_h == 0 {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(crop) = compute_coherence_crop_src(
            inner.desc.bounds,
            inner.host_screen_w,
            inner.host_screen_h,
            frame_w,
            frame_h,
        ) else {
            return;
        };
        let crop_w = crop.right - crop.left;
        let crop_h = crop.bottom - crop.top;
        if crop_w == 0 || crop_h == 0 || !self.ensure_swapchain_locked(&mut inner, crop_w, crop_h) {
            return;
        }
        let Some(sc) = inner.swapchain.clone() else {
            return;
        };
        let Ok(backbuffer) = (unsafe { sc.GetBuffer::<ID3D11Texture2D>(0) }) else {
            return;
        };

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { full_frame.GetDesc(&mut src_desc) };

        if src_desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM && src_desc.SampleDesc.Count == 1 {
            let src_box = D3D11_BOX {
                left: crop.left,
                top: crop.top,
                front: 0,
                right: crop.right,
                bottom: crop.bottom,
                back: 1,
            };
            unsafe {
                self.context.CopySubresourceRegion(
                    &backbuffer,
                    0,
                    0,
                    0,
                    0,
                    full_frame,
                    0,
                    Some(&src_box),
                );
                let _ = sc.Present(0, Default::default());
            }
            return;
        }

        // YUV / HDR fallback via ID3D11VideoContext::VideoProcessorBlt with crop source rect.
        let (Some(vdev), Some(vctx)) = (&self.video_device, &self.video_context) else {
            return;
        };
        if inner.vp.is_none() || inner.vp_dims != (frame_w, frame_h, crop_w, crop_h) {
            inner.vp = None;
            inner.vp_enum = None;
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: frame_w,
                InputHeight: frame_h,
                OutputWidth: crop_w,
                OutputHeight: crop_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                ..Default::default()
            };
            if let Ok(en) = unsafe { vdev.CreateVideoProcessorEnumerator(&desc) }
                && let Ok(vp) = unsafe { vdev.CreateVideoProcessor(&en, 0) }
            {
                inner.vp_enum = Some(en);
                inner.vp = Some(vp);
                inner.vp_dims = (frame_w, frame_h, crop_w, crop_h);
            } else {
                return;
            }
        }
        let (Some(vpenum), Some(vp)) = (&inner.vp_enum, &inner.vp) else {
            return;
        };
        let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0::default(),
        };
        let mut iv = None;
        if unsafe {
            vdev.CreateVideoProcessorInputView(full_frame, vpenum, &iv_desc, Some(&mut iv))
        }
        .is_err()
        {
            return;
        }
        let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut ov = None;
        if unsafe {
            vdev.CreateVideoProcessorOutputView(&backbuffer, vpenum, &ov_desc, Some(&mut ov))
        }
        .is_err()
        {
            return;
        }
        let src_rc = RECT {
            left: crop.left as i32,
            top: crop.top as i32,
            right: crop.right as i32,
            bottom: crop.bottom as i32,
        };
        let dst_rc = RECT {
            left: 0,
            top: 0,
            right: crop_w as i32,
            bottom: crop_h as i32,
        };
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: TRUE,
            pInputSurface: std::mem::ManuallyDrop::new(iv),
            ..Default::default()
        };
        let blt_ok = unsafe {
            vctx.VideoProcessorSetOutputAlphaFillMode(
                vp,
                D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
                0,
            );
            vctx.VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&src_rc));
            vctx.VideoProcessorSetStreamDestRect(vp, 0, true, Some(&dst_rc));
            vctx.VideoProcessorBlt(vp, ov.as_ref().unwrap(), 0, std::slice::from_ref(&stream))
                .is_ok()
        };
        // Explicitly drop ManuallyDrop<Option<ID3D11VideoProcessorInputView>> so COM/VRAM never leaks.
        let _ = std::mem::ManuallyDrop::into_inner(stream.pInputSurface);
        if blt_ok {
            unsafe {
                let _ = sc.Present(0, Default::default());
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
            return LRESULT(1);
        }
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Self;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let this = unsafe { &*ptr };
        this.handle_message(hwnd, msg, wparam, lparam)
    }

    fn handle_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_NCCALCSIZE => LRESULT(0),
            WM_NCHITTEST => {
                let pt = POINT {
                    x: signed_lo_word(lparam),
                    y: signed_hi_word(lparam),
                };
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rc);
                }
                let (dpi, is_popup) = {
                    let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    (g.dpi, g.desc.is_popup)
                };
                if !is_popup {
                    let border = dip_to_px(RESIZE_BORDER_DIP, dpi);
                    let caption = dip_to_px(DRAG_CAPTION_DIP, dpi);
                    let left = pt.x < rc.left + border;
                    let right = pt.x >= rc.right - border;
                    let top = pt.y < rc.top + border;
                    let bottom = pt.y >= rc.bottom - border;
                    if top && left {
                        return LRESULT(HTTOPLEFT as isize);
                    }
                    if top && right {
                        return LRESULT(HTTOPRIGHT as isize);
                    }
                    if bottom && left {
                        return LRESULT(HTBOTTOMLEFT as isize);
                    }
                    if bottom && right {
                        return LRESULT(HTBOTTOMRIGHT as isize);
                    }
                    if left {
                        return LRESULT(HTLEFT as isize);
                    }
                    if right {
                        return LRESULT(HTRIGHT as isize);
                    }
                    if top {
                        return LRESULT(HTTOP as isize);
                    }
                    if bottom {
                        return LRESULT(HTBOTTOM as isize);
                    }
                    if pt.y < rc.top + caption {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_DPICHANGED => {
                let dpi = ((wparam.0 >> 16) & 0xFFFF) as u32;
                {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.dpi = if dpi == 0 { 96 } else { dpi };
                }
                let suggested = lparam.0 as *const RECT;
                if !suggested.is_null() {
                    let r = unsafe { *suggested };
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                LRESULT(0)
            }
            WM_SIZE => {
                let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                g.client_w = ((lparam.0 & 0xFFFF) as u32).max(1);
                g.client_h = (((lparam.0 >> 16) & 0xFFFF) as u32).max(1);
                LRESULT(0)
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
                if self.bridge.is_live_engine() {
                    let lx = signed_lo_word(lparam) as f32;
                    let ly = signed_hi_word(lparam) as f32;
                    let (bounds, sw, sh, cw, ch) = {
                        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        (
                            g.desc.bounds,
                            g.host_screen_w,
                            g.host_screen_h,
                            g.client_w as f32,
                            g.client_h as f32,
                        )
                    };
                    if let Some(norm) =
                        map_coherence_local_to_host_normalized(bounds, sw, sh, lx, ly, cw, ch, true)
                    {
                        let hx = (norm.x * 65535.0) as u16;
                        let hy = (norm.y * 65535.0) as u16;
                        match msg {
                            WM_MOUSEMOVE => self.bridge.send_pointer_move(self.session_id, hx, hy),
                            WM_LBUTTONDOWN | WM_LBUTTONUP => self.bridge.send_pointer_button(
                                self.session_id,
                                hx,
                                hy,
                                MouseButton::Left,
                                msg == WM_LBUTTONDOWN,
                            ),
                            _ => self.bridge.send_pointer_button(
                                self.session_id,
                                hx,
                                hy,
                                MouseButton::Right,
                                msg == WM_RBUTTONDOWN,
                            ),
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let wid = self
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .desc
                    .window_id;
                if self.bridge.is_live_engine() {
                    self.bridge.coherence_close_window(self.session_id, wid);
                }
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

impl Drop for CoherenceWindow {
    fn drop(&mut self) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(v) = &g.visual {
                let _dc = self.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    let _ = v.SetContent(None);
                    let _ = self.dcomp_device.Commit();
                }
            }
            g.swapchain = None;
            g.visual = None;
            g.dcomp_target = None;
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

pub struct CoherenceWindowManager {
    hinstance: HINSTANCE,
    device: ID3D11Device,
    dxgi_factory: IDXGIFactory2,
    dcomp_device: IDCompositionDevice,
    dcomp_lock: Arc<Mutex<()>>,
    bridge: Arc<dyn EngineBridge>,
    windows: Mutex<HashMap<u64, Box<CoherenceWindow>>>,
}

// SAFETY: Managed across UI thread (`sync_windows`/`close_all`) and `VideoPresentThread` (`present_frame_to_all`)
// via `Mutex<HashMap<...>>`.
unsafe impl Send for CoherenceWindowManager {}
unsafe impl Sync for CoherenceWindowManager {}

impl CoherenceWindowManager {
    pub fn new(
        hinstance: HINSTANCE,
        device: ID3D11Device,
        dxgi_factory: IDXGIFactory2,
        dcomp_device: IDCompositionDevice,
        dcomp_lock: Arc<Mutex<()>>,
        bridge: Arc<dyn EngineBridge>,
    ) -> Self {
        Self {
            hinstance,
            device,
            dxgi_factory,
            dcomp_device,
            dcomp_lock,
            bridge,
            windows: Mutex::new(HashMap::new()),
        }
    }

    pub fn sync_windows(
        &self,
        session_id: u64,
        items: &[CoherenceWindowItem],
        host_screen_w: u32,
        host_screen_h: u32,
        dark_mode: bool,
    ) {
        let mut map = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        let mut active_ids = HashSet::new();
        for item in items {
            active_ids.insert(item.window_id);
            if let Some(existing) = map.get(&item.window_id) {
                existing.update_descriptor(item.clone(), host_screen_w, host_screen_h);
                existing.set_dark_mode(dark_mode);
            } else if let Some(win) = CoherenceWindow::create(
                self.hinstance,
                session_id,
                item.clone(),
                host_screen_w,
                host_screen_h,
                dark_mode,
                self.device.clone(),
                self.dxgi_factory.clone(),
                self.dcomp_device.clone(),
                Arc::clone(&self.dcomp_lock),
                Arc::clone(&self.bridge),
            ) {
                map.insert(item.window_id, win);
            }
        }
        map.retain(|id, _| active_ids.contains(id));
    }

    pub fn close_all(&self) {
        let mut map = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        map.clear();
    }

    pub fn present_frame_to_all(&self, full_frame: &ID3D11Texture2D, frame_w: u32, frame_h: u32) {
        let map = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        for win in map.values() {
            win.present_cropped_frame(full_frame, frame_w, frame_h);
        }
    }
}
