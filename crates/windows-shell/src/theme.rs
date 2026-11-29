use crate::cli::ThemeMode;

pub const TITLEBAR_HEIGHT_DIP: f32 = 40.0;
pub const SIDEBAR_WIDTH_DIP: f32 = 248.0;
pub const CAPTION_BUTTON_WIDTH_DIP: f32 = 46.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgb(hex: u32, alpha: f32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a: alpha,
        }
    }

    pub const fn rgba(hex_rgba: u32) -> Self {
        Self {
            r: ((hex_rgba >> 24) & 0xFF) as f32 / 255.0,
            g: ((hex_rgba >> 16) & 0xFF) as f32 / 255.0,
            b: ((hex_rgba >> 8) & 0xFF) as f32 / 255.0,
            a: (hex_rgba & 0xFF) as f32 / 255.0,
        }
    }
}

/// Exact palette parity with `crates/desktop/src/ui/theme.rs`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Palette {
    pub is_dark: bool,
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
    pub amber: u32,
    pub danger: u32,
    pub danger_light: u32,
    pub danger_border: u32,
    pub accent: u32,
    pub badge_amber_bg: u32,
    pub badge_amber_border: u32,
    pub badge_amber_fg: u32,
}

impl Palette {
    pub const LIGHT: Self = Self {
        is_dark: false,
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
        amber: 0xD97706,
        danger: 0xDC2626,
        danger_light: 0xFEF2F2,
        danger_border: 0xFECACA,
        accent: 0x1B4DFF,
        badge_amber_bg: 0xFEF3C7,
        badge_amber_border: 0xFDE68A,
        badge_amber_fg: 0xB45309,
    };

    pub const DARK: Self = Self {
        is_dark: true,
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
        amber: 0xF59E0B,
        danger: 0xF87171,
        danger_light: 0x2B1619,
        danger_border: 0x5C232A,
        accent: 0x3B82F6,
        badge_amber_bg: 0x2A1F0B,
        badge_amber_border: 0x52390D,
        badge_amber_fg: 0xFBBF24,
    };

    pub const fn for_mode(mode: ThemeMode, system_is_dark: bool) -> Self {
        match mode {
            ThemeMode::Light => Self::LIGHT,
            ThemeMode::Dark => Self::DARK,
            ThemeMode::System => {
                if system_is_dark {
                    Self::DARK
                } else {
                    Self::LIGHT
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionHudPalette {
    pub is_dark: bool,
    pub stats_bg: u32,
    pub menu_bg: u32,
    pub pill_bg: u32,
    pub pill_hover: u32,
    pub border: u32,
    pub divider: u32,
    pub track_bg: u32,
    pub row_hover: u32,
    pub badge_bg: u32,
    pub badge_active_bg: u32,
    pub ink: u32,
    pub muted: u32,
    pub subtle: u32,
    pub accent: u32,
    pub online: u32,
    pub amber: u32,
    pub danger: u32,
}

impl SessionHudPalette {
    pub const fn from_palette(p: Palette) -> Self {
        if p.is_dark {
            Self {
                is_dark: true,
                stats_bg: 0x101010D6,
                menu_bg: 0x141414F0,
                pill_bg: 0x141414D6,
                pill_hover: 0x222222EB,
                border: 0xFFFFFF30,
                divider: 0xFFFFFF1E,
                track_bg: 0xFFFFFF24,
                row_hover: 0xFFFFFF14,
                badge_bg: 0xFFFFFF16,
                badge_active_bg: 0xFFFFFF2A,
                ink: 0xF4F4F5,
                muted: 0xA1A1AA,
                subtle: 0x71717A,
                accent: 0x3B82F6,
                online: 0x30D158,
                amber: 0xF59E0B,
                danger: 0xF87171,
            }
        } else {
            Self {
                is_dark: false,
                stats_bg: 0xFFFFFFE8,
                menu_bg: 0xFFFFFFF5,
                pill_bg: 0xFFFFFFEB,
                pill_hover: 0xF4F4F6F5,
                border: 0x18181B22,
                divider: 0x18181B18,
                track_bg: 0x18181B1A,
                row_hover: 0x18181B0D,
                badge_bg: 0x18181B0F,
                badge_active_bg: 0x18181B1F,
                ink: 0x18181B,
                muted: 0x52525B,
                subtle: 0x71717A,
                accent: 0x1B4DFF,
                online: 0x10B981,
                amber: 0xD97706,
                danger: 0xDC2626,
            }
        }
    }
}

pub fn detect_system_dark_mode() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::{
            Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
            core::w,
        };
        let mut value: u32 = 1;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut size),
            )
        };
        if status.is_ok() {
            return value == 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_mode_resolves_exact_palettes() {
        assert!(!Palette::for_mode(ThemeMode::Light, true).is_dark);
        assert!(Palette::for_mode(ThemeMode::Dark, false).is_dark);
        assert!(Palette::for_mode(ThemeMode::System, true).is_dark);
        assert!(!Palette::for_mode(ThemeMode::System, false).is_dark);
        assert_eq!(Palette::LIGHT.canvas, 0xFFFFFF);
        assert_eq!(Palette::DARK.canvas, 0x111111);
    }
}
