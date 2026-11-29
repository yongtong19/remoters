//! Native Windows 11 main `HWND` backed by DirectComposition + Direct2D 1.3 + `VideoLayer`.
//!
//! Enforces all `#495`, `#500`, `#505`, and `#519` invariants:
//! - Strict teardown order: (1) silence engine callbacks, (2) stop & join `VideoPresentThread`,
//!   (3) close Coherence HWNDs, (4) drop DComp/D3D11 resources.
//! - Re-entrancy-safe `wnd_proc` using `&self` + `Cell`/`RefCell` (never creates `&mut Self`
//!   and never holds a `RefCell` borrow across synchronous Win32 calls like `SetWindowPos`,
//!   `DestroyWindow`, `ShowWindow`, or `TrackPopupMenu`).
//! - Serialized `IDCompositionDevice::Commit()` via shared `Arc<Mutex<()>>`.
//! - Aspect-fit pointer mapping via `map_session_px_to_host_normalized` for clicks/moves/wheel/drops.
//! - Zero Direct2D UI redraws during mouse moves over live remote video.

use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, Ordering},
    },
};

use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_11_1,
            },
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
            },
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget,
            },
            Dwm::{
                DWM_WINDOW_CORNER_PREFERENCE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
                DwmSetWindowAttribute,
            },
            Dxgi::{IDXGIDevice1, IDXGIFactory2},
            Gdi::{
                GetDC, GetDeviceCaps, LOGPIXELSX, ReleaseDC, ScreenToClient, UpdateWindow,
                ValidateRect,
            },
        },
        UI::{
            Controls::{MARGINS, WM_MOUSELEAVE},
            HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
            Input::{
                Ime::{GCS_RESULTSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext},
                KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            },
            Shell::{DragFinish, DragQueryFileW, DragQueryPoint, HDROP},
            WindowsAndMessaging::{
                CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
                DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetMessageW,
                GetWindowLongPtrW, GetWindowRect, HICON, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT,
                HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IDC_ARROW,
                IMAGE_ICON, IsZoomed, KillTimer, LR_DEFAULTSIZE, LoadCursorW, LoadImageW, MSG,
                NCCALCSIZE_PARAMS, PostMessageW, PostQuitMessage, RegisterClassExW,
                SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SPI_GETWORKAREA, SW_MAXIMIZE, SW_MINIMIZE,
                SW_RESTORE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
                ShowWindow, SystemParametersInfoW, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
                WM_DPICHANGED, WM_DROPFILES, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE,
                WM_IME_COMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCCREATE,
                WM_NCHITTEST, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SIZE,
                WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN,
                WS_CLIPSIBLINGS, WS_EX_ACCEPTFILES, WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP,
                WS_OVERLAPPEDWINDOW,
            },
        },
    },
    core::{BOOL, Interface, PCWSTR, w},
};

use crate::{
    app_state::AppState,
    cli::CliOptions,
    coherence_window::CoherenceWindowManager,
    d2d_renderer::D2DRenderer,
    engine_bridge::{
        EngineBridge, EngineEventKind, LiveConnectRequest, LiveHostRequest, MouseButton,
    },
    i18n,
    theme::{Palette, TITLEBAR_HEIGHT_DIP, detect_system_dark_mode},
    tray_icon::{TrayCommand, TrayIcon, WM_APP_TRAY_CALLBACK},
    video_layer::VideoLayer,
    video_math::{clamp_viewport, dip_to_px, map_session_px_to_host_normalized, px_to_dip},
};

pub const WM_APP_ENGINE_WAKE: u32 = WM_APP + 1;
const EXIT_TIMER_ID: usize = 42;
const RESIZE_BORDER_DIP: f32 = 6.0;
const SIZE_MINIMIZED: usize = 1;

static REGISTER_MAIN_CLASS: Once = Once::new();

fn signed_lo_word(lp: LPARAM) -> i32 {
    (lp.0 as u16) as i16 as i32
}

fn signed_hi_word(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) as u16) as i16 as i32
}

struct GraphicsStack {
    d3d_device: ID3D11Device,
    dcomp_device: IDCompositionDevice,
    dcomp_target: IDCompositionTarget,
    dcomp_lock: Arc<Mutex<()>>,
    video_layer: VideoLayer,
    renderer: D2DRenderer,
    coherence_mgr: Arc<CoherenceWindowManager>,
}

