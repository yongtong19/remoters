use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU8, Ordering},
};

use gpui::{App, Window, WindowAppearance, px, rgb};
use gpui_component::{Icon, Theme, ThemeMode};
use remoters_core::session::CodecPreference;

use crate::{i18n, viewer::FramePacingMode};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub const fn resolve_dark(self, appearance: WindowAppearance) -> bool {
        match self {
            Self::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            Self::Light => false,
            Self::Dark => true,
        }
    }

    const fn to_raw(self) -> u8 {
        match self {
            Self::System => 1,
            Self::Light => 2,
            Self::Dark => 3,
        }
    }

    const fn from_raw(raw: u8) -> Self {
        match raw {
            2 => Self::Light,
            3 => Self::Dark,
            _ => Self::System,
        }
    }
}

static THEME_PREF: AtomicU8 = AtomicU8::new(0);

fn theme_config_path() -> Option<PathBuf> {
    i18n::app_config_dir().map(|dir| dir.join("theme"))
}

fn load_theme_from_path(path: &Path) -> Option<ThemePreference> {
    let content = fs::read_to_string(path).ok()?;
    ThemePreference::parse(&content)
}

fn save_theme_to_path(path: &Path, pref: ThemePreference) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, pref.as_str())
}

pub fn theme_preference() -> ThemePreference {
    let cached = THEME_PREF.load(Ordering::Acquire);
    if cached != 0 {
        return ThemePreference::from_raw(cached);
    }
    let loaded = theme_config_path()
        .as_deref()
        .and_then(load_theme_from_path)
        .unwrap_or(ThemePreference::System);
    let _ = THEME_PREF.compare_exchange(0, loaded.to_raw(), Ordering::AcqRel, Ordering::Acquire);
    ThemePreference::from_raw(THEME_PREF.load(Ordering::Acquire))
}

