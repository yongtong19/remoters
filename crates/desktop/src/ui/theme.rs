use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU8, Ordering},
};

use gpui::{App, Window, WindowAppearance, px, rgb};
use gpui_component::{Icon, Theme, ThemeMode};
use remoters_core::session::CodecPreference;

use crate::{i18n, viewer::FramePacingMode};

pub use remoters_desktop_engine::settings::ThemePreference;

const fn theme_to_raw(pref: ThemePreference) -> u8 {
    match pref {
        ThemePreference::System => 1,
        ThemePreference::Light => 2,
        ThemePreference::Dark => 3,
    }
}

const fn theme_from_raw(raw: u8) -> ThemePreference {
    match raw {
        2 => ThemePreference::Light,
        3 => ThemePreference::Dark,
        _ => ThemePreference::System,
    }
}

const fn resolve_dark(pref: ThemePreference, appearance: WindowAppearance) -> bool {
    match pref {
        ThemePreference::System => matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
        ThemePreference::Light => false,
        ThemePreference::Dark => true,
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
        return theme_from_raw(cached);
    }
    let loaded = theme_config_path()
        .as_deref()
        .and_then(load_theme_from_path)
        .unwrap_or(ThemePreference::System);
    let _ =
        THEME_PREF.compare_exchange(0, theme_to_raw(loaded), Ordering::AcqRel, Ordering::Acquire);
    theme_from_raw(THEME_PREF.load(Ordering::Acquire))
}