pub struct MainWindow {
    hinstance: HINSTANCE,
    opts: CliOptions,
    bridge: Arc<dyn EngineBridge>,
    hwnd: Cell<HWND>,
    app_icon: Cell<Option<HICON>>,
    dpi: Cell<u32>,
    client_w_px: Cell<u32>,
    client_h_px: Cell<u32>,
    tracking_mouse: Cell<bool>,
    wake_posted: Arc<AtomicBool>,
    state: RefCell<AppState>,
    tray: RefCell<TrayIcon>,
    gfx: RefCell<Option<GraphicsStack>>,
}

impl MainWindow {
    pub fn run(
        hinstance: HINSTANCE,
        opts: CliOptions,
        bridge: Arc<dyn EngineBridge>,
    ) -> windows::core::Result<i32> {
        let mut state = AppState::default();
        state.system_is_dark = detect_system_dark_mode();
        state.locale = opts
            .locale_override
            .unwrap_or_else(i18n::detect_system_locale);
        if let Some(theme) = opts.theme_override {
            state.theme_mode = theme;
        }
        if let Some(scene) = &opts.ui_fixture {
            state.apply_fixture(scene);
        }

        let win = Box::new(Self {
            hinstance,
            opts,
            bridge,
            hwnd: Cell::new(HWND::default()),
            app_icon: Cell::new(None),
            dpi: Cell::new(96),
            client_w_px: Cell::new(0),
            client_h_px: Cell::new(0),
            tracking_mouse: Cell::new(false),
            wake_posted: Arc::new(AtomicBool::new(false)),
            state: RefCell::new(state),
            tray: RefCell::new(TrayIcon::default()),
            gfx: RefCell::new(None),
        });

        win.create_and_show()?;

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let code = msg.wParam.0 as i32;
        win.shutdown_ordered();
        Ok(code)
    }

