#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LocaleId {
    #[default]
    En,
    ZhCn,
    Es,
    Fr,
    Ja,
    Ko,
}

impl LocaleId {
    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() || lower == "c" || lower == "posix" || lower.starts_with("c.") {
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
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CliOptions {
    pub ui_fixture: Option<String>,
    pub theme_override: Option<ThemeMode>,
    pub locale_override: Option<LocaleId>,
    pub config_dir: Option<String>,
    pub account_server: Option<String>,
    pub debug_log: Option<String>,
    pub service_config: Option<String>,
    pub ipc_endpoint: Option<String>,
    pub windows_service: bool,
    pub windows_service_worker: bool,
    pub windows_install_service: bool,
    pub windows_uninstall_service: bool,
    pub headless: bool,
    pub mcp_stdio: bool,
    pub share: bool,
    pub view_only: bool,
    pub privacy_screen: bool,
    pub bind: Option<String>,
    pub display: Option<String>,
    pub control_mode: Option<String>,
    pub connect: Option<String>,
    pub code: Option<String>,
    pub pacing: Option<String>,
    pub bitrate_mbps: Option<u16>,
    pub fps_cap: Option<u16>,
    pub show_help: bool,
    pub show_version: bool,
    pub window_width: u32,
    pub window_height: u32,
    pub exit_after_ms: u32,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            ui_fixture: None,
            theme_override: None,
            locale_override: None,
            config_dir: None,
            account_server: None,
            debug_log: None,
            service_config: None,
            ipc_endpoint: None,
            windows_service: false,
            windows_service_worker: false,
            windows_install_service: false,
            windows_uninstall_service: false,
            headless: false,
            mcp_stdio: false,
            share: false,
            view_only: false,
            privacy_screen: false,
            bind: None,
            display: None,
            control_mode: None,
            connect: None,
            code: None,
            pacing: None,
            bitrate_mbps: None,
            fps_cap: None,
            show_help: false,
            show_version: false,
            window_width: 1180,
            window_height: 760,
            exit_after_ms: 0,
        }
    }
}

impl CliOptions {
    pub fn is_non_gui_service_mode(&self) -> bool {
        self.windows_service
            || self.windows_service_worker
            || self.windows_install_service
            || self.windows_uninstall_service
            || self.headless
            || self.mcp_stdio
    }
}

fn parse_size_spec(raw: &str) -> Option<(u32, u32)> {
    let (lhs, rhs) = raw.split_once(['x', 'X'])?;
    let w: u32 = lhs.trim().parse().ok()?;
    let h: u32 = rhs.trim().parse().ok()?;
    if (480..=7680).contains(&w) && (360..=4320).contains(&h) {
        Some((w, h))
    } else {
        None
    }
}

pub fn parse_cli_args<S: AsRef<str>>(args: &[S]) -> CliOptions {
    let mut opts = CliOptions::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_ref();
        let take_value = |prefix: &str, idx: &mut usize| -> Option<String> {
            if arg == prefix && *idx + 1 < args.len() {
                *idx += 1;
                return Some(args[*idx].as_ref().to_owned());
            }
            arg.strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('='))
                .map(ToOwned::to_owned)
        };

        if let Some(val) = take_value("--ui-fixture", &mut i) {
            opts.ui_fixture = Some(val);
        } else if let Some(val) = take_value("--theme", &mut i) {
            opts.theme_override = ThemeMode::parse(&val);
        } else if let Some(val) = take_value("--locale", &mut i) {
            opts.locale_override = LocaleId::parse(&val);
        } else if let Some(val) = take_value("--config-dir", &mut i) {
            opts.config_dir = Some(val);
        } else if let Some(val) = take_value("--account-server", &mut i) {
            opts.account_server = Some(val);
        } else if let Some(val) = take_value("--debug-log", &mut i) {
            opts.debug_log = Some(val);
        } else if let Some(val) = take_value("--service-config", &mut i) {
            opts.service_config = Some(val);
        } else if let Some(val) = take_value("--ipc-endpoint", &mut i) {
            opts.ipc_endpoint = Some(val);
        } else if let Some(val) = take_value("--bind", &mut i) {
            opts.bind = Some(val);
        } else if let Some(val) = take_value("--display", &mut i) {
            opts.display = Some(val);
        } else if let Some(val) = take_value("--control-mode", &mut i) {
            opts.control_mode = Some(val);
        } else if let Some(val) = take_value("--connect", &mut i) {
            opts.connect = Some(val);
        } else if let Some(val) = take_value("--code", &mut i) {
            opts.code = Some(val);
        } else if let Some(val) = take_value("--pacing", &mut i) {
            opts.pacing = Some(val);
        } else if let Some(val) = take_value("--bitrate", &mut i) {
            if let Ok(mbps) = val.parse::<u16>() {
                opts.bitrate_mbps = Some(mbps.clamp(5, 150));
            }
        } else if let Some(val) = take_value("--fps", &mut i) {
            if let Ok(fps) = val.parse::<u16>() {
                opts.fps_cap = Some(fps.clamp(30, 360));
            }
        } else if let Some(val) = take_value("--window-size", &mut i) {
            if let Some((w, h)) = parse_size_spec(&val) {
                opts.window_width = w;
                opts.window_height = h;
            }
        } else if let Some(val) = take_value("--exit-after-ms", &mut i) {
            if let Ok(ms) = val.parse::<u32>() {
                opts.exit_after_ms = ms;
            }
        } else {
            match arg {
                "--windows-service" => opts.windows_service = true,
                "--windows-service-worker" => opts.windows_service_worker = true,
                "--windows-install-service" => opts.windows_install_service = true,
                "--windows-uninstall-service" => opts.windows_uninstall_service = true,
                "--headless" => opts.headless = true,
                "--mcp-stdio" => opts.mcp_stdio = true,
                "--share" => opts.share = true,
                "--view-only" => opts.view_only = true,
                "--privacy-screen" => opts.privacy_screen = true,
                "--help" | "-h" => opts.show_help = true,
                "--version" | "-V" => opts.show_version = true,
                _ => {}
            }
        }
        i += 1;
    }
    opts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture_theme_locale_size_and_service_flags() {
        let opts = parse_cli_args(&[
            "--ui-fixture",
            "session-menu",
            "--theme=dark",
            "--locale",
            "zh-CN",
            "--window-size=1280x800",
            "--exit-after-ms",
            "1500",
            "--windows-service",
        ]);
        assert_eq!(opts.ui_fixture.as_deref(), Some("session-menu"));
        assert_eq!(opts.theme_override, Some(ThemeMode::Dark));
        assert_eq!(opts.locale_override, Some(LocaleId::ZhCn));
        assert_eq!((opts.window_width, opts.window_height), (1280, 800));
        assert_eq!(opts.exit_after_ms, 1500);
        assert!(opts.is_non_gui_service_mode());
    }

    #[test]
    fn locale_and_theme_parsing_handles_variants() {
        assert_eq!(LocaleId::parse("zh_Hans_CN"), Some(LocaleId::ZhCn));
        assert_eq!(LocaleId::parse("en-US"), Some(LocaleId::En));
        assert_eq!(LocaleId::parse("POSIX"), None);
        assert_eq!(ThemeMode::parse("LIGHT"), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::parse("auto"), Some(ThemeMode::System));
    }
}
