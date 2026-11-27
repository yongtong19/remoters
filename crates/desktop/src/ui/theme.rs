use gpui::{App, Window, WindowAppearance, px, rgb};
use gpui_component::{Icon, Theme, ThemeMode};
use remoters_core::session::CodecPreference;

use crate::{i18n, viewer::FramePacingMode};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Palette {
    pub canvas: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub surface_hover: u32,
    pub surface_active: u32,
    pub input_bg: u32,
    pub border: u32,
    pub ink: u32,
    pub muted: u32,
    pub subtle: u32,
    pub cta_bg: u32,
    pub cta_hover: u32,
    pub cta_active: u32,
    pub cta_text: u32,
    pub online: u32,
    pub danger: u32,
    pub danger_light: u32,
}

impl Palette {
    pub const LIGHT: Self = Self {
        canvas: 0xFFFFFF,
        sidebar: 0xF7F7F8,
        surface: 0xF4F4F6,
        surface_hover: 0xEBECEE,
        surface_active: 0xE4E5E9,
        input_bg: 0xFAFAFB,
        border: 0xEAECEF,
        ink: 0x18181B,
        muted: 0x71717A,
        subtle: 0xA1A1AA,
        cta_bg: 0x18181B,
        cta_hover: 0x27272A,
        cta_active: 0x3F3F46,
        cta_text: 0xFFFFFF,
        online: 0x10B981,
        danger: 0xDC2626,
        danger_light: 0xFEF2F2,
    };

    pub const DARK: Self = Self {
        canvas: 0x121316,
        sidebar: 0x0E0F12,
        surface: 0x1A1C21,
        surface_hover: 0x22252C,
        surface_active: 0x2A2E37,
        input_bg: 0x181A1F,
        border: 0x262930,
        ink: 0xF2F3F5,
        muted: 0x8B909A,
        subtle: 0x555A64,
        cta_bg: 0xFFFFFF,
        cta_hover: 0xE4E4E7,
        cta_active: 0xD4D4D8,
        cta_text: 0x111215,
        online: 0x30D158,
        danger: 0xF87171,
        danger_light: 0x2B1619,
    };

    pub const fn is_dark(self) -> bool {
        self.canvas == Self::DARK.canvas
    }

    pub const fn danger_border(self) -> u32 {
        if self.is_dark() { 0x5C232A } else { 0xFECACA }
    }

    pub const fn danger_hover(self) -> u32 {
        if self.is_dark() { 0xEF4444 } else { 0xB91C1C }
    }

    pub const fn danger_active(self) -> u32 {
        if self.is_dark() { 0xDC2626 } else { 0x991B1B }
    }
}

pub(crate) fn palette_for(appearance: WindowAppearance) -> Palette {
    match appearance {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Palette::DARK,
        _ => Palette::LIGHT,
    }
}

pub(crate) fn palette(window: &Window) -> Palette {
    palette_for(window.appearance())
}

// Decoupled always-dark session HUD tokens.
pub(super) const SESSION_BACKGROUND: u32 = 0x0A0C10;
pub(super) const SESSION_ACCENT: u32 = 0x1B4DFF;
pub(super) const SESSION_INK: u32 = 0xFFFFFF;
pub(super) const SESSION_ONLINE: u32 = 0x30D158;
pub(super) const SESSION_DANGER: u32 = 0xF87171;
pub(super) const SESSION_SUBTLE: u32 = 0x7B8698;

pub(super) const TITLEBAR_H: f32 = 40.0;
pub(super) const FULLSCREEN_BAR_H: f32 = 38.0;
pub(super) const PILL_W: f32 = 56.0;
pub(super) const PILL_H: f32 = 30.0;
pub(super) const CONTROL_MARGIN: f32 = 10.0;

pub const REFRESH_ICON_PATH: &str = "icons/refresh-cw.svg";
pub const REFRESH_CW_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/></svg>"#;