pub fn set_theme_preference(pref: ThemePreference, mut window: Option<&mut Window>, cx: &mut App) {
    THEME_PREF.store(pref.to_raw(), Ordering::Release);
    if let Some(path) = theme_config_path() {
        let _ = save_theme_to_path(&path, pref);
    }
    sync_theme(window.as_deref_mut(), cx);
    if let Some(window) = window {
        window.refresh();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
        canvas: 0x111111,
        sidebar: 0x0B0B0B,
        surface: 0x1A1A1A,
        surface_hover: 0x242424,
        surface_active: 0x2D2D2D,
        input_bg: 0x171717,
        border: 0x262626,
        ink: 0xF4F4F4,
        muted: 0x8E8E8E,
        subtle: 0x5C5C5C,
        cta_bg: 0xFFFFFF,
        cta_hover: 0xE5E5E5,
        cta_active: 0xD4D4D4,
        cta_text: 0x111111,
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
    if theme_preference().resolve_dark(appearance) {
        Palette::DARK
    } else {
        Palette::LIGHT
    }
}

pub(crate) fn palette(window: &Window) -> Palette {
    palette_for(window.appearance())
}

// Session video backdrop & adaptive HUD palettes.
pub(super) const SESSION_BACKGROUND: u32 = 0x000000;
pub(super) const SESSION_ACCENT: u32 = 0x1B4DFF;
pub(super) const SESSION_INK: u32 = 0xFFFFFF;
pub(super) const SESSION_ONLINE: u32 = 0x30D158;
pub(super) const SESSION_DANGER: u32 = 0xF87171;
pub(super) const SESSION_SUBTLE: u32 = 0x8E8E8E;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SessionHudPalette {
    pub is_dark: bool,
    pub menu_bg: u32,
    pub pill_bg: u32,
    pub pill_hover: u32,
    pub restore_idle_bg: u32,
    pub restore_hover_bg: u32,
    pub border: u32,
    pub border_hover: u32,
    pub divider: u32,
    pub track_bg: u32,
    pub row_hover: u32,
    pub badge_bg: u32,
    pub badge_active_bg: u32,
    pub badge_active_ink: u32,
    pub ink: u32,
    pub muted: u32,
    pub subtle: u32,
    pub shortcut: u32,
    pub accent: u32,
    pub accent_ink: u32,
    pub online: u32,
    pub danger: u32,
    pub danger_hover: u32,
    pub toast_err_bg: u32,
    pub toast_err_border: u32,
    pub toast_err_ink: u32,
    pub fs_strip: u32,
    pub fs_btn_bg: u32,
    pub fs_btn_hover: u32,
    pub base: Palette,
}

impl SessionHudPalette {
    pub const DARK: Self = Self {
        is_dark: true,
        menu_bg: 0x161616F0,
        pill_bg: 0x161616E6,
        pill_hover: 0x242424F2,
        restore_idle_bg: 0x161616B3,
        restore_hover_bg: 0x1E1E1EF2,
        border: 0xFFFFFF22,
        border_hover: 0xFFFFFF38,
        divider: 0xFFFFFF1A,
        track_bg: 0x0B0B0BB8,
        row_hover: 0xFFFFFF14,
        badge_bg: 0xFFFFFF12,
        badge_active_bg: 0xFFFFFF24,
        badge_active_ink: 0xFFFFFF,
        ink: 0xFFFFFF,
        muted: 0xFFFFFF99,
        subtle: 0xFFFFFF88,
        shortcut: 0xFFFFFF73,
        accent: 0x2E2E2E,
        accent_ink: 0xFFFFFF,
        online: 0x30D158,
        danger: 0xF87171,
        danger_hover: 0xC92A2A24,
        toast_err_bg: 0x2A1215E8,
        toast_err_border: 0xC92A2A66,
        toast_err_ink: 0xFCA5A5,
        fs_strip: 0xFFFFFF4D,
        fs_btn_bg: 0xFFFFFF14,
        fs_btn_hover: 0xFFFFFF24,
        base: Palette::DARK,
    };

    pub const LIGHT: Self = Self {
        is_dark: false,
        menu_bg: 0xFFFFFFF5,
        pill_bg: 0xFFFFFFEB,
        pill_hover: 0xF4F4F6F5,
        restore_idle_bg: 0xFFFFFFC8,
        restore_hover_bg: 0xFFFFFFF5,
        border: 0x18181B22,
        border_hover: 0x18181B38,
        divider: 0x18181B14,
        track_bg: 0xE8EAEFE6,
        row_hover: 0x18181B0D,
        badge_bg: 0x18181B10,
        badge_active_bg: 0x18181B1A,
        badge_active_ink: 0x18181B,
        ink: 0x18181B,
        muted: 0x52525BFF,
        subtle: 0x71717AFF,
        shortcut: 0x71717ACC,
        accent: 0x18181B,
        accent_ink: 0xFFFFFF,
        online: 0x10B981,
        danger: 0xDC2626,
        danger_hover: 0xDC262614,
        toast_err_bg: 0xFEF2F2F5,
        toast_err_border: 0xFECACAE6,
        toast_err_ink: 0xDC2626,
        fs_strip: 0x18181B4D,
        fs_btn_bg: 0x18181B0F,
        fs_btn_hover: 0x18181B1C,
        base: Palette::LIGHT,
    };

    pub(super) const fn from_palette(p: Palette) -> Self {
        if p.is_dark() { Self::DARK } else { Self::LIGHT }
    }
}

pub(super) const TITLEBAR_H: f32 = 40.0;
pub(super) const FULLSCREEN_BAR_H: f32 = 38.0;
pub(super) const PILL_W: f32 = 30.0;
pub(super) const PILL_H: f32 = 30.0;
pub(super) const PILL_DOCKED_W: f32 = 22.0;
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
    let dark = theme_preference().resolve_dark(appearance);
    let p = if dark { Palette::DARK } else { Palette::LIGHT };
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

#[cfg(test)]
mod tests {
    use gpui::WindowAppearance;

    use super::{
        Palette, SESSION_BACKGROUND, SessionHudPalette, ThemePreference, load_theme_from_path,
        save_theme_to_path,
    };

    fn assert_achromatic(rgb24: u32) {
        let r = (rgb24 >> 16) & 0xFF;
        let g = (rgb24 >> 8) & 0xFF;
        let b = rgb24 & 0xFF;
        assert_eq!(r, g);
        assert_eq!(g, b);
    }

    #[test]
    fn session_hud_palette_tracks_light_and_dark_themes() {
        let light = SessionHudPalette::from_palette(Palette::LIGHT);
        assert!(!light.is_dark);
        assert_eq!(light.base, Palette::LIGHT);
        assert_eq!(light.ink, Palette::LIGHT.ink);

        let dark = SessionHudPalette::from_palette(Palette::DARK);
        assert!(dark.is_dark);
        assert_eq!(dark.base, Palette::DARK);
        assert_eq!(dark.ink, SESSION_INK_EXPECTED);
        assert_eq!(SESSION_BACKGROUND, 0x000000);
        for color in [
            Palette::DARK.canvas,
            Palette::DARK.sidebar,
            Palette::DARK.surface,
            Palette::DARK.input_bg,
            Palette::DARK.border,
            dark.menu_bg >> 8,
            dark.pill_bg >> 8,
            dark.pill_hover >> 8,
            dark.track_bg >> 8,
        ] {
            assert_achromatic(color);
        }
    }

    const SESSION_INK_EXPECTED: u32 = 0xFFFFFF;

    #[test]
    fn resolves_dark_mode_across_system_light_and_dark_preferences() {
        assert!(!ThemePreference::System.resolve_dark(WindowAppearance::Light));
        assert!(ThemePreference::System.resolve_dark(WindowAppearance::Dark));
        assert!(ThemePreference::System.resolve_dark(WindowAppearance::VibrantDark));

        assert!(!ThemePreference::Light.resolve_dark(WindowAppearance::Dark));
        assert!(!ThemePreference::Light.resolve_dark(WindowAppearance::Light));

        assert!(ThemePreference::Dark.resolve_dark(WindowAppearance::Light));
        assert!(ThemePreference::Dark.resolve_dark(WindowAppearance::Dark));
    }

    #[test]
    fn parses_and_persists_theme_preference_round_trip() {
        assert_eq!(
            ThemePreference::parse("system"),
            Some(ThemePreference::System)
        );
        assert_eq!(
            ThemePreference::parse("AUTO"),
            Some(ThemePreference::System)
        );
        assert_eq!(
            ThemePreference::parse("Light"),
            Some(ThemePreference::Light)
        );
        assert_eq!(
            ThemePreference::parse(" dark\n"),
            Some(ThemePreference::Dark)
        );
        assert_eq!(ThemePreference::parse("invalid"), None);

        let temp_dir = std::env::temp_dir().join(format!(
            "remoters-theme-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = temp_dir.join("remoters").join("theme");
        save_theme_to_path(&path, ThemePreference::Dark).unwrap();
        assert_eq!(load_theme_from_path(&path), Some(ThemePreference::Dark));
        save_theme_to_path(&path, ThemePreference::Light).unwrap();
        assert_eq!(load_theme_from_path(&path), Some(ThemePreference::Light));
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