    fn create_and_show(&self) -> windows::core::Result<()> {
        let icon = unsafe {
            LoadImageW(
                Some(self.hinstance),
                PCWSTR(1usize as *const u16),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE,
            )
            .ok()
            .map(|h| HICON(h.0))
        };
        self.app_icon.set(icon);

        REGISTER_MAIN_CLASS.call_once(|| unsafe {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: self.hinstance,
                hIcon: icon.unwrap_or_default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("RemotersNativeMainWnd"),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
        });

        let init_dpi = unsafe {
            let dc = GetDC(None);
            let d = if !dc.is_invalid() {
                let v = GetDeviceCaps(Some(dc), LOGPIXELSX) as u32;
                let _ = ReleaseDC(None, dc);
                v
            } else {
                96
            };
            if d == 0 { 96 } else { d }
        };
        let init_w = dip_to_px(self.opts.window_width as f32, init_dpi);
        let init_h = dip_to_px(self.opts.window_height as f32, init_dpi);

        let mut work = RECT::default();
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast()),
                Default::default(),
            );
        }
        let pos_x = work.left + ((work.right - work.left - init_w) / 2).max(0);
        let pos_y = work.top + ((work.bottom - work.top - init_h) / 2).max(0);

        let raw_ptr: *const Self = self;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW | WS_EX_ACCEPTFILES,
                w!("RemotersNativeMainWnd"),
                w!("Remote.rs"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                pos_x,
                pos_y,
                init_w,
                init_h,
                None,
                None,
                Some(self.hinstance),
                Some(raw_ptr.cast()),
            )?
        };
        self.hwnd.set(hwnd);

        let dpi = unsafe { GetDpiForWindow(hwnd) };
        self.dpi.set(if dpi == 0 { 96 } else { dpi });

        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        self.client_w_px.set((rc.right - rc.left).max(1) as u32);
        self.client_h_px.set((rc.bottom - rc.top).max(1) as u32);

        self.init_graphics()?;
        self.update_dwm_attributes();
        if let Some(gfx) = self.gfx.borrow_mut().as_mut() {
            gfx.renderer.resize(
                self.client_w_px.get(),
                self.client_h_px.get(),
                self.dpi.get(),
            );
        }
        self.sync_video_viewport();
        self.render_ui();

        if self.opts.ui_fixture.is_none() {
            let locale = self.state.borrow().locale;
            self.tray
                .borrow_mut()
                .install(hwnd, self.app_icon.get(), locale);
        }

        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }

        if self.opts.exit_after_ms > 0 {
            unsafe {
                let _ = SetTimer(Some(hwnd), EXIT_TIMER_ID, self.opts.exit_after_ms, None);
            }
        }
        Ok(())
    }

    fn init_graphics(&self) -> windows::core::Result<()> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let hw_res = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        if hw_res.is_err() || device.is_none() {
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )?;
            }
        }
        let d3d_device = device.expect("ID3D11Device created");
        let dxgi_dev: IDXGIDevice1 = d3d_device.cast()?;
        unsafe {
            let _ = dxgi_dev.SetMaximumFrameLatency(1);
        }
        let adapter = unsafe { dxgi_dev.GetAdapter()? };
        let dxgi_factory: IDXGIFactory2 = unsafe { adapter.GetParent()? };

        let dcomp_lock = Arc::new(Mutex::new(()));
        let dcomp_device: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_dev)? };
        let dcomp_target = unsafe { dcomp_device.CreateTargetForHwnd(self.hwnd.get(), true)? };
        let root_visual = unsafe { dcomp_device.CreateVisual()? };
        let video_visual = unsafe { dcomp_device.CreateVisual()? };
        let ui_visual = unsafe { dcomp_device.CreateVisual()? };

        {
            let _dc = dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                root_visual.AddVisual(&video_visual, false, None)?;
                root_visual.AddVisual(&ui_visual, true, &video_visual)?;
                dcomp_target.SetRoot(&root_visual)?;
                dcomp_device.Commit()?;
            }
        }

        let mut video_layer = VideoLayer::new(
            d3d_device.clone(),
            dxgi_factory.clone(),
            dcomp_device.clone(),
            Arc::clone(&dcomp_lock),
            video_visual,
        )?;
        let renderer = D2DRenderer::new(
            d3d_device.clone(),
            dxgi_factory.clone(),
            dcomp_device.clone(),
            Arc::clone(&dcomp_lock),
            ui_visual,
        )?;
        let coherence_mgr = Arc::new(CoherenceWindowManager::new(
            self.hinstance,
            d3d_device.clone(),
            dxgi_factory,
            dcomp_device.clone(),
            Arc::clone(&dcomp_lock),
            Arc::clone(&self.bridge),
        ));

        let cm_for_video = Arc::clone(&coherence_mgr);
        video_layer.start_present_thread(
            Arc::clone(&self.bridge),
            Arc::new(move |tex, w, h| cm_for_video.present_frame_to_all(tex, w, h)),
        );

        if self.bridge.is_live_engine() && self.opts.ui_fixture.is_none() {
            let hwnd_raw = self.hwnd.get().0 as usize;
            let wake_posted = Arc::clone(&self.wake_posted);
            let ui_wake = Box::new(move || {
                if !wake_posted.swap(true, Ordering::AcqRel) && hwnd_raw != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                            WM_APP_ENGINE_WAKE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
            let video_signal = video_layer.wake_signal();
            let video_wake = Box::new(move |_sid, _src| {
                video_signal();
            });
            self.bridge
                .start_with_options(&self.opts, d3d_device.as_raw(), ui_wake, video_wake);
            if let Some((saved_theme, saved_locale)) = self.bridge.initial_settings() {
                let mut st = self.state.borrow_mut();
                if self.opts.theme_override.is_none() {
                    st.theme_mode = saved_theme;
                }
                if self.opts.locale_override.is_none() {
                    st.locale = saved_locale;
                }
            }
            if self.opts.share {
                let _ = self.bridge.start_host(LiveHostRequest {
                    bind: self.opts.bind.clone(),
                    display: self.opts.display.clone(),
                    view_only: self.opts.view_only,
                    control_mode: self.opts.control_mode.clone(),
                    privacy_screen: self.opts.privacy_screen,
                });
            }
            if let (Some(addr), Some(code)) = (&self.opts.connect, &self.opts.code)
                && let Ok(sid) = self.bridge.connect_session(LiveConnectRequest {
                    address: addr.clone(),
                    pairing_code: code.clone(),
                    title: None,
                    pacing: self.opts.pacing.clone(),
                    bitrate_mbps: self.opts.bitrate_mbps,
                    fps_cap: self.opts.fps_cap,
                })
            {
                self.state.borrow_mut().active_tab_id = sid;
            }
            self.bridge.sync_app_state(&mut self.state.borrow_mut());
        }

        *self.gfx.borrow_mut() = Some(GraphicsStack {
            d3d_device,
            dcomp_device,
            dcomp_target,
            dcomp_lock,
            video_layer,
            renderer,
            coherence_mgr,
        });
        Ok(())
    }

    /// Strict teardown order per #505:
    /// 1. Silence/shutdown engine callbacks first.
    /// 2. Stop & join `VideoPresentThread`.
    /// 3. Close Coherence projected HWNDs.
    /// 4. Release DComp/D2D/D3D11 + Tray + HWND.
    fn shutdown_ordered(&self) {
        self.bridge.shutdown();
        let taken_gfx = self.gfx.borrow_mut().take();
        if let Some(mut gfx) = taken_gfx {
            gfx.video_layer.stop_present_thread();
            gfx.coherence_mgr.close_all();
            {
                let _dc = gfx.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    let _ = gfx.dcomp_target.SetRoot(None);
                    let _ = gfx.dcomp_device.Commit();
                }
            }
            drop(gfx.renderer);
            drop(gfx.video_layer);
            drop(gfx.d3d_device);
        }
        self.tray.borrow_mut().uninstall();
        let hwnd = self.hwnd.replace(HWND::default());
        if !hwnd.0.is_null() {
            unsafe {
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    fn update_dwm_attributes(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.0.is_null() {
            return;
        }
        let is_dark = {
            let st = self.state.borrow();
            Palette::for_mode(st.theme_mode, st.system_is_dark).is_dark
        };
        let dark = BOOL(i32::from(is_dark));
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 0,
            cyBottomHeight: 1,
        };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const BOOL).cast(),
                std::mem::size_of::<BOOL>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }

    fn sync_video_viewport(&self) {
        let gfx_ref = self.gfx.borrow();
        let Some(gfx) = gfx_ref.as_ref() else {
            return;
        };
        let tb_px = dip_to_px(TITLEBAR_HEIGHT_DIP, self.dpi.get());
        let vh = self.client_h_px.get().saturating_sub(tb_px.max(0) as u32);
        let vp = clamp_viewport(0, tb_px, self.client_w_px.get(), vh);

        let (sess_id, rewind_active, visible, synthetic, is_dark) = {
            let st = self.state.borrow();
            let p = Palette::for_mode(st.theme_mode, st.system_is_dark);
            match st.active_session() {
                Some(s) => (s.id, s.replay.active, true, s.synthetic_backdrop, p.is_dark),
                None => (0, false, false, false, p.is_dark),
            }
        };

        if let Some(vp) = vp {
            gfx.video_layer.set_viewport_px(vp);
        }
        gfx.video_layer
            .set_active_session(sess_id, rewind_active, visible);
        if synthetic && let Some(vp) = vp {
            gfx.video_layer
                .present_synthetic_fixture(vp.width, vp.height, is_dark);
        }
    }

    fn render_ui(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.0.is_null() || self.client_w_px.get() == 0 || self.client_h_px.get() == 0 {
            return;
        }
        let maximized = unsafe { IsZoomed(hwnd).as_bool() };
        let st = self.state.borrow();
        if let Some(gfx) = self.gfx.borrow_mut().as_mut() {
            gfx.renderer.render(&st, maximized);
        }
    }

    fn map_session_pointer(&self, client_x_px: f32, client_y_px: f32) -> Option<(u64, u16, u16)> {
        let (sid, frame_w, frame_h) = {
            let st = self.state.borrow();
            let sess = st.active_session()?;
            (
                sess.id,
                sess.telemetry.width.max(1),
                sess.telemetry.height.max(1),
            )
        };
        let tb_px = dip_to_px(TITLEBAR_HEIGHT_DIP, self.dpi.get()) as f32;
        if client_y_px < tb_px {
            return None;
        }
        let vh = self.client_h_px.get().saturating_sub(tb_px as u32);
        let norm = map_session_px_to_host_normalized(
            client_x_px,
            client_y_px,
            0.0,
            tb_px,
            self.client_w_px.get(),
            vh,
            frame_w,
            frame_h,
        )?;
        Some((sid, (norm.x * 65535.0) as u16, (norm.y * 65535.0) as u16))
    }

    fn sync_coherence_windows(&self) {
        let sync_args = {
            let st = self.state.borrow();
            let p = Palette::for_mode(st.theme_mode, st.system_is_dark);
            st.active_session().map(|s| {
                let wins = if s.coherence_enabled {
                    s.coherence_windows.clone()
                } else {
                    Vec::new()
                };
                (s.id, wins, s.telemetry.width, s.telemetry.height, p.is_dark)
            })
        };
        if let (Some((sid, wins, w, h, dark)), Some(gfx)) = (sync_args, self.gfx.borrow().as_ref())
        {
            gfx.coherence_mgr.sync_windows(sid, &wins, w, h, dark);
        }
    }

    fn drain_engine_events(&self) {
        self.wake_posted.store(false, Ordering::Release);
        if !self.bridge.is_live_engine() {
            return;
        }
        let mut ui_dirty = false;
        let mut coherence_dirty = false;
        while let Some(ev) = self.bridge.poll_event() {
            match ev.kind {
                EngineEventKind::SessionVideoFrameReady
                | EngineEventKind::ReplayRewindFrameReady => {
                    if let Some(gfx) = self.gfx.borrow().as_ref() {
                        (gfx.video_layer.wake_signal())();
                    }
                }
                EngineEventKind::CoherenceWindowsUpdated => {
                    coherence_dirty = true;
                    ui_dirty = true;
                }
                _ => ui_dirty = true,
            }
        }
        if ui_dirty {
            {
                let mut st = self.state.borrow_mut();
                self.bridge.sync_app_state(&mut st);
            }
            if coherence_dirty {
                self.sync_coherence_windows();
            }
            let (locale, sharing) = {
                let st = self.state.borrow();
                (st.locale, st.sharing_active)
            };
            self.tray.borrow_mut().update_locale(locale, sharing);
            self.sync_video_viewport();
            self.render_ui();
        }
    }

    fn handle_hit_action(&self, action_id: &str) {
        let hwnd = self.hwnd.get();
        match action_id {
            "win-min" => unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                return;
            },
            "win-max" => unsafe {
                let cmd = if IsZoomed(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                };
                let _ = ShowWindow(hwnd, cmd);
                return;
            },
            "win-close" => unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                return;
            },
            _ => {}
        }

        if self.bridge.is_live_engine() {
            let live_handled = match action_id {
                "connect-now" => {
                    let req = {
                        let st = self.state.borrow();
                        let (title, address) = st
                            .selected_device()
                            .map(|d| (Some(d.name.clone()), d.address.clone()))
                            .unwrap_or_else(|| (None, st.connect_address.clone()));
                        LiveConnectRequest {
                            address,
                            pairing_code: st.connect_code.clone(),
                            title,
                            pacing: self.opts.pacing.clone(),
                            bitrate_mbps: self.opts.bitrate_mbps,
                            fps_cap: self.opts.fps_cap,
                        }
                    };
                    if let Ok(sid) = self.bridge.connect_session(req) {
                        self.state.borrow_mut().active_tab_id = sid;
                    }
                    self.bridge.sync_app_state(&mut self.state.borrow_mut());
                    true
                }
                "share-toggle" => {
                    let sharing = self.state.borrow().sharing_active;
                    if sharing {
                        self.bridge.stop_host();
                    } else {
                        let _ = self.bridge.start_host(LiveHostRequest {
                            bind: self.opts.bind.clone(),
                            display: self.opts.display.clone(),
                            view_only: self.opts.view_only,
                            control_mode: self.opts.control_mode.clone(),
                            privacy_screen: self.opts.privacy_screen,
                        });
                    }
                    self.bridge.sync_app_state(&mut self.state.borrow_mut());
                    let (locale, sharing_now) = {
                        let st = self.state.borrow();
                        (st.locale, st.sharing_active)
                    };
                    self.tray.borrow_mut().update_locale(locale, sharing_now);
                    true
                }
                "kvm-toggle" => {
                    let next = !self.state.borrow().soft_kvm_enabled;
                    self.bridge.set_kvm_enabled(next);
                    self.bridge.sync_app_state(&mut self.state.borrow_mut());
                    true
                }
                "sidecar-toggle" => {
                    let (sid, active, edge_idx) = {
                        let st = self.state.borrow();
                        let sid = st
                            .active_session()
                            .or_else(|| st.sessions.first())
                            .map(|s| s.id)
                            .unwrap_or(0);
                        (sid, st.sidecar_active, st.sidecar_edge_idx)
                    };
                    if sid != 0 {
                        if active {
                            self.bridge.sidecar_stop(sid);
                        } else {
                            self.bridge.sidecar_request(sid, edge_idx);
                        }
                        self.bridge.sync_app_state(&mut self.state.borrow_mut());
                    }
                    true
                }
                "session-disconnect" => {
                    let sid = self.state.borrow().active_session().map(|s| s.id);
                    if let Some(id) = sid {
                        self.bridge.close_session(id);
                        self.bridge.sync_app_state(&mut self.state.borrow_mut());
                    }
                    true
                }
                _ if action_id.starts_with("tab-close:") => {
                    if let Ok(id) = action_id["tab-close:".len()..].parse::<u64>() {
                        self.bridge.close_session(id);
                        self.bridge.sync_app_state(&mut self.state.borrow_mut());
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if live_handled {
                self.sync_coherence_windows();
                self.sync_video_viewport();
                self.render_ui();
                return;
            }
        }

        let changed = self.state.borrow_mut().handle_action(action_id);
        if !changed {
            return;
        }

        match action_id {
            "theme-toggle" => {
                let mode = self.state.borrow().theme_mode;
                self.update_dwm_attributes();
                self.bridge.set_theme(mode);
            }
            "locale-toggle" => {
                let (locale, sharing) = {
                    let st = self.state.borrow();
                    (st.locale, st.sharing_active)
                };
                self.tray.borrow_mut().update_locale(locale, sharing);
                self.bridge.set_locale(locale);
            }
            "approval-deny" | "approval-view" | "approval-control" => {
                let req_id = self.state.borrow().approval.request_id.clone();
                match action_id {
                    "approval-deny" => self.bridge.respond_approval(&req_id, false, false),
                    "approval-view" => self.bridge.respond_approval(&req_id, true, true),
                    _ => self.bridge.respond_approval(&req_id, true, false),
                }
            }
            _ => {
                let sess_snap = self.state.borrow().active_session().cloned();
                if let Some(sess) = sess_snap {
                    match action_id {
                        "session-audio-toggle" => {
                            self.bridge.set_audio_muted(sess.id, sess.audio_muted)
                        }
                        "session-mic-toggle" => {
                            self.bridge.set_mic_enabled(sess.id, sess.mic_enabled)
                        }
                        "session-privacy-toggle" => {
                            self.bridge.set_remote_privacy(sess.id, sess.privacy_screen)
                        }
                        "session-static-rgb-toggle" => self
                            .bridge
                            .set_static_rgb_enabled(sess.id, sess.static_rgb_enabled),
                        "session-coherence-toggle" => {
                            self.bridge
                                .set_coherence_enabled(sess.id, sess.coherence_enabled);
                            self.sync_coherence_windows();
                        }
                        "session-replay-toggle" => {
                            if sess.replay.active {
                                self.bridge.rewind_enter(sess.id);
                            } else {
                                self.bridge.rewind_exit(sess.id);
                            }
                        }
                        "replay-play-pause" => {
                            self.bridge.rewind_set_playing(sess.id, sess.replay.playing)
                        }
                        "replay-live" => self.bridge.rewind_exit(sess.id),
                        _ => {}
                    }
                }
            }
        }

        self.sync_video_viewport();
        self.render_ui();
    }

    fn handle_file_drop(&self, hdrop: HDROP) {
        let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = unsafe { DragQueryFileW(hdrop, i, None) };
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let read = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) };
            if read > 0 {
                paths.push(String::from_utf16_lossy(&buf[..read as usize]));
            }
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = DragQueryPoint(hdrop, &mut pt);
            DragFinish(hdrop);
        }
        if self.bridge.is_live_engine()
            && !paths.is_empty()
            && let Some((sid, hx, hy)) = self.map_session_pointer(pt.x as f32, pt.y as f32)
        {
            self.bridge.send_files(
                sid,
                &paths,
                0,
                Some((hx as f32 / 65535.0, hy as f32 / 65535.0)),
            );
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
        // Shared `&Self` avoids aliasing UB across re-entrant Win32 messages (`SetWindowPos`, `DestroyWindow`).
        let this = unsafe { &*ptr };
        this.handle_message(hwnd, msg, wparam, lparam)
    }

    fn handle_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_NCCALCSIZE => {
                if wparam.0 != 0 && unsafe { IsZoomed(hwnd).as_bool() } {
                    let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
                    let dpi = self.dpi.get();
                    let pad = unsafe {
                        GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                            + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
                    };
                    params.rgrc[0].left += pad;
                    params.rgrc[0].top += pad;
                    params.rgrc[0].right -= pad;
                    params.rgrc[0].bottom -= pad;
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let pt = POINT {
                    x: signed_lo_word(lparam),
                    y: signed_hi_word(lparam),
                };
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rc);
                }
                let dpi = self.dpi.get();
                if !unsafe { IsZoomed(hwnd).as_bool() } {
                    let border = dip_to_px(RESIZE_BORDER_DIP, dpi);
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
                }
                let mut client_pt = pt;
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut client_pt);
                }
                let dip_x = px_to_dip(client_pt.x, dpi);
                let dip_y = px_to_dip(client_pt.y, dpi);
                let in_drag = self
                    .gfx
                    .borrow()
                    .as_ref()
                    .is_some_and(|g| g.renderer.is_in_titlebar_drag_area(dip_x, dip_y));
                if in_drag {
                    return LRESULT(HTCAPTION as isize);
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_ENTERSIZEMOVE => {
                // Dedicated `VideoPresentThread` keeps presenting at 120/144/360 Hz through modal drag!
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                self.sync_video_viewport();
                self.render_ui();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = ((wparam.0 >> 16) & 0xFFFF) as u32;
                self.dpi.set(if dpi == 0 { 96 } else { dpi });
                let suggested = lparam.0 as *const RECT;
                if !suggested.is_null() {
                    let r = unsafe { *suggested };
                    // No RefCell borrow held across synchronous SetWindowPos (re-enters WM_SIZE/WM_NCCALCSIZE).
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
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                }
                let cw = (rc.right - rc.left).max(1) as u32;
                let ch = (rc.bottom - rc.top).max(1) as u32;
                self.client_w_px.set(cw);
                self.client_h_px.set(ch);
                if let Some(gfx) = self.gfx.borrow_mut().as_mut() {
                    gfx.renderer.resize(cw, ch, self.dpi.get());
                }
                self.sync_video_viewport();
                self.render_ui();
                LRESULT(0)
            }
            WM_SIZE => {
                if wparam.0 == SIZE_MINIMIZED {
                    return LRESULT(0);
                }
                let nw = ((lparam.0 & 0xFFFF) as u32).max(1);
                let nh = (((lparam.0 >> 16) & 0xFFFF) as u32).max(1);
                if nw != self.client_w_px.get() || nh != self.client_h_px.get() {
                    self.client_w_px.set(nw);
                    self.client_h_px.set(nh);
                    if let Some(gfx) = self.gfx.borrow_mut().as_mut() {
                        gfx.renderer.resize(nw, nh, self.dpi.get());
                    }
                    self.sync_video_viewport();
                    self.render_ui();
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                let sys_dark = detect_system_dark_mode();
                let changed = {
                    let mut st = self.state.borrow_mut();
                    if sys_dark != st.system_is_dark {
                        st.system_is_dark = sys_dark;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.update_dwm_attributes();
                    self.sync_video_viewport();
                    self.render_ui();
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                }
                self.render_ui();
                LRESULT(0)
            }
            WM_APP_ENGINE_WAKE => {
                self.drain_engine_events();
                LRESULT(0)
            }
            WM_APP_TRAY_CALLBACK => {
                let tray_locale = self.tray.borrow().locale();
                let mut pending = None;
                // Zero RefCell borrows held across modal TrackPopupMenu.
                TrayIcon::handle_callback_detached(hwnd, tray_locale, lparam, |cmd| {
                    pending = Some(cmd)
                });
                match pending {
                    Some(TrayCommand::OpenWindow) => unsafe {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                        let _ = SetForegroundWindow(hwnd);
                    },
                    Some(TrayCommand::ToggleSharing) => self.handle_hit_action("share-toggle"),
                    Some(TrayCommand::Quit) => unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                    None => {}
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if !self.tracking_mouse.get() {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tracking_mouse.set(true);
                }
                let px_x = signed_lo_word(lparam);
                let px_y = signed_hi_word(lparam);
                let dpi = self.dpi.get();
                let dip_x = px_to_dip(px_x, dpi);
                let dip_y = px_to_dip(px_y, dpi);
                let hit = self
                    .gfx
                    .borrow()
                    .as_ref()
                    .and_then(|g| g.renderer.hit_test(dip_x, dip_y))
                    .unwrap_or("")
                    .to_owned();
                let hover_changed = {
                    let mut st = self.state.borrow_mut();
                    if hit != st.hovered_hit_id {
                        st.hovered_hit_id = hit.clone();
                        true
                    } else {
                        false
                    }
                };
                // Zero Direct2D UI redraws when cursor moves across live video canvas (#500)!
                if hover_changed {
                    self.render_ui();
                }
                if hit.is_empty()
                    && self.bridge.is_live_engine()
                    && let Some((sid, hx, hy)) = self.map_session_pointer(px_x as f32, px_y as f32)
                {
                    self.bridge.send_pointer_move(sid, hx, hy);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                self.tracking_mouse.set(false);
                let changed = {
                    let mut st = self.state.borrow_mut();
                    if !st.hovered_hit_id.is_empty() {
                        st.hovered_hit_id.clear();
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.render_ui();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let px_x = signed_lo_word(lparam);
                let px_y = signed_hi_word(lparam);
                let dpi = self.dpi.get();
                let dip_x = px_to_dip(px_x, dpi);
                let dip_y = px_to_dip(px_y, dpi);
                let hit = self
                    .gfx
                    .borrow()
                    .as_ref()
                    .and_then(|g| g.renderer.hit_test(dip_x, dip_y))
                    .map(ToOwned::to_owned);
                if let Some(act) = hit {
                    self.handle_hit_action(&act);
                    return LRESULT(0);
                }
                if self.bridge.is_live_engine()
                    && let Some((sid, hx, hy)) = self.map_session_pointer(px_x as f32, px_y as f32)
                {
                    self.bridge
                        .send_pointer_button(sid, hx, hy, MouseButton::Left, true);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
                let px_x = signed_lo_word(lparam) as f32;
                let px_y = signed_hi_word(lparam) as f32;
                if self.bridge.is_live_engine()
                    && let Some((sid, hx, hy)) = self.map_session_pointer(px_x, px_y)
                {
                    let btn = if msg == WM_LBUTTONUP {
                        MouseButton::Left
                    } else {
                        MouseButton::Right
                    };
                    self.bridge
                        .send_pointer_button(sid, hx, hy, btn, msg == WM_RBUTTONDOWN);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                if self.bridge.is_live_engine() {
                    let mut pt = POINT {
                        x: signed_lo_word(lparam),
                        y: signed_hi_word(lparam),
                    };
                    unsafe {
                        let _ = ScreenToClient(hwnd, &mut pt);
                    }
                    if let Some((sid, hx, hy)) = self.map_session_pointer(pt.x as f32, pt.y as f32)
                    {
                        let delta = ((wparam.0 >> 16) as u16) as i16;
                        self.bridge.send_scroll(sid, hx, hy, delta, 0);
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                let active_sid = self.state.borrow().active_session().map(|s| s.id);
                if self.bridge.is_live_engine()
                    && let Some(sid) = active_sid
                {
                    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                    self.bridge.send_key(sid, (wparam.0 & 0xFFFF) as u16, down);
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_IME_COMPOSITION => {
                let active_sid = self.state.borrow().active_session().map(|s| s.id);
                if ((lparam.0 as u32) & GCS_RESULTSTR.0) != 0
                    && self.bridge.is_live_engine()
                    && let Some(sid) = active_sid
                {
                    unsafe {
                        let himc = ImmGetContext(hwnd);
                        if !himc.is_invalid() {
                            let bytes = ImmGetCompositionStringW(himc, GCS_RESULTSTR, None, 0);
                            if bytes > 0 {
                                let mut buf = vec![0u16; (bytes as usize) / 2];
                                let _ = ImmGetCompositionStringW(
                                    himc,
                                    GCS_RESULTSTR,
                                    Some(buf.as_mut_ptr().cast()),
                                    bytes as u32,
                                );
                                let text = String::from_utf16_lossy(&buf);
                                if !text.is_empty() {
                                    self.bridge.send_text_input(sid, &text);
                                }
                            }
                            let _ = ImmReleaseContext(hwnd, himc);
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DROPFILES => {
                self.handle_file_drop(HDROP(wparam.0 as *mut std::ffi::c_void));
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                let active_sid = self.state.borrow().active_session().map(|s| s.id);
                if self.bridge.is_live_engine()
                    && let Some(sid) = active_sid
                {
                    self.bridge.send_release_all(sid);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == EXIT_TIMER_ID {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), EXIT_TIMER_ID);
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CLOSE => {
                // Clear hwnd before DestroyWindow (no RefCell borrow held across re-entrant WM_DESTROY!).
                self.hwnd.set(HWND::default());
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}
