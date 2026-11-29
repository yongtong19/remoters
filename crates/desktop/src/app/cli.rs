use std::net::{Ipv4Addr, SocketAddrV4};

use anyhow::Result;
use gpui::{AssetSource, SharedString};

use crate::{
    platform::display::DisplaySource, sharing::HostControlMode, ui, viewer::FramePacingMode,
};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum EarlyCliAction {
    Version,
    Help,
}

pub(crate) fn version_text() -> String {
    format!("remoters {}", env!("CARGO_PKG_VERSION"))
}

pub(crate) fn help_text() -> String {
    format!(
        concat!(
            "remoters {}\n",
            "\n",
            "USAGE:\n",
            "  remoters [OPTIONS]\n",
            "\n",
            "OPTIONS:\n",
            "  -V, --version                     Print version information and exit\n",
            "  -h, --help                        Print this help message and exit\n",
            "      --share                       Start sharing the desktop immediately\n",
            "      --headless                    Run as a headless host without opening a GUI window\n",
            "      --view-only                   Disable remote keyboard/mouse input while sharing\n",
            "      --bind <ip[:port]>            Bind address for hosting (default port: 47821)\n",
            "      --display <primary|virtual>   Display source to share\n",
            "      --control-mode <mode>         Host control mode: collaborative | single\n",
            "      --privacy-screen              Blank local display(s) while remote viewers are connected\n",
            "      --connect <host:port>         Connect to a remote host on startup\n",
            "      --code <code>                 Pairing code used with --connect\n",
            "      --pacing <mode>               Frame pacing: low-latency | balanced\n",
            "      --bitrate <mbps>              Target video bitrate in Mbps (5-150)\n",
            "      --fps <fps>                   Target frame rate cap (30-360)\n",
            "      --account-server <url>        Account / Control Tower server URL\n",
            "      --config-dir <path>           Override configuration directory\n",
            "      --debug-log <path>            Write diagnostic logs to a file\n",
            "      --theme <system|light|dark>   Override UI theme preference\n",
        ),
        env!("CARGO_PKG_VERSION")
    )
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct StartupOptions {
    pub(crate) early_action: Option<EarlyCliAction>,
    pub(crate) share: bool,
    pub(crate) headless: bool,
    pub(crate) mcp_stdio: bool,
    pub(crate) mcp_readonly: bool,
    pub(crate) mcp_audit_log: Option<std::path::PathBuf>,
    pub(crate) view_only: bool,
    pub(crate) config_dir: Option<std::path::PathBuf>,
    #[allow(dead_code)]
    pub(crate) ipc_endpoint: Option<String>,
    #[allow(dead_code)]
    pub(crate) macos_daemon: bool,
    #[allow(dead_code)]
    pub(crate) macos_agent: bool,
    #[allow(dead_code)]
    pub(crate) macos_install_service: bool,
    #[allow(dead_code)]
    pub(crate) macos_uninstall_service: bool,
    #[allow(dead_code)]
    pub(crate) windows_service: bool,
    #[allow(dead_code)]
    pub(crate) windows_service_worker: bool,
    #[allow(dead_code)]
    pub(crate) windows_install_service: bool,
    #[allow(dead_code)]
    pub(crate) windows_uninstall_service: bool,
    #[allow(dead_code)]
    pub(crate) linux_service: bool,
    #[allow(dead_code)]
    pub(crate) linux_install_service: bool,
    #[allow(dead_code)]
    pub(crate) linux_uninstall_service: bool,
    #[allow(dead_code)]
    pub(crate) service_socket: Option<std::path::PathBuf>,
    #[allow(dead_code)]
    pub(crate) service_config: Option<std::path::PathBuf>,
    #[allow(dead_code)]
    pub(crate) source_app: Option<std::path::PathBuf>,
    #[allow(dead_code)]
    pub(crate) service_user: Option<String>,
    pub(crate) bind_ip: Option<Ipv4Addr>,
    pub(crate) bind_port: Option<u16>,
    pub(crate) display: Option<DisplaySource>,
    pub(crate) control_mode: HostControlMode,
    pub(crate) privacy_screen: bool,
    pub(crate) invite_file: Option<std::path::PathBuf>,
    pub(crate) account_server: Option<String>,
    pub(crate) debug_log: Option<std::path::PathBuf>,
    pub(crate) connect: Option<SocketAddrV4>,
    pub(crate) connect_code: Option<String>,
    pub(crate) pacing: Option<FramePacingMode>,
    pub(crate) bitrate_mbps: Option<u16>,
    pub(crate) fps_cap: Option<u16>,
    pub(crate) ui_fixture: Option<String>,
    pub(crate) theme_override: Option<ui::ThemePreference>,
}

impl StartupOptions {
    pub(crate) fn early_cli_action(&self) -> Option<EarlyCliAction> {
        self.early_action
    }

    pub(crate) fn from_args() -> Self {
        Self::from_iter(std::env::args().skip(1))
    }

    pub(crate) fn from_iter<I, S>(iter: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut options = Self::default();
        let mut args = iter.into_iter();
        while let Some(arg) = args.next() {
            let arg = arg.as_ref();
            match arg {
                "--version" | "-V" => {
                    options.early_action.get_or_insert(EarlyCliAction::Version);
                }
                "--help" | "-h" => {
                    options.early_action.get_or_insert(EarlyCliAction::Help);
                }
                "--share" => options.share = true,
                "--headless" => options.headless = true,
                "--mcp-stdio" => options.mcp_stdio = true,
                "--mcp-readonly" => options.mcp_readonly = true,
                "--mcp-audit-log" => {
                    options.mcp_audit_log = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                _ if arg.starts_with("--mcp-audit-log=") => {
                    options.mcp_audit_log = arg
                        .strip_prefix("--mcp-audit-log=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                "--view-only" => options.view_only = true,
                "--macos-daemon" => options.macos_daemon = true,
                "--macos-agent" => options.macos_agent = true,
                "--macos-install-service" => options.macos_install_service = true,
                "--macos-uninstall-service" => options.macos_uninstall_service = true,
                "--windows-service" => options.windows_service = true,
                "--windows-service-worker" => options.windows_service_worker = true,
                "--windows-install-service" => options.windows_install_service = true,
                "--windows-uninstall-service" => options.windows_uninstall_service = true,
                "--linux-service" => options.linux_service = true,
                "--linux-install-service" => options.linux_install_service = true,
                "--linux-uninstall-service" => options.linux_uninstall_service = true,
                "--privacy-screen" => options.privacy_screen = true,
                "--ipc-endpoint" => {
                    options.ipc_endpoint = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty());
                }
                _ if arg.starts_with("--ipc-endpoint=") => {
                    options.ipc_endpoint = arg
                        .strip_prefix("--ipc-endpoint=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                "--config-dir" => {
                    options.config_dir = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                _ if arg.starts_with("--config-dir=") => {
                    options.config_dir = arg
                        .strip_prefix("--config-dir=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                "--service-socket" => {
                    options.service_socket = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                _ if arg.starts_with("--service-socket=") => {
                    options.service_socket = arg
                        .strip_prefix("--service-socket=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                "--service-config" => {
                    options.service_config = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                _ if arg.starts_with("--service-config=") => {
                    options.service_config = arg
                        .strip_prefix("--service-config=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                "--source-app" => {
                    options.source_app = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                _ if arg.starts_with("--source-app=") => {
                    options.source_app = arg
                        .strip_prefix("--source-app=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(std::path::PathBuf::from);
                }
                "--user" => {
                    options.service_user = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty());
                }
                _ if arg.starts_with("--user=") => {
                    options.service_user = arg
                        .strip_prefix("--user=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                "--bind" => {
                    if let Some(value) = args.next() {
                        let value = value.as_ref();
                        if let Ok(addr) = value.parse::<SocketAddrV4>() {
                            options.bind_ip = Some(*addr.ip());
                            options.bind_port = Some(addr.port());
                        } else if let Ok(ip) = value.parse::<Ipv4Addr>() {
                            options.bind_ip = Some(ip);
                        }
                    }
                }
                "--display" => {
                    if let Some(value) = args.next() {
                        options.display = match value.as_ref() {
                            "primary" => Some(DisplaySource::Primary),
                            "virtual" => Some(DisplaySource::Virtual),
                            _ => None,
                        };
                    }
                }
                "--control-mode" => {
                    if let Some(value) = args.next() {
                        options.control_mode = match value.as_ref() {
                            "single" | "single-controller" => HostControlMode::SingleController,
                            "collaborative" | "simultaneous" => HostControlMode::Collaborative,
                            _ => options.control_mode,
                        };
                    }
                }
                "--invite-file" => {
                    options.invite_file = args.next().map(|v| std::path::PathBuf::from(v.as_ref()));
                }
                "--account-server" => {
                    options.account_server = args.next().map(|v| v.as_ref().to_owned());
                }
                _ if arg.starts_with("--account-server=") => {
                    options.account_server =
                        arg.strip_prefix("--account-server=").map(ToOwned::to_owned);
                }
                "--debug-log" => {
                    options.debug_log = args.next().map(|v| std::path::PathBuf::from(v.as_ref()));
                }
                _ if arg.starts_with("--debug-log=") => {
                    options.debug_log = arg
                        .strip_prefix("--debug-log=")
                        .map(std::path::PathBuf::from);
                }
                "--connect" => {
                    if let Some(value) = args.next() {
                        options.connect = remoters_core::network::endpoint(value.as_ref()).ok();
                    }
                }
                "--code" => {
                    options.connect_code = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty());
                }
                "--pacing" => {
                    if let Some(value) = args.next() {
                        options.pacing = match value.as_ref().to_ascii_lowercase().as_str() {
                            "low-latency" | "lowest-latency" | "low" => {
                                Some(FramePacingMode::LowestLatency)
                            }
                            "balanced" => Some(FramePacingMode::Balanced),
                            _ => options.pacing,
                        };
                    }
                }
                "--bitrate" => {
                    if let Some(value) = args.next()
                        && let Ok(mbps) = value.as_ref().parse::<u16>()
                    {
                        options.bitrate_mbps = Some(mbps.clamp(5, 150));
                    }
                }
                "--fps" => {
                    if let Some(value) = args.next()
                        && let Ok(fps) = value.as_ref().parse::<u16>()
                    {
                        options.fps_cap = Some(fps.clamp(30, remoters_core::video::MAX_FPS));
                    }
                }
                "--ui-fixture" => {
                    options.ui_fixture = args
                        .next()
                        .map(|v| v.as_ref().trim().to_owned())
                        .filter(|s| !s.is_empty());
                }
                _ if arg.starts_with("--ui-fixture=") => {
                    options.ui_fixture = arg
                        .strip_prefix("--ui-fixture=")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                "--theme" => {
                    if let Some(value) = args.next() {
                        options.theme_override = ui::ThemePreference::parse(value.as_ref());
                    }
                }
                _ if arg.starts_with("--theme=") => {
                    if let Some(value) = arg.strip_prefix("--theme=") {
                        options.theme_override = ui::ThemePreference::parse(value);
                    }
                }
                _ => {}
            }
        }
        options
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::{EarlyCliAction, StartupOptions, help_text, version_text};
    use crate::{platform::display::DisplaySource, sharing::HostControlMode};

    #[test]
    fn startup_options_parses_version_and_help_early_actions() {
        assert_eq!(
            StartupOptions::from_iter(["--version"]).early_cli_action(),
            Some(EarlyCliAction::Version)
        );
        assert_eq!(
            StartupOptions::from_iter(["-V"]).early_cli_action(),
            Some(EarlyCliAction::Version)
        );
        assert_eq!(
            StartupOptions::from_iter(["--help"]).early_cli_action(),
            Some(EarlyCliAction::Help)
        );
        assert_eq!(
            StartupOptions::from_iter(["-h"]).early_cli_action(),
            Some(EarlyCliAction::Help)
        );
        assert_eq!(
            StartupOptions::from_iter(["--code", "-V"]).early_cli_action(),
            None
        );
        assert_eq!(
            StartupOptions::from_iter(["--share"]).early_cli_action(),
            None
        );
        assert_eq!(
            version_text(),
            format!("remoters {}", env!("CARGO_PKG_VERSION"))
        );
        let help = help_text();
        assert!(help.contains(&version_text()));
        assert!(help.contains("--version"));
        assert!(help.contains("--help"));
        assert!(help.contains("--headless"));
    }

    #[test]
    fn startup_options_defaults_and_parses_privacy_screen_flag() {
        let defaults = StartupOptions::from_iter(std::iter::empty::<&str>());
        assert!(!defaults.share);
        assert!(!defaults.privacy_screen);
        assert_eq!(defaults.control_mode, HostControlMode::Collaborative);
        assert_eq!(defaults.display, None);

        let parsed = StartupOptions::from_iter([
            "--share",
            "--privacy-screen",
            "--display",
            "virtual",
            "--control-mode",
            "single",
            "--bind",
            "192.168.1.50:48000",
            "--debug-log=/tmp/remoters-host.log",
        ]);
        assert!(parsed.share);
        assert!(parsed.privacy_screen);
        assert_eq!(parsed.display, Some(DisplaySource::Virtual));
        assert_eq!(parsed.control_mode, HostControlMode::SingleController);
        assert_eq!(parsed.bind_ip, Some(Ipv4Addr::new(192, 168, 1, 50)));
        assert_eq!(parsed.bind_port, Some(48000));
        assert_eq!(
            parsed.debug_log,
            Some(std::path::PathBuf::from("/tmp/remoters-host.log"))
        );

        let connect = StartupOptions::from_iter([
            "--connect",
            "192.168.1.20:47821",
            "--code",
            "TESTCODE",
            "--pacing",
            "balanced",
            "--bitrate",
            "40",
            "--fps",
            "120",
        ]);
        assert_eq!(connect.connect, Some("192.168.1.20:47821".parse().unwrap()));
        assert_eq!(connect.connect_code.as_deref(), Some("TESTCODE"));
        assert_eq!(
            connect.pacing,
            Some(crate::viewer::FramePacingMode::Balanced)
        );
        assert_eq!(connect.bitrate_mbps, Some(40));
        assert_eq!(connect.fps_cap, Some(120));

        let service = StartupOptions::from_iter([
            "--headless",
            "--share",
            "--view-only",
            "--config-dir=/Library/Application Support/remoters",
            "--macos-daemon",
            "--macos-agent",
            "--macos-install-service",
            "--macos-uninstall-service",
            "--windows-service",
            "--windows-service-worker",
            "--windows-install-service",
            "--windows-uninstall-service",
            "--linux-service",
            "--linux-install-service",
            "--linux-uninstall-service",
            "--ipc-endpoint=/run/remoters/service.sock",
            "--service-socket",
            "/tmp/remoters-daemon.sock",
            "--service-config=/tmp/service.json",
            "--source-app",
            "/tmp/Remote.rs.app",
            "--user=alice",
        ]);
        assert!(service.headless);
        assert!(service.share);
        assert!(service.view_only);
        assert!(service.macos_daemon);
        assert!(service.macos_agent);
        assert!(service.macos_install_service);
        assert!(service.macos_uninstall_service);
        assert!(service.windows_service);
        assert!(service.windows_service_worker);
        assert!(service.windows_install_service);
        assert!(service.windows_uninstall_service);
        assert!(service.linux_service);
        assert!(service.linux_install_service);
        assert!(service.linux_uninstall_service);
        assert_eq!(
            service.ipc_endpoint.as_deref(),
            Some("/run/remoters/service.sock")
        );
        assert_eq!(
            service.config_dir,
            Some(std::path::PathBuf::from(
                "/Library/Application Support/remoters"
            ))
        );
        assert_eq!(
            service.service_socket,
            Some(std::path::PathBuf::from("/tmp/remoters-daemon.sock"))
        );
        assert_eq!(
            service.service_config,
            Some(std::path::PathBuf::from("/tmp/service.json"))
        );
        assert_eq!(
            service.source_app,
            Some(std::path::PathBuf::from("/tmp/Remote.rs.app"))
        );
        assert_eq!(service.service_user.as_deref(), Some("alice"));

        let mcp = StartupOptions::from_iter([
            "--mcp-stdio",
            "--mcp-readonly",
            "--mcp-audit-log=/tmp/remoters-mcp.jsonl",
        ]);
        assert!(mcp.mcp_stdio);
        assert!(mcp.mcp_readonly);
        assert_eq!(
            mcp.mcp_audit_log,
            Some(std::path::PathBuf::from("/tmp/remoters-mcp.jsonl"))
        );
    }
}

pub(crate) struct DesktopAssets;

impl AssetSource for DesktopAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if path == ui::APP_ICON_PNG_PATH {
            return Ok(Some(std::borrow::Cow::Borrowed(ui::APP_ICON_PNG_BYTES)));
        }
        if let Some((_, svg)) = ui::CUSTOM_ICONS
            .iter()
            .find(|(icon_path, _)| *icon_path == path)
        {
            return Ok(Some(std::borrow::Cow::Borrowed(svg.as_bytes())));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_component_assets::Assets.list(path)?;
        if path.is_empty() || path == "icons" {
            let app_icon: SharedString = ui::APP_ICON_PNG_PATH.into();
            if !items.contains(&app_icon) {
                items.push(app_icon);
            }
            for (icon_path, _) in ui::CUSTOM_ICONS {
                let custom: SharedString = (*icon_path).into();
                if !items.contains(&custom) {
                    items.push(custom);
                }
            }
        }
        Ok(items)
    }
}
