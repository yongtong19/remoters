//! Pure-Rust Direct2D 1.3 + DirectWrite 3 hardware renderer over a premultiplied-alpha
//! DirectComposition UI swapchain (`DXGI_ALPHA_MODE_PREMULTIPLIED`) strictly above
//! `VideoLayer`'s opaque Flip-Discard video visual.

use std::sync::{Arc, Mutex};

use windows::{
    Win32::Graphics::{
        Direct2D::{
            Common::{D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
            D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
            D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
            D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_ROUNDED_RECT,
            D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Bitmap1,
            ID2D1DeviceContext2, ID2D1Factory3, ID2D1SolidColorBrush,
        },
        Direct3D11::ID3D11Device,
        DirectComposition::{IDCompositionDevice, IDCompositionVisual},
        DirectWrite::{
            DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
            DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
        },
        Dxgi::{
            Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface,
            IDXGISwapChain1,
        },
    },
    core::{Interface, PCWSTR},
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::{
    app_state::{AppState, HomeWorkspace, ServiceStatus, SessionStatus, SessionTab},
    cli::LocaleId,
    i18n,
    theme::{
        CAPTION_BUTTON_WIDTH_DIP, Color, Palette, SIDEBAR_WIDTH_DIP, SessionHudPalette,
        TITLEBAR_HEIGHT_DIP,
    },
    video_math::px_to_dip,
};

struct HitRegion {
    rect: D2D_RECT_F,
    action_id: String,
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

fn pt(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn pt_in_rect(rc: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn color_f(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

struct TextFormats {
    locale: LocaleId,
    title: IDWriteTextFormat,
    heading: IDWriteTextFormat,
    body: IDWriteTextFormat,
    body_semi: IDWriteTextFormat,
    small: IDWriteTextFormat,
    small_semi: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    mono: IDWriteTextFormat,
    mono_small: IDWriteTextFormat,
}

impl TextFormats {
    fn build(dwrite: &IDWriteFactory, locale: LocaleId) -> windows::core::Result<Self> {
        let ui_font = if locale == LocaleId::ZhCn {
            "Microsoft YaHei UI"
        } else {
            "Segoe UI Variable Text"
        };
        let loc_tag = if locale == LocaleId::ZhCn {
            "zh-CN"
        } else {
            "en-US"
        };

        let make = |family: &str,
                    weight: DWRITE_FONT_WEIGHT,
                    size: f32|
         -> windows::core::Result<IDWriteTextFormat> {
            let fam_w = to_wide_null(family);
            let loc_w = to_wide_null(loc_tag);
            let fmt = unsafe {
                dwrite.CreateTextFormat(
                    PCWSTR(fam_w.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    PCWSTR(loc_w.as_ptr()),
                )?
            };
            unsafe {
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = fmt.SetTrimming(&trimming, &ellipsis);
                }
            }
            Ok(fmt)
        };

        Ok(Self {
            locale,
            title: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 20.0)?,
            heading: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.5)?,
            body: make(ui_font, DWRITE_FONT_WEIGHT_NORMAL, 13.0)?,
            body_semi: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0)?,
            small: make(ui_font, DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
            small_semi: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0)?,
            caption: make(ui_font, DWRITE_FONT_WEIGHT_MEDIUM, 11.0)?,
            mono: make("Cascadia Mono", DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
            mono_small: make("Cascadia Mono", DWRITE_FONT_WEIGHT_MEDIUM, 11.0)?,
        })
    }
}

pub struct D2DRenderer {
    d3d_device: ID3D11Device,
    dxgi_factory: IDXGIFactory2,
    dcomp_device: IDCompositionDevice,
    dcomp_lock: Arc<Mutex<()>>,
    ui_visual: IDCompositionVisual,
    swapchain: Option<IDXGISwapChain1>,

    d2d_ctx: ID2D1DeviceContext2,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,
    dwrite: IDWriteFactory,
    formats: TextFormats,

    dpi: u32,
    width_dip: f32,
    height_dip: f32,
    hits: Vec<HitRegion>,
}

impl D2DRenderer {
    pub fn new(
        d3d_device: ID3D11Device,
        dxgi_factory: IDXGIFactory2,
        dcomp_device: IDCompositionDevice,
        dcomp_lock: Arc<Mutex<()>>,
        ui_visual: IDCompositionVisual,
    ) -> windows::core::Result<Self> {
        let factory: ID2D1Factory3 = unsafe {
            D2D1CreateFactory(
                D2D1_FACTORY_TYPE_MULTI_THREADED,
                Some(&D2D1_FACTORY_OPTIONS::default()),
            )?
        };
        let dxgi_dev: IDXGIDevice = d3d_device.cast()?;
        let d2d_device = unsafe { factory.CreateDevice(&dxgi_dev)? };
        let d2d_ctx = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)? };
        unsafe {
            d2d_ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        let brush =
            unsafe { d2d_ctx.CreateSolidColorBrush(&color_f(Color::rgb(0xFFFFFF, 1.0)), None)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let formats = TextFormats::build(&dwrite, LocaleId::En)?;

        Ok(Self {
            d3d_device,
            dxgi_factory,
            dcomp_device,
            dcomp_lock,
            ui_visual,
            swapchain: None,
            d2d_ctx,
            target_bitmap: None,
            brush,
            dwrite,
            formats,
            dpi: 96,
            width_dip: 0.0,
            height_dip: 0.0,
            hits: Vec::new(),
        })
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: u32) -> bool {
        if width_px == 0 || height_px == 0 {
            return false;
        }
        self.dpi = if dpi == 0 { 96 } else { dpi };
        self.width_dip = px_to_dip(width_px as i32, self.dpi);
        self.height_dip = px_to_dip(height_px as i32, self.dpi);

        unsafe {
            self.d2d_ctx.SetTarget(None);
        }
        self.target_bitmap = None;

        if self.swapchain.is_none() {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width_px,
                Height: height_px,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let Ok(sc) = (unsafe {
                self.dxgi_factory
                    .CreateSwapChainForComposition(&self.d3d_device, &desc, None)
            }) else {
                return false;
            };
            {
                let _dc = self.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    let _ = self.ui_visual.SetContent(&sc);
                    let _ = self.dcomp_device.Commit();
                }
            }
            self.swapchain = Some(sc);
        } else if let Some(sc) = &self.swapchain
            && unsafe {
                sc.ResizeBuffers(
                    2,
                    width_px,
                    height_px,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    Default::default(),
                )
            }
            .is_err()
        {
            return false;
        }

        let Some(sc) = &self.swapchain else {
            return false;
        };
        let Ok(surface) = (unsafe { sc.GetBuffer::<IDXGISurface>(0) }) else {
            return false;
        };
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: self.dpi as f32,
            dpiY: self.dpi as f32,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let Ok(bmp) = (unsafe {
            self.d2d_ctx
                .CreateBitmapFromDxgiSurface(&surface, Some(&props))
        }) else {
            return false;
        };
        unsafe {
            self.d2d_ctx.SetTarget(&bmp);
            self.d2d_ctx.SetDpi(self.dpi as f32, self.dpi as f32);
        }
        self.target_bitmap = Some(bmp);
        true
    }

    pub fn width_dip(&self) -> f32 {
        self.width_dip
    }

    pub fn height_dip(&self) -> f32 {
        self.height_dip
    }

    pub fn hit_test(&self, dip_x: f32, dip_y: f32) -> Option<&str> {
        self.hits
            .iter()
            .rev()
            .find(|h| pt_in_rect(h.rect, dip_x, dip_y))
            .map(|h| h.action_id.as_str())
    }

    pub fn is_in_titlebar_drag_area(&self, dip_x: f32, dip_y: f32) -> bool {
        (0.0..=TITLEBAR_HEIGHT_DIP).contains(&dip_y) && self.hit_test(dip_x, dip_y).is_none()
    }

    fn set_brush(&self, rgb_hex: u32, alpha: f32) {
        unsafe {
            self.brush.SetColor(&color_f(Color::rgb(rgb_hex, alpha)));
        }
    }

    fn set_brush_rgba(&self, rgba_hex: u32) {
        unsafe {
            self.brush.SetColor(&color_f(Color::rgba(rgba_hex)));
        }
    }

    fn fill_rect(&self, rc: D2D_RECT_F, rgb_hex: u32, alpha: f32) {
        self.set_brush(rgb_hex, alpha);
        unsafe {
            self.d2d_ctx.FillRectangle(&rc, &self.brush);
        }
    }

    fn fill_rrect(&self, rc: D2D_RECT_F, radius: f32, rgb_hex: u32, alpha: f32) {
        self.set_brush(rgb_hex, alpha);
        let rr = D2D1_ROUNDED_RECT {
            rect: rc,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.d2d_ctx.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    fn fill_rrect_rgba(&self, rc: D2D_RECT_F, radius: f32, rgba_hex: u32) {
        self.set_brush_rgba(rgba_hex);
        let rr = D2D1_ROUNDED_RECT {
            rect: rc,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.d2d_ctx.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    fn stroke_rrect(&self, rc: D2D_RECT_F, radius: f32, rgb_hex: u32, stroke_w: f32, alpha: f32) {
        self.set_brush(rgb_hex, alpha);
        let rr = D2D1_ROUNDED_RECT {
            rect: rc,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.d2d_ctx
                .DrawRoundedRectangle(&rr, &self.brush, stroke_w, None);
        }
    }

    fn stroke_rrect_rgba(&self, rc: D2D_RECT_F, radius: f32, rgba_hex: u32, stroke_w: f32) {
        self.set_brush_rgba(rgba_hex);
        let rr = D2D1_ROUNDED_RECT {
            rect: rc,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.d2d_ctx
                .DrawRoundedRectangle(&rr, &self.brush, stroke_w, None);
        }
    }

    fn fill_circle(&self, cx: f32, cy: f32, r: f32, rgb_hex: u32, alpha: f32) {
        self.set_brush(rgb_hex, alpha);
        let el = D2D1_ELLIPSE {
            point: pt(cx, cy),
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.d2d_ctx.FillEllipse(&el, &self.brush);
        }
    }

    fn draw_text(
        &self,
        text: &str,
        rc: D2D_RECT_F,
        fmt: &IDWriteTextFormat,
        rgb_hex: u32,
        alpha: f32,
        align: DWRITE_TEXT_ALIGNMENT,
    ) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        self.set_brush(rgb_hex, alpha);
        unsafe {
            let _ = fmt.SetTextAlignment(align);
            self.d2d_ctx.DrawText(
                &wide,
                fmt,
                &rc,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                Default::default(),
            );
        }
    }

    fn add_hit(&mut self, rc: D2D_RECT_F, action_id: impl Into<String>) {
        self.hits.push(HitRegion {
            rect: rc,
            action_id: action_id.into(),
        });
    }

    pub fn render(&mut self, state: &AppState, is_maximized: bool) -> bool {
        if self.swapchain.is_none() || self.target_bitmap.is_none() {
            return false;
        }
        if self.formats.locale != state.locale
            && let Ok(new_fmt) = TextFormats::build(&self.dwrite, state.locale)
        {
            self.formats = new_fmt;
        }
        self.hits.clear();

        let p = Palette::for_mode(state.theme_mode, state.system_is_dark);
        let active_sess = state.active_session();
        let has_sidebar = active_sess.is_none();

        unsafe {
            self.d2d_ctx.BeginDraw();
            self.d2d_ctx.SetTransform(&Matrix3x2::identity());
            // Clear transparent so bottom opaque DirectComposition video visual shows through on sessions!
            self.d2d_ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
        }

        if has_sidebar {
            self.fill_rect(
                rect(0.0, TITLEBAR_HEIGHT_DIP, self.width_dip, self.height_dip),
                p.canvas,
                1.0,
            );
        }

        self.draw_titlebar(state, p, has_sidebar, is_maximized);

        if has_sidebar {
            self.draw_sidebar(state, p);
            let x0 = SIDEBAR_WIDTH_DIP;
            let y0 = TITLEBAR_HEIGHT_DIP;
            let cw = (self.width_dip - x0).max(0.0);
            let ch = (self.height_dip - y0).max(0.0);
            match state.home_workspace {
                HomeWorkspace::DeviceDetail => self.draw_device_detail(state, p, x0, y0, cw, ch),
                HomeWorkspace::Connect => self.draw_connect_workspace(state, p, x0, y0, cw),
                HomeWorkspace::Share => self.draw_share_workspace(state, p, x0, y0, cw),
                HomeWorkspace::KvmSidecar => self.draw_kvm_sidecar_workspace(state, p, x0, y0, cw),
            }
        } else if let Some(sess) = active_sess {
            self.draw_session_workspace(
                state,
                sess,
                p,
                0.0,
                TITLEBAR_HEIGHT_DIP,
                self.width_dip,
                self.height_dip - TITLEBAR_HEIGHT_DIP,
            );
        }

        if state.approval.open {
            self.draw_approval_modal(state, p);
        }

        self.stroke_rrect(
            rect(0.5, 0.5, self.width_dip - 0.5, self.height_dip - 0.5),
            0.0,
            p.border,
            1.0,
            1.0,
        );

        let end_ok = unsafe { self.d2d_ctx.EndDraw(None, None).is_ok() };
        if !end_ok {
            return false;
        }
        if let Some(sc) = &self.swapchain {
            unsafe { sc.Present(1, Default::default()).is_ok() }
        } else {
            false
        }
    }

    fn draw_titlebar(
        &mut self,
        state: &AppState,
        p: Palette,
        has_sidebar: bool,
        is_maximized: bool,
    ) {
        let s = i18n::strings_for(state.locale);
        let h = TITLEBAR_HEIGHT_DIP;
        let brand_w = if has_sidebar {
            SIDEBAR_WIDTH_DIP
        } else {
            148.0
        };

        self.fill_rect(
            rect(0.0, 0.0, brand_w, h),
            if has_sidebar { p.sidebar } else { p.canvas },
            1.0,
        );
        self.fill_rect(rect(brand_w, 0.0, self.width_dip, h), p.canvas, 1.0);
        self.fill_rect(rect(0.0, h - 1.0, self.width_dip, h), p.border, 1.0);
        if has_sidebar {
            self.fill_rect(rect(brand_w - 1.0, 0.0, brand_w, h), p.border, 1.0);
        }

        // Brand mark
        self.fill_rrect(rect(14.0, 10.0, 34.0, 30.0), 5.0, p.cta_bg, 1.0);
        self.stroke_rrect(rect(17.5, 14.0, 26.5, 21.5), 1.5, p.cta_text, 1.3, 1.0);
        self.stroke_rrect(rect(21.5, 18.0, 30.5, 25.5), 1.5, p.cta_text, 1.3, 1.0);
        let body_semi = self.formats.body_semi.clone();
        self.draw_text(
            s.app_name,
            rect(42.0, 0.0, brand_w - 10.0, h),
            &body_semi,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.add_hit(rect(8.0, 4.0, brand_w - 8.0, h - 4.0), "tab-home");

        let mut tx = brand_w + 12.0;
        let home_active = state.active_tab_id == 0;
        let home_w = if state.locale == LocaleId::ZhCn {
            58.0
        } else {
            64.0
        };
        let home_rc = rect(tx, 7.0, tx + home_w, 33.0);
        if home_active {
            self.fill_rrect(home_rc, 6.0, p.surface, 1.0);
            self.stroke_rrect(home_rc, 6.0, p.border, 1.0, 1.0);
        } else if state.hovered_hit_id == "tab-home" {
            self.fill_rrect(home_rc, 6.0, p.surface_hover, 1.0);
        }
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        self.draw_text(
            s.home_tab,
            home_rc,
            if home_active { &small_semi } else { &small },
            if home_active { p.ink } else { p.muted },
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(home_rc, "tab-home");
        tx += home_w + 6.0;

        for tab in &state.sessions {
            let active = state.active_tab_id == tab.id;
            let tw = 148.0;
            let trc = rect(tx, 7.0, tx + tw, 33.0);
            let tab_act = format!("tab-session:{}", tab.id);
            if active {
                self.fill_rrect(trc, 6.0, p.surface, 1.0);
                self.stroke_rrect(trc, 6.0, p.border, 1.0, 1.0);
            } else if state.hovered_hit_id == tab_act {
                self.fill_rrect(trc, 6.0, p.surface_hover, 1.0);
            }
            let dot_c = if tab.status == SessionStatus::Live {
                p.online
            } else {
                p.amber
            };
            self.fill_circle(tx + 12.0, 20.0, 3.2, dot_c, 1.0);
            self.draw_text(
                &tab.title,
                rect(tx + 21.0, 7.0, tx + tw - 24.0, 33.0),
                if active { &small_semi } else { &small },
                if active { p.ink } else { p.muted },
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.add_hit(trc, tab_act);

            let close_rc = rect(tx + tw - 22.0, 11.0, tx + tw - 6.0, 29.0);
            let close_act = format!("tab-close:{}", tab.id);
            if state.hovered_hit_id == close_act {
                self.fill_rrect(close_rc, 4.0, p.surface_active, 1.0);
            }
            self.draw_text(
                "×",
                close_rc,
                &small,
                p.subtle,
                1.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
            self.add_hit(close_rc, close_act);
            tx += tw + 6.0;
        }

        let plus_rc = rect(tx, 8.0, tx + 26.0, 32.0);
        if state.hovered_hit_id == "nav-connect" {
            self.fill_rrect(plus_rc, 6.0, p.surface_hover, 1.0);
        }
        let heading = self.formats.heading.clone();
        self.draw_text(
            "+",
            plus_rc,
            &heading,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(plus_rc, "nav-connect");

        let cap_w = CAPTION_BUTTON_WIDTH_DIP;
        let cap_x0 = self.width_dip - cap_w * 3.0;
        let caption = self.formats.caption.clone();

        let loc_rc = rect(cap_x0 - 60.0, 8.0, cap_x0 - 12.0, 32.0);
        self.fill_rrect(
            loc_rc,
            6.0,
            if state.hovered_hit_id == "locale-toggle" {
                p.surface_hover
            } else {
                p.surface
            },
            1.0,
        );
        self.stroke_rrect(loc_rc, 6.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.lang_short,
            loc_rc,
            &caption,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(loc_rc, "locale-toggle");

        let theme_rc = rect(loc_rc.left - 34.0, 8.0, loc_rc.left - 6.0, 32.0);
        self.fill_rrect(
            theme_rc,
            6.0,
            if state.hovered_hit_id == "theme-toggle" {
                p.surface_hover
            } else {
                p.surface
            },
            1.0,
        );
        self.stroke_rrect(theme_rc, 6.0, p.border, 1.0, 1.0);
        self.draw_text(
            if p.is_dark { "☀" } else { "☾" },
            theme_rc,
            &small,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(theme_rc, "theme-toggle");

        // Windows 11 Caption buttons
        let min_rc = rect(cap_x0, 0.0, cap_x0 + cap_w, h - 1.0);
        let max_rc = rect(cap_x0 + cap_w, 0.0, cap_x0 + cap_w * 2.0, h - 1.0);
        let cls_rc = rect(cap_x0 + cap_w * 2.0, 0.0, self.width_dip, h - 1.0);
        if state.hovered_hit_id == "win-min" {
            self.fill_rect(min_rc, p.surface_hover, 1.0);
        }
        if state.hovered_hit_id == "win-max" {
            self.fill_rect(max_rc, p.surface_hover, 1.0);
        }
        if state.hovered_hit_id == "win-close" {
            self.fill_rect(cls_rc, 0xC42B1C, 1.0);
        }

        self.set_brush(p.ink, 1.0);
        unsafe {
            self.d2d_ctx.DrawLine(
                pt(min_rc.left + 18.0, 20.0),
                pt(min_rc.left + 28.0, 20.0),
                &self.brush,
                1.1,
                None,
            );
            if is_maximized {
                self.d2d_ctx.DrawRectangle(
                    &rect(max_rc.left + 18.0, 16.0, max_rc.left + 26.0, 24.0),
                    &self.brush,
                    1.1,
                    None,
                );
                self.d2d_ctx.DrawLine(
                    pt(max_rc.left + 20.0, 14.0),
                    pt(max_rc.left + 28.0, 14.0),
                    &self.brush,
                    1.1,
                    None,
                );
                self.d2d_ctx.DrawLine(
                    pt(max_rc.left + 28.0, 14.0),
                    pt(max_rc.left + 28.0, 22.0),
                    &self.brush,
                    1.1,
                    None,
                );
            } else {
                self.d2d_ctx.DrawRectangle(
                    &rect(max_rc.left + 18.0, 15.0, max_rc.left + 28.0, 25.0),
                    &self.brush,
                    1.1,
                    None,
                );
            }
            self.set_brush(
                if state.hovered_hit_id == "win-close" {
                    0xFFFFFF
                } else {
                    p.ink
                },
                1.0,
            );
            self.d2d_ctx.DrawLine(
                pt(cls_rc.left + 18.0, 15.0),
                pt(cls_rc.left + 28.0, 25.0),
                &self.brush,
                1.15,
                None,
            );
            self.d2d_ctx.DrawLine(
                pt(cls_rc.left + 28.0, 15.0),
                pt(cls_rc.left + 18.0, 25.0),
                &self.brush,
                1.15,
                None,
            );
        }

        self.add_hit(min_rc, "win-min");
        self.add_hit(max_rc, "win-max");
        self.add_hit(cls_rc, "win-close");
    }

    fn draw_sidebar(&mut self, state: &AppState, p: Palette) {
        let s = i18n::strings_for(state.locale);
        let w = SIDEBAR_WIDTH_DIP;
        let y_start = TITLEBAR_HEIGHT_DIP;
        self.fill_rect(rect(0.0, y_start, w, self.height_dip), p.sidebar, 1.0);
        self.fill_rect(rect(w - 1.0, y_start, w, self.height_dip), p.border, 1.0);

        let mut y = y_start + 14.0;
        let pad = 12.0;
        let inner_w = w - pad * 2.0;

        let caption = self.formats.caption.clone();
        let body = self.formats.body.clone();
        let body_semi = self.formats.body_semi.clone();
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        let mono_small = self.formats.mono_small.clone();

        // Account card
        let acc_rc = rect(pad, y, pad + inner_w, y + 52.0);
        self.fill_rrect(acc_rc, 8.0, p.canvas, 1.0);
        self.stroke_rrect(acc_rc, 8.0, p.border, 1.0, 1.0);
        self.fill_circle(pad + 24.0, y + 26.0, 15.0, p.cta_bg, 1.0);
        self.draw_text(
            if state.signed_in { "AC" } else { "?" },
            rect(pad + 9.0, y + 11.0, pad + 39.0, y + 41.0),
            &caption,
            p.cta_text,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.draw_text(
            if state.signed_in {
                &state.account_name
            } else {
                s.sign_in
            },
            rect(pad + 46.0, y + 9.0, acc_rc.right - 10.0, y + 27.0),
            &body_semi,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            if state.signed_in {
                &state.account_handle
            } else {
                s.account
            },
            rect(pad + 46.0, y + 26.0, acc_rc.right - 10.0, y + 44.0),
            &caption,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 66.0;

        // My Devices
        self.draw_text(
            s.my_devices,
            rect(pad + 8.0, y, pad + inner_w, y + 18.0),
            &caption,
            p.subtle,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 22.0;

        for dev in &state.my_devices {
            let selected = state.home_workspace == HomeWorkspace::DeviceDetail
                && state.selected_device_id == dev.id;
            let act = format!("device:{}", dev.id);
            let row_rc = rect(pad, y, pad + inner_w, y + 36.0);
            if selected {
                self.fill_rrect(row_rc, 7.0, p.surface_active, 1.0);
                self.stroke_rrect(row_rc, 7.0, p.border, 1.0, 1.0);
            } else if state.hovered_hit_id == act {
                self.fill_rrect(row_rc, 7.0, p.surface_hover, 1.0);
            }
            self.fill_circle(
                pad + 14.0,
                y + 18.0,
                3.6,
                if dev.online { p.online } else { p.subtle },
                1.0,
            );
            self.draw_text(
                &dev.name,
                rect(pad + 26.0, y + 3.0, row_rc.right - 34.0, y + 20.0),
                if selected { &small_semi } else { &small },
                if dev.online { p.ink } else { p.muted },
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_text(
                &dev.group_name,
                rect(pad + 26.0, y + 18.0, row_rc.right - 34.0, y + 33.0),
                &caption,
                p.subtle,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            let os_tag = match dev.platform.as_str() {
                "macos" => "Mac",
                "windows" => "Win",
                _ => "Lin",
            };
            self.draw_text(
                os_tag,
                rect(row_rc.right - 36.0, y + 8.0, row_rc.right - 8.0, y + 28.0),
                &caption,
                p.subtle,
                1.0,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            );
            self.add_hit(row_rc, act);
            y += 40.0;
        }

        y += 8.0;
        self.fill_rect(
            rect(pad + 4.0, y, pad + inner_w - 4.0, y + 1.0),
            p.border,
            1.0,
        );
        y += 12.0;

        // Nearby Devices
        self.draw_text(
            s.nearby_devices,
            rect(pad + 8.0, y, pad + inner_w, y + 18.0),
            &caption,
            p.subtle,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 22.0;

        if state.nearby_devices.is_empty() {
            self.draw_text(
                s.no_nearby_devices,
                rect(pad + 8.0, y, pad + inner_w, y + 20.0),
                &small,
                p.subtle,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            y += 26.0;
        } else {
            for dev in &state.nearby_devices {
                let selected = state.home_workspace == HomeWorkspace::DeviceDetail
                    && state.selected_device_id == dev.id;
                let act = format!("device:{}", dev.id);
                let row_rc = rect(pad, y, pad + inner_w, y + 36.0);
                if selected {
                    self.fill_rrect(row_rc, 7.0, p.surface_active, 1.0);
                    self.stroke_rrect(row_rc, 7.0, p.border, 1.0, 1.0);
                } else if state.hovered_hit_id == act {
                    self.fill_rrect(row_rc, 7.0, p.surface_hover, 1.0);
                }
                self.fill_circle(pad + 14.0, y + 18.0, 3.6, p.online, 1.0);
                self.draw_text(
                    &dev.name,
                    rect(pad + 26.0, y + 3.0, row_rc.right - 10.0, y + 20.0),
                    &small,
                    p.ink,
                    1.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
                self.draw_text(
                    &dev.address,
                    rect(pad + 26.0, y + 18.0, row_rc.right - 10.0, y + 33.0),
                    &mono_small,
                    p.subtle,
                    1.0,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
                self.add_hit(row_rc, act);
                y += 40.0;
            }
        }

        y += 8.0;
        self.fill_rect(
            rect(pad + 4.0, y, pad + inner_w - 4.0, y + 1.0),
            p.border,
            1.0,
        );
        y += 12.0;

        // Remote Navigation
        self.draw_text(
            s.remote_section,
            rect(pad + 8.0, y, pad + inner_w, y + 18.0),
            &caption,
            p.subtle,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 22.0;

        let navs = [
            (HomeWorkspace::Connect, "nav-connect", s.nav_connect, false),
            (
                HomeWorkspace::Share,
                "nav-share",
                s.nav_share,
                state.sharing_active,
            ),
            (
                HomeWorkspace::KvmSidecar,
                "nav-kvm-sidecar",
                s.nav_kvm_sidecar,
                state.soft_kvm_enabled || state.sidecar_active,
            ),
        ];
        for (ws, id, label, dot) in navs {
            let selected = state.home_workspace == ws;
            let row_rc = rect(pad, y, pad + inner_w, y + 34.0);
            if selected {
                self.fill_rrect(row_rc, 7.0, p.surface_active, 1.0);
                self.stroke_rrect(row_rc, 7.0, p.border, 1.0, 1.0);
            } else if state.hovered_hit_id == id {
                self.fill_rrect(row_rc, 7.0, p.surface_hover, 1.0);
            }
            self.draw_text(
                label,
                rect(pad + 12.0, y, row_rc.right - 24.0, y + 34.0),
                if selected { &body_semi } else { &body },
                if selected { p.ink } else { p.muted },
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            if dot {
                self.fill_circle(row_rc.right - 14.0, y + 17.0, 3.5, p.online, 1.0);
            }
            self.add_hit(row_rc, id);
            y += 38.0;
        }

        self.draw_text(
            "v0.4.4 · Pure Rust Win32 + DComp",
            rect(
                pad + 8.0,
                self.height_dip - 34.0,
                w - pad,
                self.height_dip - 12.0,
            ),
            &caption,
            p.subtle,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }

    fn draw_device_detail(
        &mut self,
        state: &AppState,
        p: Palette,
        x0: f32,
        y0: f32,
        w: f32,
        _h: f32,
    ) {
        let s = i18n::strings_for(state.locale);
        let Some(dev) = state.selected_device() else {
            self.draw_connect_workspace(state, p, x0, y0, w);
            return;
        };

        let title = self.formats.title.clone();
        let heading = self.formats.heading.clone();
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        let caption = self.formats.caption.clone();
        let mono = self.formats.mono.clone();

        let card_w = (w - 64.0).min(600.0);
        let cx = x0 + (w - card_w) * 0.5;
        let mut y = y0 + 36.0;

        self.draw_text(
            &dev.name,
            rect(cx, y, cx + card_w - 130.0, y + 28.0),
            &title,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let badge_rc = rect(cx + card_w - 116.0, y + 2.0, cx + card_w, y + 26.0);
        self.fill_rrect(badge_rc, 12.0, p.surface, 1.0);
        self.stroke_rrect(badge_rc, 12.0, p.border, 1.0, 1.0);
        self.fill_circle(
            badge_rc.left + 14.0,
            y + 14.0,
            3.6,
            if dev.online { p.online } else { p.subtle },
            1.0,
        );
        self.draw_text(
            if dev.sharing {
                s.status_sharing
            } else if dev.online {
                s.status_online
            } else {
                s.status_offline
            },
            rect(
                badge_rc.left + 24.0,
                badge_rc.top,
                badge_rc.right - 8.0,
                badge_rc.bottom,
            ),
            &caption,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 32.0;

        let meta = format!("{} · {} · {}", dev.platform, dev.address, dev.encoder);
        self.draw_text(
            &meta,
            rect(cx, y, cx + card_w, y + 20.0),
            &mono,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 30.0;

        // Screen Preview Card
        let prev_h = 236.0;
        let prev_rc = rect(cx, y, cx + card_w, y + prev_h);
        self.fill_rrect(
            prev_rc,
            12.0,
            if p.is_dark { 0x151924 } else { 0xEBF0F8 },
            1.0,
        );
        self.stroke_rrect(prev_rc, 12.0, p.border, 1.0, 1.0);

        let win1 = rect(cx + 28.0, y + 24.0, cx + card_w * 0.62, y + prev_h - 62.0);
        self.fill_rrect(win1, 8.0, if p.is_dark { 0x1E2433 } else { 0xFFFFFF }, 1.0);
        self.stroke_rrect(win1, 8.0, p.border, 1.0, 1.0);
        self.fill_rrect(
            rect(win1.left, win1.top, win1.right, win1.top + 22.0),
            8.0,
            if p.is_dark { 0x262E42 } else { 0xF1F4F9 },
            1.0,
        );
        self.fill_circle(win1.left + 12.0, win1.top + 11.0, 3.0, 0xEF4444, 1.0);
        self.fill_circle(win1.left + 22.0, win1.top + 11.0, 3.0, 0xF59E0B, 1.0);
        self.fill_circle(win1.left + 32.0, win1.top + 11.0, 3.0, 0x10B981, 1.0);
        for i in 0..6 {
            let ly = win1.top + 34.0 + i as f32 * 16.0;
            let lw = 85.0 + ((i * 47) % 140) as f32;
            self.fill_rrect(
                rect(
                    win1.left + 16.0,
                    ly,
                    (win1.left + 16.0 + lw).min(win1.right - 16.0),
                    ly + 7.0,
                ),
                3.5,
                if i % 3 == 0 {
                    p.accent
                } else if p.is_dark {
                    0x3A455F
                } else {
                    0xCBD5E1
                },
                0.72,
            );
        }

        let win2 = rect(
            cx + card_w * 0.56,
            y + 48.0,
            cx + card_w - 28.0,
            y + prev_h - 54.0,
        );
        self.fill_rrect(win2, 8.0, if p.is_dark { 0x11151E } else { 0x1E293B }, 1.0);
        self.stroke_rrect(
            win2,
            8.0,
            if p.is_dark { 0x2D3748 } else { 0x334155 },
            1.0,
            1.0,
        );
        for i in 0..5 {
            let ly = win2.top + 20.0 + i as f32 * 16.0;
            self.fill_rrect(
                rect(
                    win2.left + 14.0,
                    ly,
                    win2.right - 24.0 - ((i % 2) * 32) as f32,
                    ly + 6.0,
                ),
                3.0,
                if i == 0 { 0x30D158 } else { 0x94A3B8 },
                0.75,
            );
        }

        let pfoot = rect(
            cx + 1.0,
            y + prev_h - 46.0,
            cx + card_w - 1.0,
            y + prev_h - 1.0,
        );
        self.fill_rect(pfoot, p.canvas, 0.92);
        self.fill_rect(
            rect(pfoot.left, pfoot.top, pfoot.right, pfoot.top + 1.0),
            p.border,
            1.0,
        );
        self.draw_text(
            &dev.display_label,
            rect(cx + 16.0, pfoot.top, cx + card_w - 160.0, pfoot.bottom),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let cta_rc = rect(
            cx + card_w - 134.0,
            pfoot.top + 8.0,
            cx + card_w - 14.0,
            pfoot.bottom - 8.0,
        );
        self.fill_rrect(
            cta_rc,
            7.0,
            if state.hovered_hit_id == "connect-now" {
                p.cta_hover
            } else {
                p.cta_bg
            },
            1.0,
        );
        self.draw_text(
            if dev.online {
                s.connect_btn
            } else {
                s.wake_btn
            },
            cta_rc,
            &small_semi,
            p.cta_text,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(cta_rc, "connect-now");
        y += prev_h + 20.0;

        // Stream Quality Card
        let spec_card = rect(cx, y, cx + card_w, y + 142.0);
        self.fill_rrect(spec_card, 10.0, p.surface, 1.0);
        self.stroke_rrect(spec_card, 10.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.stream_quality,
            rect(cx + 18.0, y + 14.0, cx + card_w - 18.0, y + 34.0),
            &heading,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let cells = [
            (s.codec, dev.encoder.as_str()),
            (s.dynamic_range, s.opt_hdr),
            (s.frame_rate, "120 Hz · 360 Hz Ready"),
            (s.frame_pacing, s.low_latency),
        ];
        let col_w = (card_w - 48.0) * 0.5;
        for (i, (label, val)) in cells.iter().enumerate() {
            let col = (i % 2) as f32;
            let row = (i / 2) as f32;
            let cell_x = cx + 18.0 + col * (col_w + 12.0);
            let cell_y = y + 46.0 + row * 44.0;
            let cell_rc = rect(cell_x, cell_y, cell_x + col_w, cell_y + 36.0);
            self.fill_rrect(cell_rc, 7.0, p.canvas, 1.0);
            self.stroke_rrect(cell_rc, 7.0, p.border, 1.0, 1.0);
            self.draw_text(
                label,
                rect(cell_x + 12.0, cell_y, cell_x + col_w * 0.48, cell_y + 36.0),
                &caption,
                p.muted,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_text(
                val,
                rect(
                    cell_x + col_w * 0.45,
                    cell_y,
                    cell_x + col_w - 12.0,
                    cell_y + 36.0,
                ),
                &small_semi,
                p.ink,
                1.0,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            );
        }
        y += 160.0;

        if !dev.masked_code.is_empty() {
            let pair_rc = rect(cx, y, cx + card_w, y + 44.0);
            self.fill_rrect(pair_rc, 8.0, p.input_bg, 1.0);
            self.stroke_rrect(pair_rc, 8.0, p.border, 1.0, 1.0);
            self.draw_text(
                s.pairing_code,
                rect(cx + 16.0, y, cx + 140.0, y + 44.0),
                &small,
                p.muted,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_text(
                &dev.masked_code,
                rect(cx + 140.0, y, cx + card_w - 120.0, y + 44.0),
                &mono,
                p.ink,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            let copy_rc = rect(cx + card_w - 106.0, y + 8.0, cx + card_w - 12.0, y + 36.0);
            self.fill_rrect(copy_rc, 6.0, p.surface, 1.0);
            self.stroke_rrect(copy_rc, 6.0, p.border, 1.0, 1.0);
            self.draw_text(
                s.copy_address,
                copy_rc,
                &caption,
                p.ink,
                1.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
    }

    fn draw_connect_workspace(&mut self, state: &AppState, p: Palette, x0: f32, y0: f32, w: f32) {
        let s = i18n::strings_for(state.locale);
        let title = self.formats.title.clone();
        let heading = self.formats.heading.clone();
        let body_semi = self.formats.body_semi.clone();
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        let mono = self.formats.mono.clone();
        let mono_small = self.formats.mono_small.clone();

        let fw = (w - 64.0).min(480.0);
        let cx = x0 + (w - fw) * 0.5;
        let mut y = y0 + 44.0;

        self.draw_text(
            s.title_connect_to_device,
            rect(cx, y, cx + fw, y + 30.0),
            &title,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 46.0;

        for (label, value, ph) in [
            (
                s.host_address,
                state.connect_address.as_str(),
                "198.51.100.14:47821",
            ),
            (
                s.pairing_code,
                state.connect_code.as_str(),
                s.pairing_code_placeholder,
            ),
        ] {
            self.draw_text(
                label,
                rect(cx, y, cx + fw, y + 20.0),
                &small_semi,
                p.muted,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            y += 24.0;
            let box_rc = rect(cx, y, cx + fw, y + 38.0);
            self.fill_rrect(box_rc, 8.0, p.input_bg, 1.0);
            self.stroke_rrect(box_rc, 8.0, p.border, 1.0, 1.0);
            self.draw_text(
                if value.is_empty() { ph } else { value },
                rect(cx + 12.0, y, cx + fw - 12.0, y + 38.0),
                &mono,
                if value.is_empty() { p.subtle } else { p.ink },
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            y += 52.0;
        }

        let qcard = rect(cx, y, cx + fw, y + 132.0);
        self.fill_rrect(qcard, 10.0, p.surface, 1.0);
        self.stroke_rrect(qcard, 10.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.stream_quality,
            rect(cx + 16.0, y + 12.0, cx + fw - 16.0, y + 32.0),
            &heading,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            "HEVC / AV1 · HDR 10-bit · 120 Hz · Low latency",
            rect(cx + 16.0, y + 40.0, cx + fw - 16.0, y + 64.0),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            "DirectComposition Flip-Discard · Pure-Rust D3D11",
            rect(cx + 16.0, y + 72.0, cx + fw - 16.0, y + 96.0),
            &mono_small,
            p.subtle,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 152.0;

        let btn = rect(cx, y, cx + fw, y + 40.0);
        self.fill_rrect(
            btn,
            8.0,
            if state.hovered_hit_id == "connect-now" {
                p.cta_hover
            } else {
                p.cta_bg
            },
            1.0,
        );
        self.draw_text(
            s.connect_btn,
            btn,
            &body_semi,
            p.cta_text,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(btn, "connect-now");
    }

    fn draw_share_workspace(&mut self, state: &AppState, p: Palette, x0: f32, y0: f32, w: f32) {
        let s = i18n::strings_for(state.locale);
        let title = self.formats.title.clone();
        let heading = self.formats.heading.clone();
        let body_semi = self.formats.body_semi.clone();
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        let caption = self.formats.caption.clone();
        let mono = self.formats.mono.clone();
        let mono_small = self.formats.mono_small.clone();

        let fw = (w - 64.0).min(520.0);
        let cx = x0 + (w - fw) * 0.5;
        let mut y = y0 + 38.0;

        self.draw_text(
            s.title_share_this_device,
            rect(cx, y, cx + fw - 140.0, y + 30.0),
            &title,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        if state.service_status == ServiceStatus::Running {
            let pill = rect(cx + fw - 134.0, y + 3.0, cx + fw, y + 27.0);
            self.fill_rrect(pill, 12.0, p.surface, 1.0);
            self.stroke_rrect(pill, 12.0, p.border, 1.0, 1.0);
            self.fill_circle(pill.left + 12.0, y + 15.0, 3.5, p.online, 1.0);
            self.draw_text(
                s.service_managed_badge,
                rect(pill.left + 22.0, pill.top, pill.right - 8.0, pill.bottom),
                &caption,
                p.ink,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
        y += 34.0;
        self.draw_text(
            s.service_ready_hint,
            rect(cx, y, cx + fw, y + 22.0),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 36.0;

        let inv = rect(cx, y, cx + fw, y + 124.0);
        self.fill_rrect(inv, 10.0, p.surface, 1.0);
        self.stroke_rrect(inv, 10.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.invitation,
            rect(cx + 18.0, y + 14.0, cx + fw - 18.0, y + 34.0),
            &heading,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let ep = format!("{}:{}", state.share_ip, state.share_port);
        self.draw_text(
            &ep,
            rect(cx + 18.0, y + 46.0, cx + fw - 18.0, y + 70.0),
            &mono,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &state.share_masked_code,
            rect(cx + 18.0, y + 76.0, cx + fw - 18.0, y + 102.0),
            &mono,
            p.accent,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 142.0;

        let svc = rect(cx, y, cx + fw, y + 86.0);
        self.fill_rrect(svc, 10.0, p.canvas, 1.0);
        self.stroke_rrect(svc, 10.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.windows_service_title,
            rect(cx + 18.0, y + 14.0, cx + fw - 110.0, y + 34.0),
            &body_semi,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let svc_label = match state.service_status {
            ServiceStatus::Running => s.service_running,
            ServiceStatus::Stopped => s.service_stopped,
            ServiceStatus::NotInstalled => s.service_not_installed,
        };
        self.draw_text(
            svc_label,
            rect(cx + fw - 110.0, y + 14.0, cx + fw - 18.0, y + 34.0),
            &small_semi,
            if state.service_status == ServiceStatus::Running {
                p.online
            } else {
                p.muted
            },
            1.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );
        self.draw_text(
            r"RemotersService · \\.\pipe\remoters-service-ipc",
            rect(cx + 18.0, y + 46.0, cx + fw - 18.0, y + 68.0),
            &mono_small,
            p.subtle,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        y += 104.0;

        let btn = rect(cx, y, cx + fw, y + 40.0);
        self.fill_rrect(
            btn,
            8.0,
            if state.sharing_active {
                p.danger
            } else {
                p.cta_bg
            },
            1.0,
        );
        self.draw_text(
            if state.sharing_active {
                s.stop_sharing
            } else {
                s.start_sharing
            },
            btn,
            &body_semi,
            if state.sharing_active {
                0xFFFFFF
            } else {
                p.cta_text
            },
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(btn, "share-toggle");
    }

    fn draw_kvm_sidecar_workspace(
        &mut self,
        state: &AppState,
        p: Palette,
        x0: f32,
        y0: f32,
        w: f32,
    ) {
        let s = i18n::strings_for(state.locale);
        let heading = self.formats.heading.clone();
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        let caption = self.formats.caption.clone();
        let mono_small = self.formats.mono_small.clone();

        let fw = (w - 64.0).min(580.0);
        let cx = x0 + (w - fw) * 0.5;
        let mut y = y0 + 36.0;

        let sc = rect(cx, y, cx + fw, y + 186.0);
        self.fill_rrect(sc, 10.0, p.surface, 1.0);
        self.stroke_rrect(sc, 10.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.sidecar_title,
            rect(cx + 18.0, y + 16.0, cx + fw - 110.0, y + 38.0),
            &heading,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let sc_badge = rect(cx + fw - 96.0, y + 15.0, cx + fw - 18.0, y + 39.0);
        self.fill_rrect(sc_badge, 12.0, p.canvas, 1.0);
        self.stroke_rrect(sc_badge, 12.0, p.border, 1.0, 1.0);
        self.fill_circle(
            sc_badge.left + 12.0,
            y + 27.0,
            3.5,
            if state.sidecar_active {
                p.online
            } else {
                p.subtle
            },
            1.0,
        );
        self.draw_text(
            if state.sidecar_active {
                s.sidecar_active_badge
            } else {
                s.sidecar_ready_badge
            },
            rect(
                sc_badge.left + 20.0,
                sc_badge.top,
                sc_badge.right - 6.0,
                sc_badge.bottom,
            ),
            &caption,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            s.sidecar_subtitle,
            rect(cx + 18.0, y + 46.0, cx + fw - 18.0, y + 68.0),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let edges = [s.edge_left, s.edge_right, s.edge_top, s.edge_bottom];
        let seg_w = (fw - 54.0) / 4.0;
        for (i, label) in edges.iter().enumerate() {
            let ex = cx + 18.0 + i as f32 * (seg_w + 6.0);
            let er = rect(ex, y + 82.0, ex + seg_w, y + 112.0);
            let sel = i == state.sidecar_edge_idx;
            self.fill_rrect(er, 7.0, if sel { p.cta_bg } else { p.canvas }, 1.0);
            self.stroke_rrect(er, 7.0, if sel { p.cta_bg } else { p.border }, 1.0, 1.0);
            self.draw_text(
                label,
                er,
                &small_semi,
                if sel { p.cta_text } else { p.muted },
                1.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        let sc_btn = rect(cx + 18.0, y + 130.0, cx + 190.0, y + 166.0);
        self.fill_rrect(sc_btn, 8.0, p.cta_bg, 1.0);
        self.draw_text(
            s.sidecar_extend_btn,
            sc_btn,
            &small_semi,
            p.cta_text,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(sc_btn, "sidecar-toggle");
        y += 206.0;

        let kc = rect(cx, y, cx + fw, y + 170.0);
        self.fill_rrect(kc, 10.0, p.surface, 1.0);
        self.stroke_rrect(kc, 10.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.kvm_title,
            rect(cx + 18.0, y + 16.0, cx + fw - 110.0, y + 38.0),
            &heading,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            s.kvm_subtitle,
            rect(cx + 18.0, y + 46.0, cx + fw - 18.0, y + 68.0),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            "Studio Mac (Left)  ↔  This PC (Center)  ↔  Render Workstation (Right)",
            rect(cx + 18.0, y + 76.0, cx + fw - 18.0, y + 100.0),
            &mono_small,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let kbtn = rect(cx + 18.0, y + 114.0, cx + 190.0, y + 150.0);
        self.fill_rrect(
            kbtn,
            8.0,
            if state.soft_kvm_enabled {
                p.online
            } else {
                p.cta_bg
            },
            1.0,
        );
        self.draw_text(
            s.kvm_enable_btn,
            kbtn,
            &small_semi,
            if state.soft_kvm_enabled {
                0xFFFFFF
            } else {
                p.cta_text
            },
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(kbtn, "kvm-toggle");
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_session_workspace(
        &mut self,
        state: &AppState,
        sess: &SessionTab,
        p: Palette,
        x0: f32,
        y0: f32,
        w: f32,
        h: f32,
    ) {
        let hud = SessionHudPalette::from_palette(p);
        if sess.synthetic_backdrop {
            self.draw_synthetic_remote_desktop(sess, p, x0, y0, w, h);
        }
        if sess.stats_hud_pinned {
            self.draw_stats_hud(sess, hud, x0 + 14.0, y0 + 14.0);
        }
        if sess.coherence_enabled {
            self.draw_coherence_bar(state, sess, hud, x0, y0, w);
        }
        self.draw_control_center(state, sess, hud, x0, y0, w);
        if sess.replay.active {
            self.draw_replay_scrubber(state, sess, hud, x0, y0, w, h);
        }
        if sess.transfer.active {
            self.draw_transfer_toast(state, sess, hud, x0, y0, w, h);
        }
    }

    fn draw_synthetic_remote_desktop(
        &self,
        sess: &SessionTab,
        p: Palette,
        x0: f32,
        y0: f32,
        w: f32,
        h: f32,
    ) {
        let pad = 54.0;
        let ide = rect(x0 + pad, y0 + 72.0, x0 + w * 0.64, y0 + h - 88.0);
        self.fill_rrect(ide, 10.0, if p.is_dark { 0x161B26 } else { 0xFFFFFF }, 0.94);
        self.stroke_rrect(
            ide,
            10.0,
            if p.is_dark { 0x2A3244 } else { 0xD4DCE8 },
            1.0,
            1.0,
        );
        self.fill_rrect(
            rect(ide.left, ide.top, ide.right, ide.top + 32.0),
            10.0,
            if p.is_dark { 0x1E2534 } else { 0xF4F6FA },
            1.0,
        );
        self.fill_circle(ide.left + 16.0, ide.top + 16.0, 4.5, 0xEF4444, 1.0);
        self.fill_circle(ide.left + 32.0, ide.top + 16.0, 4.5, 0xF59E0B, 1.0);
        self.fill_circle(ide.left + 48.0, ide.top + 16.0, 4.5, 0x10B981, 1.0);
        self.draw_text(
            "video_layer.rs — Remote.rs Pure-Rust Windows Shell",
            rect(ide.left + 68.0, ide.top, ide.right - 16.0, ide.top + 32.0),
            &self.formats.small_semi,
            if p.is_dark { 0xCBD5E1 } else { 0x334155 },
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let code_lines = [
            "01  // Pure-Rust windows-rs DirectComposition Flip-Discard",
            "02  fn present_texture(&mut self, tex: &ID3D11Texture2D) -> bool {",
            "03      let fitted = aspect_fit_rect(src_w, src_h, vp.w, vp.h)?;",
            "04      match select_transfer_path(..., fitted, true, true) {",
            "05          TransferPath::CopyResource => {",
            "06              unsafe { self.context.CopyResource(&bb, tex) };",
            "07          }",
            "08          TransferPath::VideoProcessorBlt => {",
            "09              vctx.VideoProcessorBlt(vp, ov, 0, &[stream])?;",
            "10          }",
            "11      }",
        ];
        for (i, line) in code_lines.iter().enumerate() {
            let ly = ide.top + 48.0 + i as f32 * 24.0;
            if ly + 20.0 > ide.bottom - 14.0 {
                break;
            }
            let col = if i == 0 {
                0x64748B
            } else if i == 1 || i == 4 || i == 7 {
                p.accent
            } else if p.is_dark {
                0xE2E8F0
            } else {
                0x1E293B
            };
            self.draw_text(
                line,
                rect(ide.left + 20.0, ly, ide.right - 20.0, ly + 22.0),
                &self.formats.mono,
                col,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }

        let term_right = if sess.control_center_open {
            x0 + w - 332.0
        } else {
            x0 + w - pad
        };
        let term_left = (x0 + w * 0.50).min(term_right - 410.0);
        let term = rect(term_left, y0 + 210.0, term_right, y0 + h - 104.0);
        self.fill_rrect(term, 10.0, 0x0F131A, 0.96);
        self.stroke_rrect(term, 10.0, 0x263042, 1.0, 1.0);
        self.draw_text(
            "Terminal · Studio Mac (198.51.100.14)",
            rect(
                term.left + 16.0,
                term.top + 8.0,
                term.right - 16.0,
                term.top + 28.0,
            ),
            &self.formats.caption,
            0x94A3B8,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let term_lines = [
            "$ remoters --stats",
            "transport: QUIC 0-RTT · LAN direct · 2.9 ms RTT",
            "decoder:   D3D11 MFT HEVC 4:4:4 · 119.6 fps",
            "dcomp:     Flip-Discard MPO · 0 dropped frames",
            "static:    QOI+LZ4 lossless active (9.9x ratio)",
        ];
        for (i, line) in term_lines.iter().enumerate() {
            let ly = term.top + 42.0 + i as f32 * 24.0;
            if ly + 20.0 > term.bottom - 12.0 {
                break;
            }
            self.draw_text(
                line,
                rect(term.left + 16.0, ly, term.right - 16.0, ly + 22.0),
                &self.formats.mono_small,
                if i == 0 { 0x30D158 } else { 0xCBD5E1 },
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
    }

    fn draw_stats_hud(&self, sess: &SessionTab, hud: SessionHudPalette, x: f32, y: f32) {
        let rc = rect(x, y, x + 436.0, y + 32.0);
        self.fill_rrect_rgba(rc, 8.0, hud.stats_bg);
        self.stroke_rrect_rgba(rc, 8.0, hud.border, 1.0);
        self.fill_circle(x + 14.0, y + 16.0, 3.6, hud.online, 1.0);
        let line = format!(
            "{} · {}×{} · {:.1} FPS · {:.1} Mbps · {:.1} ms",
            sess.telemetry.codec,
            sess.telemetry.width,
            sess.telemetry.height,
            sess.telemetry.fps,
            sess.telemetry.video_mbps,
            sess.telemetry.e2e_ms
        );
        self.draw_text(
            &line,
            rect(x + 24.0, y, rc.right - 10.0, rc.bottom),
            &self.formats.mono_small,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }

    fn draw_control_center(
        &mut self,
        state: &AppState,
        sess: &SessionTab,
        hud: SessionHudPalette,
        x0: f32,
        y0: f32,
        w: f32,
    ) {
        let s = i18n::strings_for(state.locale);
        let body = self.formats.body.clone();
        let body_semi = self.formats.body_semi.clone();
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        let caption = self.formats.caption.clone();
        let mono_small = self.formats.mono_small.clone();

        let pill_y = y0 + 14.0;
        let pill_r = x0 + w - 14.0;

        let pill_rc = rect(pill_r - 36.0, pill_y, pill_r, pill_y + 32.0);
        self.fill_rrect_rgba(
            pill_rc,
            16.0,
            if state.hovered_hit_id == "session-menu-toggle" {
                hud.pill_hover
            } else {
                hud.pill_bg
            },
        );
        self.stroke_rrect_rgba(pill_rc, 16.0, hud.border, 1.0);
        self.draw_text(
            "⚙",
            pill_rc,
            &body,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(pill_rc, "session-menu-toggle");

        let mic_rc = rect(
            pill_rc.left - 42.0,
            pill_y,
            pill_rc.left - 6.0,
            pill_y + 32.0,
        );
        self.fill_rrect_rgba(
            mic_rc,
            16.0,
            if sess.mic_enabled {
                hud.pill_hover
            } else {
                hud.pill_bg
            },
        );
        self.stroke_rrect(
            mic_rc,
            16.0,
            if sess.mic_enabled {
                hud.online
            } else {
                hud.ink
            },
            1.0,
            if sess.mic_enabled { 1.0 } else { 0.22 },
        );
        self.draw_text(
            if sess.mic_enabled { "🎙" } else { "🔇" },
            mic_rc,
            &small,
            if sess.mic_enabled {
                hud.online
            } else {
                hud.ink
            },
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(mic_rc, "session-mic-toggle");

        if !sess.control_center_open {
            return;
        }

        let mw = 304.0;
        let mh = 342.0;
        let mx = pill_r - mw;
        let my = pill_y + 40.0;
        let card = rect(mx, my, mx + mw, my + mh);
        self.fill_rrect_rgba(card, 12.0, hud.menu_bg);
        self.stroke_rrect_rgba(card, 12.0, hud.border, 1.0);

        self.draw_text(
            &sess.title,
            rect(mx + 14.0, my + 12.0, mx + mw - 86.0, my + 32.0),
            &body_semi,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let live_b = rect(mx + mw - 78.0, my + 13.0, mx + mw - 14.0, my + 33.0);
        self.fill_rrect_rgba(live_b, 10.0, hud.badge_bg);
        self.fill_circle(live_b.left + 10.0, my + 23.0, 3.0, hud.online, 1.0);
        self.draw_text(
            s.live_label,
            rect(
                live_b.left + 16.0,
                live_b.top,
                live_b.right - 6.0,
                live_b.bottom,
            ),
            &caption,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let sub = format!(
            "{} · {} Hz · E2E {:.1} ms",
            sess.telemetry.codec, sess.telemetry.target_fps, sess.telemetry.e2e_ms
        );
        self.draw_text(
            &sub,
            rect(mx + 14.0, my + 32.0, mx + mw - 14.0, my + 48.0),
            &mono_small,
            hud.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.fill_rect(
            rect(mx + 12.0, my + 56.0, mx + mw - 12.0, my + 57.0),
            hud.ink,
            0.12,
        );

        let rows = [
            (
                "session-audio-toggle",
                s.audio_label,
                !sess.audio_muted,
                if sess.audio_muted {
                    s.muted_label
                } else {
                    s.on_label
                },
            ),
            (
                "session-mic-toggle",
                s.mic_label,
                sess.mic_enabled,
                if sess.mic_enabled {
                    s.live_label
                } else {
                    s.off_label
                },
            ),
            (
                "session-privacy-toggle",
                s.privacy_label,
                sess.privacy_screen,
                if sess.privacy_screen {
                    s.on_label
                } else {
                    s.off_label
                },
            ),
            (
                "session-static-rgb-toggle",
                s.static_rgb_label,
                sess.static_rgb_enabled,
                if sess.static_rgb_enabled {
                    s.on_label
                } else {
                    s.off_label
                },
            ),
            (
                "session-coherence-toggle",
                s.coherence_label,
                sess.coherence_enabled,
                if sess.coherence_enabled {
                    s.on_label
                } else {
                    s.off_label
                },
            ),
            (
                "session-replay-toggle",
                s.replay_label,
                sess.replay.active,
                if sess.replay.active {
                    s.replay_badge
                } else {
                    "60s"
                },
            ),
            (
                "session-stats-toggle",
                s.stats_label,
                sess.stats_hud_pinned,
                if sess.stats_hud_pinned {
                    s.on_label
                } else {
                    s.off_label
                },
            ),
        ];
        let mut ry = my + 64.0;
        for (id, label, active, state_txt) in rows {
            let rrc = rect(mx + 10.0, ry, mx + mw - 10.0, ry + 30.0);
            if state.hovered_hit_id == id {
                self.fill_rrect_rgba(rrc, 7.0, hud.row_hover);
            }
            self.draw_text(
                label,
                rect(rrc.left + 8.0, rrc.top, rrc.right - 74.0, rrc.bottom),
                &small,
                hud.ink,
                1.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            let st = rect(
                rrc.right - 66.0,
                rrc.top + 4.0,
                rrc.right - 8.0,
                rrc.bottom - 4.0,
            );
            self.fill_rrect_rgba(
                st,
                10.0,
                if active {
                    hud.badge_active_bg
                } else {
                    hud.badge_bg
                },
            );
            self.draw_text(
                state_txt,
                st,
                &caption,
                if active { hud.online } else { hud.muted },
                1.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
            self.add_hit(rrc, id);
            ry += 32.0;
        }

        self.fill_rect(
            rect(mx + 12.0, ry + 4.0, mx + mw - 12.0, ry + 5.0),
            hud.ink,
            0.12,
        );
        let disc = rect(mx + 12.0, ry + 12.0, mx + mw - 12.0, ry + 42.0);
        self.fill_rrect(disc, 8.0, hud.danger, 0.16);
        self.stroke_rrect(disc, 8.0, hud.danger, 1.0, 0.45);
        self.draw_text(
            s.disconnect_label,
            disc,
            &small_semi,
            hud.danger,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(disc, "session-disconnect");
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_replay_scrubber(
        &mut self,
        state: &AppState,
        sess: &SessionTab,
        hud: SessionHudPalette,
        x0: f32,
        y0: f32,
        w: f32,
        h: f32,
    ) {
        let s = i18n::strings_for(state.locale);
        let caption = self.formats.caption.clone();
        let mono_small = self.formats.mono_small.clone();

        let sw = (w - 40.0).min(540.0);
        let sh = 82.0;
        let sx = x0 + (w - sw) * 0.5;
        let sy = y0 + h - sh - 20.0;
        let card = rect(sx, sy, sx + sw, sy + sh);
        self.fill_rrect_rgba(card, 14.0, hud.menu_bg);
        self.stroke_rrect_rgba(card, 14.0, hud.border, 1.0);

        let badge = rect(sx + 14.0, sy + 12.0, sx + 142.0, sy + 36.0);
        self.fill_rrect(badge, 12.0, hud.amber, 0.18);
        self.stroke_rrect(badge, 12.0, hud.amber, 1.0, 0.45);
        self.fill_circle(badge.left + 12.0, sy + 24.0, 3.2, hud.amber, 1.0);
        let btxt = format!("{} -{:.1}s", s.replay_badge, sess.replay.behind_live_secs);
        self.draw_text(
            &btxt,
            rect(
                badge.left + 20.0,
                badge.top,
                badge.right - 6.0,
                badge.bottom,
            ),
            &mono_small,
            hud.amber,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let mid = sx + sw * 0.5;
        let back5 = rect(mid - 58.0, sy + 12.0, mid - 22.0, sy + 36.0);
        let play = rect(mid - 16.0, sy + 10.0, mid + 16.0, sy + 38.0);
        let fwd5 = rect(mid + 22.0, sy + 12.0, mid + 58.0, sy + 36.0);
        self.fill_rrect_rgba(back5, 12.0, hud.badge_bg);
        self.fill_rrect_rgba(play, 14.0, hud.badge_active_bg);
        self.fill_rrect_rgba(fwd5, 12.0, hud.badge_bg);
        self.draw_text(
            "-5s",
            back5,
            &caption,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.draw_text(
            if sess.replay.playing { "❚❚" } else { "▶" },
            play,
            &caption,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.draw_text(
            "+5s",
            fwd5,
            &caption,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(play, "replay-play-pause");

        let live_btn = rect(sx + sw - 74.0, sy + 12.0, sx + sw - 14.0, sy + 36.0);
        self.fill_rrect(live_btn, 12.0, hud.online, 1.0);
        self.draw_text(
            s.replay_return_live,
            live_btn,
            &caption,
            0xFFFFFF,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(live_btn, "replay-live");

        let save_btn = rect(
            live_btn.left - 84.0,
            sy + 12.0,
            live_btn.left - 8.0,
            sy + 36.0,
        );
        self.fill_rrect_rgba(save_btn, 12.0, hud.badge_bg);
        self.draw_text(
            s.replay_save_clip,
            save_btn,
            &caption,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let tr_l = sx + 48.0;
        let tr_r = sx + sw - 48.0;
        let tr_y = sy + 58.0;
        self.draw_text(
            "-60s",
            rect(sx + 12.0, tr_y - 8.0, tr_l - 4.0, tr_y + 10.0),
            &mono_small,
            hud.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            s.live_label,
            rect(tr_r + 6.0, tr_y - 8.0, sx + sw - 8.0, tr_y + 10.0),
            &mono_small,
            hud.online,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        self.fill_rrect_rgba(rect(tr_l, tr_y - 3.0, tr_r, tr_y + 3.0), 3.0, hud.track_bg);
        let fill_x = tr_l + (tr_r - tr_l) * sess.replay.progress.clamp(0.0, 1.0);
        self.fill_rrect(
            rect(tr_l, tr_y - 3.0, fill_x, tr_y + 3.0),
            3.0,
            hud.amber,
            1.0,
        );
        for &tick in &sess.replay.keyframe_ticks {
            let kx = tr_l + (tr_r - tr_l) * tick;
            self.fill_rect(
                rect(kx - 0.75, tr_y - 6.0, kx + 0.75, tr_y + 6.0),
                hud.ink,
                0.4,
            );
        }
        self.fill_circle(fill_x, tr_y, 7.0, hud.amber, 1.0);
        self.fill_circle(fill_x, tr_y, 3.0, 0xFFFFFF, 1.0);
    }

    fn draw_coherence_bar(
        &mut self,
        state: &AppState,
        sess: &SessionTab,
        hud: SessionHudPalette,
        x0: f32,
        y0: f32,
        w: f32,
    ) {
        let s = i18n::strings_for(state.locale);
        let small_semi = self.formats.small_semi.clone();
        let caption = self.formats.caption.clone();

        let bw = 390.0;
        let bx = x0 + (w - bw) * 0.5;
        let by = y0 + 14.0;
        let bar = rect(bx, by, bx + bw, by + 36.0);
        self.fill_rrect_rgba(bar, 18.0, hud.menu_bg);
        self.stroke_rrect_rgba(bar, 18.0, hud.border, 1.0);

        self.fill_circle(bx + 18.0, by + 18.0, 4.0, hud.accent, 1.0);
        let title = format!(
            "{} ({})",
            s.coherence_bar_title,
            sess.coherence_windows.len()
        );
        self.draw_text(
            &title,
            rect(bx + 28.0, by, bx + 185.0, by + 36.0),
            &small_semi,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let apps = rect(bx + 190.0, by + 5.0, bx + 284.0, by + 31.0);
        self.fill_rrect_rgba(apps, 13.0, hud.badge_bg);
        self.draw_text(
            s.coherence_apps_btn,
            apps,
            &caption,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let desk = rect(bx + 290.0, by + 5.0, bx + bw - 8.0, by + 31.0);
        self.fill_rrect_rgba(desk, 13.0, hud.badge_active_bg);
        self.draw_text(
            s.coherence_desktop_btn,
            desk,
            &caption,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(desk, "session-coherence-toggle");
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_transfer_toast(
        &self,
        state: &AppState,
        sess: &SessionTab,
        hud: SessionHudPalette,
        x0: f32,
        y0: f32,
        w: f32,
        h: f32,
    ) {
        let s = i18n::strings_for(state.locale);
        let tw = 310.0;
        let th = 72.0;
        let tx = x0 + w - tw - 18.0;
        let ty = y0 + h - th - 18.0;
        let card = rect(tx, ty, tx + tw, ty + th);
        self.fill_rrect_rgba(card, 10.0, hud.menu_bg);
        self.stroke_rrect_rgba(card, 10.0, hud.border, 1.0);

        self.draw_text(
            &sess.transfer.file_name,
            rect(tx + 14.0, ty + 10.0, tx + tw - 70.0, ty + 28.0),
            &self.formats.small_semi,
            hud.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            s.transfer_cancel,
            rect(tx + tw - 66.0, ty + 10.0, tx + tw - 12.0, ty + 28.0),
            &self.formats.caption,
            hud.danger,
            1.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );
        self.draw_text(
            &sess.transfer.detail,
            rect(tx + 14.0, ty + 28.0, tx + tw - 14.0, ty + 46.0),
            &self.formats.mono_small,
            hud.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let tr = rect(tx + 14.0, ty + 52.0, tx + tw - 14.0, ty + 58.0);
        self.fill_rrect_rgba(tr, 3.0, hud.track_bg);
        self.fill_rrect(
            rect(
                tr.left,
                tr.top,
                tr.left + (tr.right - tr.left) * sess.transfer.progress.clamp(0.0, 1.0),
                tr.bottom,
            ),
            3.0,
            hud.accent,
            1.0,
        );
    }

    fn draw_approval_modal(&mut self, state: &AppState, p: Palette) {
        let s = i18n::strings_for(state.locale);
        let req = &state.approval;
        let heading = self.formats.heading.clone();
        let small = self.formats.small.clone();
        let small_semi = self.formats.small_semi.clone();
        let mono_small = self.formats.mono_small.clone();

        self.fill_rect(
            rect(0.0, 0.0, self.width_dip, self.height_dip),
            if p.is_dark { 0x000000 } else { 0x09090B },
            if p.is_dark { 0.68 } else { 0.42 },
        );

        let mw = 440.0;
        let mh = 258.0;
        let mx = (self.width_dip - mw) * 0.5;
        let my = (self.height_dip - mh) * 0.5;
        let card = rect(mx, my, mx + mw, my + mh);
        self.fill_rrect(card, 12.0, p.canvas, 1.0);
        self.stroke_rrect(card, 12.0, p.border, 1.2, 1.0);

        self.draw_text(
            s.approval_title,
            rect(mx + 20.0, my + 18.0, mx + mw - 76.0, my + 42.0),
            &heading,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let cbadge = rect(mx + mw - 68.0, my + 18.0, mx + mw - 20.0, my + 42.0);
        self.fill_rrect(cbadge, 12.0, p.badge_amber_bg, 1.0);
        self.stroke_rrect(cbadge, 12.0, p.badge_amber_border, 1.0, 1.0);
        let secs = format!("{}s", req.remaining_secs);
        self.draw_text(
            &secs,
            cbadge,
            &mono_small,
            p.badge_amber_fg,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.draw_text(
            s.approval_subtitle,
            rect(mx + 20.0, my + 44.0, mx + mw - 20.0, my + 64.0),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let det = rect(mx + 20.0, my + 74.0, mx + mw - 20.0, my + 162.0);
        self.fill_rrect(det, 8.0, p.surface, 1.0);
        self.stroke_rrect(det, 8.0, p.border, 1.0, 1.0);

        self.draw_text(
            s.approval_requester,
            rect(
                det.left + 12.0,
                det.top + 8.0,
                det.left + 130.0,
                det.top + 32.0,
            ),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &req.requester,
            rect(
                det.left + 130.0,
                det.top + 8.0,
                det.right - 12.0,
                det.top + 32.0,
            ),
            &small_semi,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );

        self.draw_text(
            s.approval_source_ip,
            rect(
                det.left + 12.0,
                det.top + 34.0,
                det.left + 130.0,
                det.top + 58.0,
            ),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &req.source_ip,
            rect(
                det.left + 130.0,
                det.top + 34.0,
                det.right - 12.0,
                det.top + 58.0,
            ),
            &mono_small,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );

        self.draw_text(
            s.approval_access,
            rect(
                det.left + 12.0,
                det.top + 60.0,
                det.left + 130.0,
                det.top + 84.0,
            ),
            &small,
            p.muted,
            1.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            if req.view_only_requested {
                s.approval_allow_view
            } else {
                s.approval_allow_control
            },
            rect(
                det.left + 130.0,
                det.top + 60.0,
                det.right - 12.0,
                det.top + 84.0,
            ),
            &small_semi,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );

        let ratio = if req.total_secs > 0 {
            (req.remaining_secs as f32 / req.total_secs as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pbar = rect(mx + 20.0, my + 174.0, mx + mw - 20.0, my + 180.0);
        self.fill_rrect(pbar, 3.0, p.surface, 1.0);
        self.fill_rrect(
            rect(
                pbar.left,
                pbar.top,
                pbar.left + (pbar.right - pbar.left) * ratio,
                pbar.bottom,
            ),
            3.0,
            p.amber,
            1.0,
        );

        let by = my + 198.0;
        let deny_rc = rect(mx + 20.0, by, mx + 120.0, by + 38.0);
        self.fill_rrect(deny_rc, 8.0, p.danger_light, 1.0);
        self.stroke_rrect(deny_rc, 8.0, p.danger_border, 1.0, 1.0);
        self.draw_text(
            s.approval_deny,
            deny_rc,
            &small_semi,
            p.danger,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(deny_rc, "approval-deny");

        let view_rc = rect(mx + mw - 246.0, by, mx + mw - 142.0, by + 38.0);
        self.fill_rrect(view_rc, 8.0, p.surface, 1.0);
        self.stroke_rrect(view_rc, 8.0, p.border, 1.0, 1.0);
        self.draw_text(
            s.approval_allow_view,
            view_rc,
            &small_semi,
            p.ink,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(view_rc, "approval-view");

        let ctrl_rc = rect(mx + mw - 134.0, by, mx + mw - 20.0, by + 38.0);
        self.fill_rrect(ctrl_rc, 8.0, p.cta_bg, 1.0);
        self.draw_text(
            s.approval_allow_control,
            ctrl_rc,
            &small_semi,
            p.cta_text,
            1.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        self.add_hit(ctrl_rc, "approval-control");
    }
}

impl Drop for D2DRenderer {
    fn drop(&mut self) {
        unsafe {
            self.d2d_ctx.SetTarget(None);
        }
        {
            let _dc = self.dcomp_lock.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                let _ = self.ui_visual.SetContent(None);
                let _ = self.dcomp_device.Commit();
            }
        }
        self.target_bitmap = None;
        self.swapchain = None;
    }
}