pub fn set_theme_preference(pref: ThemePreference, mut window: Option<&mut Window>, cx: &mut App) {
    THEME_PREF.store(theme_to_raw(pref), Ordering::Release);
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
        muted: 0x52525B,
        subtle: 0x6E6E77,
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
        muted: 0xA1A1A1,
        subtle: 0x8A8A8A,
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
    if resolve_dark(theme_preference(), appearance) {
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
pub(super) const SESSION_DANGER: u32 = 0xF87171;
pub(super) const SESSION_SUBTLE: u32 = 0x8E8E8E;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SessionHudPalette {
    pub is_dark: bool,
    pub stats_bg: u32,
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
    pub base: Palette,
}

impl SessionHudPalette {
    pub const DARK: Self = Self {
        is_dark: true,
        stats_bg: 0x101010CC,
        menu_bg: 0x141414EB,
        pill_bg: 0x141414CC,
        pill_hover: 0x222222E0,
        restore_idle_bg: 0x141414A6,
        restore_hover_bg: 0x1E1E1EE0,
        border: 0xFFFFFF30,
        border_hover: 0xFFFFFF4C,
        divider: 0xFFFFFF1E,
        track_bg: 0x0A0A0AB8,
        row_hover: 0xFFFFFF18,
        badge_bg: 0xFFFFFF16,
        badge_active_bg: 0xFFFFFF2A,
        badge_active_ink: 0xFFFFFF,
        ink: 0xFFFFFF,
        muted: 0xFFFFFFC8,
        subtle: 0xFFFFFFB3,
        shortcut: 0xFFFFFF99,
        accent: 0x2E2E2E,
        accent_ink: 0xFFFFFF,
        online: 0x30D158,
        danger: 0xF87171,
        danger_hover: 0xC92A2A24,
        toast_err_bg: 0x2A1215E0,
        toast_err_border: 0xC92A2A77,
        toast_err_ink: 0xFCA5A5,
        base: Palette::DARK,
    };

    pub const LIGHT: Self = Self {
        is_dark: false,
        stats_bg: 0xFFFFFFE6,
        menu_bg: 0xFFFFFFF5,
        pill_bg: 0xFFFFFFEB,
        pill_hover: 0xF4F4F6F5,
        restore_idle_bg: 0xFFFFFFD9,
        restore_hover_bg: 0xFFFFFFF2,
        border: 0x18181B2E,
        border_hover: 0x18181B48,
        divider: 0x18181B18,
        track_bg: 0xE8EAEFD9,
        row_hover: 0x18181B10,
        badge_bg: 0x18181B14,
        badge_active_bg: 0x18181B20,
        badge_active_ink: 0x18181B,
        ink: 0x18181B,
        muted: 0x3F3F46FF,
        subtle: 0x52525BFF,
        shortcut: 0x52525BE0,
        accent: 0x18181B,
        accent_ink: 0xFFFFFF,
        online: 0x059669,
        danger: 0xB91C1C,
        danger_hover: 0xDC262618,
        toast_err_bg: 0xFEF2F2F2,
        toast_err_border: 0xFECACAF0,
        toast_err_ink: 0xB91C1C,
        base: Palette::LIGHT,
    };

    pub(super) const fn from_palette(p: Palette) -> Self {
        if p.is_dark() { Self::DARK } else { Self::LIGHT }
    }
}

pub(super) const TITLEBAR_H: f32 = 40.0;
pub(super) const PILL_W: f32 = 30.0;
pub(super) const PILL_H: f32 = 30.0;
pub(super) const PILL_DOCKED_W: f32 = 22.0;
pub(super) const CONTROL_MARGIN: f32 = 10.0;

pub const REFRESH_ICON_PATH: &str = "icons/refresh-cw.svg";
pub const REFRESH_CW_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/></svg>"#;

pub const APP_ICON_PNG_PATH: &str = "icons/remoters-app-64.png";
pub const APP_ICON_PNG_BYTES: &[u8] =
    include_bytes!("../../../../packaging/icons/hicolor/64x64/apps/remoters.png");

pub const BRAND_DUAL_SCREEN_PATH: &str = "icons/brand-dual-screen.svg";
pub const BRAND_DUAL_SCREEN_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 14H4a1.8 1.8 0 0 1-1.8-1.8V4.8A1.8 1.8 0 0 1 4 3h9.5a1.8 1.8 0 0 1 1.8 1.8V7.5" opacity="0.6"/><rect x="8.5" y="7.5" width="13.3" height="9.5" rx="2"/><path d="M15.15 17v3.2"/><path d="M12.2 20.4h5.9"/><path d="m12.3 10.2 1.9 2.05-1.9 2.05" opacity="0.55"/><path d="m15.6 10.2 1.9 2.05-1.9 2.05"/></svg>"#;

pub const OS_MACOS_ICON_PATH: &str = "icons/os-macos.svg";
pub const OS_MACOS_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor"><path d="M16.52 12.63c-.03-2.55 2.08-3.78 2.18-3.84-1.19-1.74-3.04-1.98-3.7-2.01-1.56-.16-3.07.93-3.86.93-.8 0-2.02-.91-3.33-.88-1.7.03-3.28 1-4.16 2.53-1.79 3.1-.46 7.68 1.27 10.19.86 1.23 1.87 2.6 3.2 2.55 1.29-.05 1.78-.83 3.34-.83 1.56 0 2 .83 3.35.8 1.39-.02 2.27-1.25 3.1-2.49.99-1.43 1.39-2.82 1.41-2.89-.03-.01-2.77-1.06-2.8-4.06ZM14 5.23c.7-.85 1.18-2.03 1.05-3.23-1.01.04-2.26.68-2.99 1.53-.65.74-1.23 1.95-1.08 3.1 1.14.09 2.31-.55 3.02-1.4Z"/></svg>"#;

pub const OS_WINDOWS_ICON_PATH: &str = "icons/os-windows.svg";
pub const OS_WINDOWS_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor"><path d="M3 4.5 11.2 3.3v7.9H3V4.5Zm9.4-1.4L21 2v9.2h-8.6V3.1ZM3 12.4h8.2v8.2L3 19.4v-7Zm9.4 0H21V22l-8.6-1.2v-8.4Z"/></svg>"#;

pub const OS_LINUX_ICON_PATH: &str = "icons/os-linux.svg";
pub const OS_LINUX_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor"><path d="M12 2.5c-2.6 0-4.2 1.9-4.2 4.7 0 1.4.4 2.5.4 2.5-.9 1.4-2.1 3.2-2.1 5.6 0 1.8.8 3.2 2.1 4.1-.4.4-.7.8-.7 1.3 0 .8.9 1.3 2.1 1.3 1 0 1.8-.3 2.4-.7.6.4 1.4.7 2.4.7 1.2 0 2.1-.5 2.1-1.3 0-.5-.3-.9-.7-1.3 1.3-.9 2.1-2.3 2.1-4.1 0-2.4-1.2-4.2-2.1-5.6 0 0 .4-1.1.4-2.5 0-2.8-1.6-4.7-4.2-4.7Zm-1.5 3.9a.75.75 0 1 1 0 1.5.75.75 0 0 1 0-1.5Zm3 0a.75.75 0 1 1 0 1.5.75.75 0 0 1 0-1.5ZM12 8.7c.9 0 1.7.4 1.7.9 0 .4-.8.9-1.7.9s-1.7-.5-1.7-.9c0-.5.8-.9 1.7-.9Zm0 3c1.9 0 3.3 1.7 3.3 4 0 1.9-1.3 3.2-3.3 3.2s-3.3-1.3-3.3-3.2c0-2.3 1.4-4 3.3-4Z"/></svg>"#;

pub const OS_ANDROID_ICON_PATH: &str = "icons/os-android.svg";
pub const OS_ANDROID_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor"><path d="M7.6 5.2 6.1 2.7a.55.55 0 1 1 .95-.55l1.56 2.68a8.9 8.9 0 0 1 6.78 0l1.56-2.68a.55.55 0 1 1 .95.55l-1.5 2.5A7.6 7.6 0 0 1 20 11.5v5.8a1.7 1.7 0 0 1-1.7 1.7H5.7A1.7 1.7 0 0 1 4 17.3v-5.8a7.6 7.6 0 0 1 3.6-6.3ZM9 8.7a.9.9 0 1 0 0 1.8.9.9 0 0 0 0-1.8Zm6 0a.9.9 0 1 0 0 1.8.9.9 0 0 0 0-1.8Z"/></svg>"#;

pub const OS_DESKTOP_ICON_PATH: &str = "icons/os-desktop.svg";
pub const OS_DESKTOP_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8"/><path d="M12 16v4"/></svg>"#;

pub const MIC_ICON_PATH: &str = "icons/mic.svg";
pub const MIC_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/><path d="M19 10v2a7 7 0 0 1-14 0v-2"/><line x1="12" x2="12" y1="19" y2="22"/></svg>"#;

pub const MIC_OFF_ICON_PATH: &str = "icons/mic-off.svg";
pub const MIC_OFF_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="2" x2="22" y1="2" y2="22"/><path d="M18.89 13.23A7.12 7.12 0 0 0 19 12v-2"/><path d="M5 10v2a7 7 0 0 0 12 5"/><path d="M15 9.34V5a3 3 0 0 0-5.68-1.33"/><path d="M9 9v3a3 3 0 0 0 5.12 2.12"/><line x1="12" x2="12" y1="19" y2="22"/></svg>"#;

pub const VOLUME_ICON_PATH: &str = "icons/volume-2.svg";
pub const VOLUME_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5 6 9H2v6h4l5 4V5Z"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>"#;

pub const VOLUME_OFF_ICON_PATH: &str = "icons/volume-x.svg";
pub const VOLUME_OFF_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5 6 9H2v6h4l5 4V5Z"/><line x1="22" x2="16" y1="9" y2="15"/><line x1="16" x2="22" y1="9" y2="15"/></svg>"#;

pub const DISCONNECT_ICON_PATH: &str = "icons/log-out.svg";
pub const DISCONNECT_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><polyline points="16 17 21 12 16 7"/><line x1="21" x2="9" y1="12" y2="12"/></svg>"#;

pub const POWER_ICON_PATH: &str = "icons/power.svg";
pub const POWER_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/></svg>"#;

pub const DOWNLOAD_ICON_PATH: &str = "icons/download.svg";
pub const DOWNLOAD_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" x2="12" y1="15" y2="3"/></svg>"#;

pub const REPLAY_REWIND_ICON_PATH: &str = "icons/replay-rewind.svg";
pub const REPLAY_REWIND_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l3 2"/></svg>"#;

pub const REPLAY_CLIP_ICON_PATH: &str = "icons/replay-clip.svg";
pub const REPLAY_CLIP_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M7 3v18"/><path d="M17 3v18"/><path d="M3 7.5h4"/><path d="M3 12h18"/><path d="M3 16.5h4"/><path d="M17 7.5h4"/><path d="M17 16.5h4"/></svg>"#;

pub const PLAY_ICON_PATH: &str = "icons/play.svg";
pub const PLAY_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><polygon points="6 4 20 12 6 20 6 4"/></svg>"#;

pub const PAUSE_ICON_PATH: &str = "icons/pause.svg";
pub const PAUSE_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="14" y="4" width="4" height="16" rx="1"/><rect x="6" y="4" width="4" height="16" rx="1"/></svg>"#;

pub const FOLDER_OPEN_ICON_PATH: &str = "icons/folder-open.svg";
pub const FOLDER_OPEN_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2"/></svg>"#;

pub const QR_CODE_ICON_PATH: &str = "icons/qr-code.svg";
pub const QR_CODE_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="5" height="5" x="3" y="3" rx="1"/><rect width="5" height="5" x="16" y="3" rx="1"/><rect width="5" height="5" x="3" y="16" rx="1"/><path d="M21 16h-3a2 2 0 0 0-2 2v3"/><path d="M21 21v.01"/><path d="M12 7v3a2 2 0 0 1-2 2H7"/><path d="M3 12h.01"/><path d="M12 3h.01"/><path d="M12 16v.01"/><path d="M16 12h1"/><path d="M21 12v.01"/><path d="M12 21v-1"/></svg>"#;

pub const UPLOAD_ICON_PATH: &str = "icons/upload.svg";
pub const UPLOAD_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" x2="12" y1="3" y2="15"/></svg>"#;

pub const CLIPBOARD_PASTE_ICON_PATH: &str = "icons/clipboard-paste.svg";
pub const CLIPBOARD_PASTE_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 2H9a1 1 0 0 0-1 1v2c0 .6.4 1 1 1h6c.6 0 1-.4 1-1V3c0-.6-.4-1-1-1Z"/><path d="M8 4H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2M16 4h2a2 2 0 0 1 2 2v2M11 14h10"/><path d="m17 10 4 4-4 4"/></svg>"#;

pub const CUSTOM_ICONS: &[(&str, &str)] = &[
    (REFRESH_ICON_PATH, REFRESH_CW_SVG),
    (BRAND_DUAL_SCREEN_PATH, BRAND_DUAL_SCREEN_SVG),
    (OS_MACOS_ICON_PATH, OS_MACOS_SVG),
    (OS_WINDOWS_ICON_PATH, OS_WINDOWS_SVG),
    (OS_LINUX_ICON_PATH, OS_LINUX_SVG),
    (OS_ANDROID_ICON_PATH, OS_ANDROID_SVG),
    (OS_DESKTOP_ICON_PATH, OS_DESKTOP_SVG),
    (MIC_ICON_PATH, MIC_SVG),
    (MIC_OFF_ICON_PATH, MIC_OFF_SVG),
    (VOLUME_ICON_PATH, VOLUME_SVG),
    (VOLUME_OFF_ICON_PATH, VOLUME_OFF_SVG),
    (DISCONNECT_ICON_PATH, DISCONNECT_SVG),
    (POWER_ICON_PATH, POWER_SVG),
    (DOWNLOAD_ICON_PATH, DOWNLOAD_SVG),
    (REPLAY_REWIND_ICON_PATH, REPLAY_REWIND_SVG),
    (REPLAY_CLIP_ICON_PATH, REPLAY_CLIP_SVG),
    (PLAY_ICON_PATH, PLAY_SVG),
    (PAUSE_ICON_PATH, PAUSE_SVG),
    (FOLDER_OPEN_ICON_PATH, FOLDER_OPEN_SVG),
    (QR_CODE_ICON_PATH, QR_CODE_SVG),
    (UPLOAD_ICON_PATH, UPLOAD_SVG),
    (CLIPBOARD_PASTE_ICON_PATH, CLIPBOARD_PASTE_SVG),
];

pub fn refresh_icon() -> Icon {
    Icon::empty().path(REFRESH_ICON_PATH)
}

pub fn power_icon() -> Icon {
    Icon::empty().path(POWER_ICON_PATH)
}

pub fn download_icon() -> Icon {
    Icon::empty().path(DOWNLOAD_ICON_PATH)
}

pub fn replay_rewind_icon() -> Icon {
    Icon::empty().path(REPLAY_REWIND_ICON_PATH)
}

pub fn replay_clip_icon() -> Icon {
    Icon::empty().path(REPLAY_CLIP_ICON_PATH)
}

pub fn play_icon() -> Icon {
    Icon::empty().path(PLAY_ICON_PATH)
}

pub fn pause_icon() -> Icon {
    Icon::empty().path(PAUSE_ICON_PATH)
}

pub fn folder_open_icon() -> Icon {
    Icon::empty().path(FOLDER_OPEN_ICON_PATH)
}

pub fn qr_code_icon() -> Icon {
    Icon::empty().path(QR_CODE_ICON_PATH)
}

pub fn upload_icon() -> Icon {
    Icon::empty().path(UPLOAD_ICON_PATH)
}

pub fn clipboard_paste_icon() -> Icon {
    Icon::empty().path(CLIPBOARD_PASTE_ICON_PATH)
}

pub fn mic_icon() -> Icon {
    Icon::empty().path(MIC_ICON_PATH)
}

pub fn mic_off_icon() -> Icon {
    Icon::empty().path(MIC_OFF_ICON_PATH)
}

pub fn volume_icon() -> Icon {
    Icon::empty().path(VOLUME_ICON_PATH)
}

pub fn volume_off_icon() -> Icon {
    Icon::empty().path(VOLUME_OFF_ICON_PATH)
}

pub fn disconnect_icon() -> Icon {
    Icon::empty().path(DISCONNECT_ICON_PATH)
}

#[allow(dead_code)]
pub fn brand_dual_screen_icon() -> Icon {
    Icon::empty().path(BRAND_DUAL_SCREEN_PATH)
}

pub fn os_icon_path(platform: &str) -> &'static str {
    let normalized = platform.trim().to_ascii_lowercase();
    if normalized.contains("mac") || normalized.contains("darwin") || normalized.contains("osx") {
        OS_MACOS_ICON_PATH
    } else if normalized.contains("win") {
        OS_WINDOWS_ICON_PATH
    } else if normalized.contains("linux")
        || normalized.contains("ubuntu")
        || normalized.contains("debian")
        || normalized.contains("fedora")
        || normalized.contains("arch")
        || normalized.contains("nixos")
    {
        OS_LINUX_ICON_PATH
    } else if normalized.contains("android") {
        OS_ANDROID_ICON_PATH
    } else {
        OS_DESKTOP_ICON_PATH
    }
}

pub fn os_icon(platform: &str) -> Icon {
    Icon::empty().path(os_icon_path(platform))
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

pub(super) fn fps_options() -> [(&'static str, Option<u16>); 7] {
    [
        (i18n::tr().opt_auto, None),
        ("30", Some(30)),
        ("60", Some(60)),
        ("120", Some(120)),
        ("160", Some(160)),
        ("240", Some(240)),
        ("320 Hz", Some(320)),
    ]
}

pub(super) fn bitrate_options() -> [(&'static str, Option<u16>); 6] {
    [
        (i18n::tr().opt_auto, None),
        ("25", Some(25)),
        ("50", Some(50)),
        ("80", Some(80)),
        ("100", Some(100)),
        ("150 Mbps", Some(150)),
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
    let dark = resolve_dark(theme_preference(), appearance);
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
    theme.colors.muted_foreground = rgb(if dark { 0x737373 } else { 0x94949E }).into();
    theme.colors.border = rgb(p.border).into();
    theme.colors.input = rgb(if dark { 0x3E3E3E } else { 0xC4C4CC }).into();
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
        OS_ANDROID_ICON_PATH, OS_DESKTOP_ICON_PATH, OS_LINUX_ICON_PATH, OS_MACOS_ICON_PATH,
        OS_WINDOWS_ICON_PATH, Palette, SESSION_BACKGROUND, SessionHudPalette, ThemePreference,
        load_theme_from_path, os_icon_path, resolve_dark, save_theme_to_path,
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
        assert!((light.stats_bg & 0xFF) < (light.menu_bg & 0xFF));

        let dark = SessionHudPalette::from_palette(Palette::DARK);
        assert!(dark.is_dark);
        assert_eq!(dark.base, Palette::DARK);
        assert_eq!(dark.ink, SESSION_INK_EXPECTED);
        assert_eq!(SESSION_BACKGROUND, 0x000000);
        assert!((dark.stats_bg & 0xFF) < (dark.menu_bg & 0xFF));
        for color in [
            Palette::DARK.canvas,
            Palette::DARK.sidebar,
            Palette::DARK.surface,
            Palette::DARK.input_bg,
            Palette::DARK.border,
            dark.stats_bg >> 8,
            dark.menu_bg >> 8,
            dark.pill_bg >> 8,
            dark.pill_hover >> 8,
            dark.track_bg >> 8,
        ] {
            assert_achromatic(color);
        }
    }

    fn relative_luminance(rgb24: u32) -> f64 {
        fn lin(channel: u32) -> f64 {
            let s = (channel as f64) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        let r = lin((rgb24 >> 16) & 0xFF);
        let g = lin((rgb24 >> 8) & 0xFF);
        let b = lin(rgb24 & 0xFF);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn contrast_ratio(fg: u32, bg: u32) -> f64 {
        let l1 = relative_luminance(fg);
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn composite_over_black(rgba32: u32) -> u32 {
        let a = ((rgba32 & 0xFF) as f64) / 255.0;
        let r = (((rgba32 >> 24) & 0xFF) as f64 * a).round() as u32;
        let g = (((rgba32 >> 16) & 0xFF) as f64 * a).round() as u32;
        let b = (((rgba32 >> 8) & 0xFF) as f64 * a).round() as u32;
        (r << 16) | (g << 8) | b
    }

    #[test]
    fn subtle_muted_and_light_hud_danger_meet_wcag_aa_contrast() {
        assert!(contrast_ratio(Palette::LIGHT.muted, Palette::LIGHT.sidebar) >= 4.5);
        assert!(contrast_ratio(Palette::LIGHT.subtle, Palette::LIGHT.sidebar) >= 4.5);
        assert!(contrast_ratio(Palette::DARK.muted, Palette::DARK.canvas) >= 4.5);
        assert!(contrast_ratio(Palette::DARK.subtle, Palette::DARK.canvas) >= 4.5);

        let light_hud_bg = composite_over_black(SessionHudPalette::LIGHT.menu_bg);
        assert!(contrast_ratio(SessionHudPalette::LIGHT.danger, light_hud_bg) >= 4.5);
        assert!(contrast_ratio(SessionHudPalette::LIGHT.ink, light_hud_bg) >= 7.0);
    }

    #[test]
    fn maps_platform_names_to_os_icons() {
        assert_eq!(os_icon_path("macOS"), OS_MACOS_ICON_PATH);
        assert_eq!(os_icon_path("Darwin"), OS_MACOS_ICON_PATH);
        assert_eq!(os_icon_path("Windows"), OS_WINDOWS_ICON_PATH);
        assert_eq!(os_icon_path("Windows 11"), OS_WINDOWS_ICON_PATH);
        assert_eq!(os_icon_path("Linux"), OS_LINUX_ICON_PATH);
        assert_eq!(os_icon_path("Ubuntu 24.04"), OS_LINUX_ICON_PATH);
        assert_eq!(os_icon_path("Android"), OS_ANDROID_ICON_PATH);
        assert_eq!(os_icon_path("FreeBSD"), OS_DESKTOP_ICON_PATH);
        assert_eq!(os_icon_path(""), OS_DESKTOP_ICON_PATH);
    }

    const SESSION_INK_EXPECTED: u32 = 0xFFFFFF;

    #[test]
    fn resolves_dark_mode_across_system_light_and_dark_preferences() {
        assert!(!resolve_dark(
            ThemePreference::System,
            WindowAppearance::Light
        ));
        assert!(resolve_dark(
            ThemePreference::System,
            WindowAppearance::Dark
        ));
        assert!(resolve_dark(
            ThemePreference::System,
            WindowAppearance::VibrantDark
        ));

        assert!(!resolve_dark(
            ThemePreference::Light,
            WindowAppearance::Dark
        ));
        assert!(!resolve_dark(
            ThemePreference::Light,
            WindowAppearance::Light
        ));

        assert!(resolve_dark(ThemePreference::Dark, WindowAppearance::Light));
        assert!(resolve_dark(ThemePreference::Dark, WindowAppearance::Dark));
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
