use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::{Context, Result, bail};
use remoters_core::account::CONFIG_DIR_ENV;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const fn to_u32(self) -> u32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::System),
            1 => Some(Self::Light),
            2 => Some(Self::Dark),
            _ => None,
        }
    }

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
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Locale {
    #[default]
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "es")]
    Es,
    #[serde(rename = "fr")]
    Fr,
    #[serde(rename = "ja")]
    Ja,
    #[serde(rename = "ko")]
    Ko,
}

impl Locale {
    pub const ALL: [Self; 6] = [Self::En, Self::ZhCn, Self::Es, Self::Fr, Self::Ja, Self::Ko];

    pub const fn as_code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
            Self::Es => "es",
            Self::Fr => "fr",
            Self::Ja => "ja",
            Self::Ko => "ko",
        }
    }

    pub const fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::ZhCn => "简体中文",
            Self::Es => "Español",
            Self::Fr => "Français",
            Self::Ja => "日本語",
            Self::Ko => "한국어",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower == "c" || lower == "posix" || lower.starts_with("c.") {
            return None;
        }
        let primary = lower.split(['-', '_', '.', '@']).next().unwrap_or("");
        match primary {
            "en" => Some(Self::En),
            "zh" => Some(Self::ZhCn),
            "es" => Some(Self::Es),
            "fr" => Some(Self::Fr),
            "ja" => Some(Self::Ja),
            "ko" => Some(Self::Ko),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct LocaleInfo {
    pub code: &'static str,
    pub native_name: &'static str,
}

pub fn list_locales() -> Vec<LocaleInfo> {
    Locale::ALL
        .iter()
        .map(|loc| LocaleInfo {
            code: loc.as_code(),
            native_name: loc.native_name(),
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FramePacingMode {
    #[default]
    LowLatency,
    Balanced,
}

impl FramePacingMode {
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Balanced,
            _ => Self::LowLatency,
        }
    }

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::LowLatency => 0,
            Self::Balanced => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecPref {
    #[default]
    Auto,
    Av1,
    Hevc,
    H264,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineSettings {
    pub config_dir: String,
    pub locale: Locale,
    pub theme: ThemePreference,
    pub frame_pacing: FramePacingMode,
    pub codec_preference: CodecPref,
    pub hdr_enabled: bool,
    pub bitrate_mbps: Option<u16>,
    pub fps_cap: Option<u16>,
    pub static_rgb_enabled: bool,
    pub replay_preset_secs: u32,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            config_dir: String::new(),
            locale: Locale::En,
            theme: ThemePreference::System,
            frame_pacing: FramePacingMode::LowLatency,
            codec_preference: CodecPref::Auto,
            hdr_enabled: false,
            bitrate_mbps: None,
            fps_cap: None,
            static_rgb_enabled: true,
            replay_preset_secs: 0,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct EngineSettingsPatch {
    pub locale: Option<String>,
    pub theme: Option<String>,
    pub frame_pacing: Option<FramePacingMode>,
    pub codec_preference: Option<CodecPref>,
    pub hdr_enabled: Option<bool>,
    pub bitrate_mbps: Option<Option<u16>>,
    pub fps_cap: Option<Option<u16>>,
    pub static_rgb_enabled: Option<bool>,
    pub replay_preset_secs: Option<u32>,
}

pub struct SettingsStore {
    config_dir: PathBuf,
    state: Mutex<EngineSettings>,
}

impl SettingsStore {
    pub fn open(config_dir_override: Option<&Path>) -> Result<Self> {
        let config_dir = match config_dir_override {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
            _ => resolve_default_config_dir()?,
        };
        let mut settings = load_settings_from_dir(&config_dir);
        settings.config_dir = config_dir.to_string_lossy().into_owned();
        Ok(Self {
            config_dir,
            state: Mutex::new(settings),
        })
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn snapshot(&self) -> EngineSettings {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn locale(&self) -> Locale {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).locale
    }

    pub fn set_locale(&self, code: &str) -> Result<Locale> {
        let Some(locale) = Locale::parse(code) else {
            bail!("Unsupported locale code: {code}");
        };
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.locale = locale;
            persist_settings_to_dir(&self.config_dir, &guard)?;
        }
        Ok(locale)
    }

    pub fn theme(&self) -> ThemePreference {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).theme
    }

    pub fn set_theme(&self, theme: ThemePreference) -> Result<()> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.theme = theme;
        persist_settings_to_dir(&self.config_dir, &guard)
    }

    pub fn apply_patch(&self, patch: EngineSettingsPatch) -> Result<EngineSettings> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(locale_str) = patch.locale {
            let Some(loc) = Locale::parse(&locale_str) else {
                bail!("Unsupported locale code: {locale_str}");
            };
            guard.locale = loc;
        }
        if let Some(theme_str) = patch.theme {
            let Some(theme) = ThemePreference::parse(&theme_str) else {
                bail!("Unsupported theme preference: {theme_str}");
            };
            guard.theme = theme;
        }
        if let Some(pacing) = patch.frame_pacing {
            guard.frame_pacing = pacing;
        }
        if let Some(codec) = patch.codec_preference {
            guard.codec_preference = codec;
        }
        if let Some(hdr) = patch.hdr_enabled {
            guard.hdr_enabled = hdr;
        }
        if let Some(bitrate) = patch.bitrate_mbps {
            guard.bitrate_mbps = bitrate.map(|b| b.clamp(5, 150));
        }
        if let Some(fps) = patch.fps_cap {
            guard.fps_cap = fps.map(|f| f.clamp(30, 360));
        }
        if let Some(static_rgb) = patch.static_rgb_enabled {
            guard.static_rgb_enabled = static_rgb;
        }
        if let Some(replay_secs) = patch.replay_preset_secs {
            guard.replay_preset_secs = match replay_secs {
                0 => 0,
                1..=45 => 30,
                46..=90 => 60,
                91..=180 => 120,
                _ => 300,
            };
        }
        persist_settings_to_dir(&self.config_dir, &guard)?;
        Ok(guard.clone())
    }
}

pub fn resolve_default_config_dir() -> Result<PathBuf> {
    if let Some(raw) = std::env::var_os(CONFIG_DIR_ENV) {
        let trimmed = raw.to_string_lossy().trim().to_owned();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    remoters_core::account::app_config_dir()
}

fn load_settings_from_dir(dir: &Path) -> EngineSettings {
    let mut settings = fs::read_to_string(dir.join("desktop_settings.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<EngineSettings>(&raw).ok())
        .unwrap_or_default();

    // Compatibility with GPUI legacy plain-text `locale` and `theme` files.
    if let Ok(raw_locale) = fs::read_to_string(dir.join("locale"))
        && let Some(loc) = Locale::parse(&raw_locale)
    {
        settings.locale = loc;
    }
    if let Ok(raw_theme) = fs::read_to_string(dir.join("theme"))
        && let Some(theme) = ThemePreference::parse(&raw_theme)
    {
        settings.theme = theme;
    }
    settings
}

fn persist_settings_to_dir(dir: &Path, settings: &EngineSettings) -> Result<()> {
    fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create config directory {}", dir.display()))?;
    fs::write(dir.join("locale"), settings.locale.as_code())?;
    fs::write(dir.join("theme"), settings.theme.as_str())?;

    let json = serde_json::to_vec_pretty(settings)?;
    let target = dir.join("desktop_settings.json");
    let tmp = dir.join(format!("desktop_settings.json.tmp.{}", std::process::id()));
    fs::write(&tmp, json)?;
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}