pub fn refresh_icon() -> Icon {
    Icon::empty().path(REFRESH_ICON_PATH)
}

pub(super) fn codec_options() -> [(&'static str, CodecPreference); 4] {
    [
        (i18n::tr().opt_auto, CodecPreference::Auto),
        ("AV1", CodecPreference::Av1),
        ("HEVC", CodecPreference::Hevc),
        ("H.264", CodecPreference::H264),
    ]
}

pub(super) fn dynamic_range_options() -> [(&'static str, bool); 2] {
    let s = i18n::tr();
    [(s.opt_sdr, false), (s.opt_hdr_10bit, true)]
}

pub(super) fn fps_options() -> [(&'static str, Option<u16>); 4] {
    [
        (i18n::tr().opt_auto, None),
        ("60", Some(60)),
        ("90", Some(90)),
        ("120 Hz", Some(120)),
    ]
}

pub(super) fn bitrate_options() -> [(&'static str, Option<u16>); 5] {
    [
        (i18n::tr().opt_auto, None),
        ("25", Some(25)),
        ("50", Some(50)),
        ("80", Some(80)),
        ("100 Mbps", Some(100)),
    ]
}

pub(super) fn frame_pacing_options() -> [(&'static str, FramePacingMode); 2] {
    let s = i18n::tr();
    [
        (s.low_latency, FramePacingMode::LowestLatency),
        (s.balanced, FramePacingMode::Balanced),
    ]
}

pub fn sync_theme(window: Option<&mut Window>, cx: &mut App) {
    let appearance = window
        .as_deref()
        .map(|w| w.appearance())
        .unwrap_or_else(|| cx.window_appearance());
    let dark = matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let p = palette_for(appearance);
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };

    Theme::change(mode, window, cx);
    let theme = Theme::global_mut(cx);
    theme.radius = px(8.);
    theme.font_size = px(13.);
    theme.mono_font_size = px(12.);
    theme.colors.background = rgb(p.canvas).into();
    theme.colors.foreground = rgb(p.ink).into();
    theme.colors.muted = rgb(p.surface).into();
    theme.colors.muted_foreground = rgb(p.muted).into();
    theme.colors.border = rgb(p.border).into();
    theme.colors.input = rgb(p.border).into();
    theme.colors.ring = rgb(p.cta_bg).into();
    theme.colors.caret = rgb(p.ink).into();
    theme.colors.primary = rgb(p.cta_bg).into();
    theme.colors.primary_hover = rgb(p.cta_hover).into();
    theme.colors.primary_active = rgb(p.cta_active).into();
    theme.colors.primary_foreground = rgb(p.cta_text).into();
    theme.colors.secondary = rgb(p.surface).into();
    theme.colors.secondary_hover = rgb(p.surface_hover).into();
    theme.colors.secondary_active = rgb(p.surface_active).into();
    theme.colors.secondary_foreground = rgb(p.ink).into();
    theme.colors.popover = rgb(p.canvas).into();
    theme.colors.popover_foreground = rgb(p.ink).into();
    theme.colors.list = rgb(p.canvas).into();
    theme.colors.list_hover = rgb(p.surface).into();
    theme.colors.list_active = rgb(p.surface_hover).into();
    theme.colors.list_active_border = rgb(p.border).into();
    theme.colors.selection = rgb(p.surface_hover).into();
    theme.colors.accent = rgb(p.surface_hover).into();
    theme.colors.accent_foreground = rgb(p.ink).into();
    theme.colors.danger = rgb(p.danger).into();
    theme.colors.danger_hover = rgb(p.danger_hover()).into();
    theme.colors.danger_active = rgb(p.danger_active()).into();
    theme.colors.danger_foreground = rgb(0xFFFFFF).into();
    theme.colors.title_bar = rgb(p.canvas).into();
    theme.colors.title_bar_border = rgb(p.border).into();
}

pub fn configure_theme(cx: &mut App) {
    sync_theme(None, cx);
}
