use std::net::{Ipv4Addr, SocketAddrV4};

use serde::{Deserialize, Serialize};

use crate::{
    platform::display::DisplaySource,
    settings::{FramePacingMode, ThemePreference},
    sharing::HostControlMode,
    viewer_session::FramePacingMode as SessionFramePacingMode,
};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum EarlyCliAction {
    Version,
    Help,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct StartupOptions {
    pub early_action: Option<EarlyCliAction>,
    pub share: bool,
    pub headless: bool,
    pub mcp_stdio: bool,
    pub mcp_readonly: bool,
    pub mcp_audit_log: Option<std::path::PathBuf>,
    pub view_only: bool,
    pub config_dir: Option<std::path::PathBuf>,
    pub ipc_endpoint: Option<String>,
    pub macos_daemon: bool,
    pub macos_agent: bool,
    pub macos_install_service: bool,
    pub macos_uninstall_service: bool,
    pub windows_service: bool,
    pub windows_service_worker: bool,
    pub windows_install_service: bool,
    pub windows_uninstall_service: bool,
    pub linux_service: bool,
    pub linux_install_service: bool,
    pub linux_uninstall_service: bool,
    pub service_socket: Option<std::path::PathBuf>,
    pub service_config: Option<std::path::PathBuf>,
    pub source_app: Option<std::path::PathBuf>,
    pub service_user: Option<String>,
    pub bind_ip: Option<Ipv4Addr>,
    pub bind_port: Option<u16>,
    pub display: Option<DisplaySource>,
    pub control_mode: HostControlMode,
    pub privacy_screen: bool,
    pub invite_file: Option<std::path::PathBuf>,
    pub account_server: Option<String>,
    pub debug_log: Option<std::path::PathBuf>,
    pub connect: Option<SocketAddrV4>,
    pub connect_code: Option<String>,
    pub pacing: Option<SessionFramePacingMode>,
    pub bitrate_mbps: Option<u16>,
    pub fps_cap: Option<u16>,
    pub ui_fixture: Option<String>,
    pub theme_override: Option<ThemePreference>,
}

impl StartupOptions {
    pub fn early_cli_action(&self) -> Option<EarlyCliAction> {
        self.early_action
    }

    pub fn from_args() -> Self {
        Self::from_iter(std::env::args().skip(1))
    }

    pub fn from_iter<I, S>(iter: I) -> Self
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
                            "low-latency" | "low_latency" | "lowest-latency" | "low" => {
                                Some(SessionFramePacingMode::LowestLatency)
                            }
                            "balanced" => Some(SessionFramePacingMode::Balanced),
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
                        options.theme_override = ThemePreference::parse(value.as_ref());
                    }
                }
                _ if arg.starts_with("--theme=") => {
                    if let Some(value) = arg.strip_prefix("--theme=") {
                        options.theme_override = ThemePreference::parse(value);
                    }
                }
                _ => {}
            }
        }
        options
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliAction {
    #[default]
    None,
    Version,
    Help,
    MacosDaemon,
    MacosAgent,
    MacosInstallService,
    MacosUninstallService,
    WindowsService,
    WindowsServiceWorker,
    WindowsInstallService,
    WindowsUninstallService,
    LinuxService,
    LinuxInstallService,
    LinuxUninstallService,
    Headless,
    McpStdio,
    VirtualDisplayWorker,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ParsedCliArgs {
    pub action: CliAction,
    pub share: bool,
    pub view_only: bool,
    pub privacy_screen: bool,
    pub mcp_readonly: bool,
    pub mcp_audit_log: Option<String>,
    pub config_dir: Option<String>,
    pub ipc_endpoint: Option<String>,
    pub service_socket: Option<String>,
    pub service_config: Option<String>,
    pub source_app: Option<String>,
    pub service_user: Option<String>,
    pub bind: Option<String>,
    pub display: Option<String>,
    pub control_mode: String,
    pub invite_file: Option<String>,
    pub account_server: Option<String>,
    pub debug_log: Option<String>,
    pub connect: Option<String>,
    pub code: Option<String>,
    pub pacing: Option<FramePacingMode>,
    pub bitrate_mbps: Option<u16>,
    pub fps_cap: Option<u16>,
    pub ui_fixture: Option<String>,
    pub theme_override: Option<ThemePreference>,
}

pub fn version_text() -> String {
    format!("remoters {}", env!("CARGO_PKG_VERSION"))
}

pub fn help_text() -> String {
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
            "      --ui-fixture <name>           Launch UI fixture state for visual verification\n",
        ),
        env!("CARGO_PKG_VERSION")
    )
}

pub fn parse_cli_args<I, S>(iter: I) -> ParsedCliArgs
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut parsed = ParsedCliArgs {
        control_mode: "collaborative".to_owned(),
        ..ParsedCliArgs::default()
    };
    let mut args = iter.into_iter();
    while let Some(arg_raw) = args.next() {
        let arg = arg_raw.as_ref();
        let next_val = |args: &mut I::IntoIter| -> Option<String> {
            args.next()
                .map(|v| v.as_ref().trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let split_eq = |prefix: &str| -> Option<String> {
            arg.strip_prefix(prefix)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        };

        match arg {
            "-V" | "--version" => parsed.action = CliAction::Version,
            "-h" | "--help" => parsed.action = CliAction::Help,
            "--virtual-display-worker" => parsed.action = CliAction::VirtualDisplayWorker,
            "--macos-daemon" => parsed.action = CliAction::MacosDaemon,
            "--macos-agent" => parsed.action = CliAction::MacosAgent,
            "--macos-install-service" => parsed.action = CliAction::MacosInstallService,
            "--macos-uninstall-service" => parsed.action = CliAction::MacosUninstallService,
            "--windows-service" => parsed.action = CliAction::WindowsService,
            "--windows-service-worker" => parsed.action = CliAction::WindowsServiceWorker,
            "--windows-install-service" => parsed.action = CliAction::WindowsInstallService,
            "--windows-uninstall-service" => parsed.action = CliAction::WindowsUninstallService,
            "--linux-service" => parsed.action = CliAction::LinuxService,
            "--linux-install-service" => parsed.action = CliAction::LinuxInstallService,
            "--linux-uninstall-service" => parsed.action = CliAction::LinuxUninstallService,
            "--headless" => parsed.action = CliAction::Headless,
            "--mcp-stdio" => parsed.action = CliAction::McpStdio,
            "--mcp-readonly" => parsed.mcp_readonly = true,
            "--share" => parsed.share = true,
            "--view-only" => parsed.view_only = true,
            "--privacy-screen" => parsed.privacy_screen = true,
            "--config-dir" => parsed.config_dir = next_val(&mut args),
            _ if arg.starts_with("--config-dir=") => parsed.config_dir = split_eq("--config-dir="),
            "--ipc-endpoint" => parsed.ipc_endpoint = next_val(&mut args),
            _ if arg.starts_with("--ipc-endpoint=") => {
                parsed.ipc_endpoint = split_eq("--ipc-endpoint=");
            }
            "--service-socket" => parsed.service_socket = next_val(&mut args),
            _ if arg.starts_with("--service-socket=") => {
                parsed.service_socket = split_eq("--service-socket=");
            }
            "--service-config" => parsed.service_config = next_val(&mut args),
            _ if arg.starts_with("--service-config=") => {
                parsed.service_config = split_eq("--service-config=");
            }
            "--source-app" => parsed.source_app = next_val(&mut args),
            _ if arg.starts_with("--source-app=") => parsed.source_app = split_eq("--source-app="),
            "--user" => parsed.service_user = next_val(&mut args),
            _ if arg.starts_with("--user=") => parsed.service_user = split_eq("--user="),
            "--bind" => parsed.bind = next_val(&mut args),
            _ if arg.starts_with("--bind=") => parsed.bind = split_eq("--bind="),
            "--display" => parsed.display = next_val(&mut args),
            _ if arg.starts_with("--display=") => parsed.display = split_eq("--display="),
            "--control-mode" => {
                if let Some(v) = next_val(&mut args) {
                    parsed.control_mode = v;
                }
            }
            _ if arg.starts_with("--control-mode=") => {
                if let Some(v) = split_eq("--control-mode=") {
                    parsed.control_mode = v;
                }
            }
            "--invite-file" => parsed.invite_file = next_val(&mut args),
            _ if arg.starts_with("--invite-file=") => {
                parsed.invite_file = split_eq("--invite-file=");
            }
            "--account-server" => parsed.account_server = next_val(&mut args),
            _ if arg.starts_with("--account-server=") => {
                parsed.account_server = split_eq("--account-server=");
            }
            "--debug-log" => parsed.debug_log = next_val(&mut args),
            _ if arg.starts_with("--debug-log=") => parsed.debug_log = split_eq("--debug-log="),
            "--mcp-audit-log" => parsed.mcp_audit_log = next_val(&mut args),
            _ if arg.starts_with("--mcp-audit-log=") => {
                parsed.mcp_audit_log = split_eq("--mcp-audit-log=");
            }
            "--connect" => parsed.connect = next_val(&mut args),
            _ if arg.starts_with("--connect=") => parsed.connect = split_eq("--connect="),
            "--code" => parsed.code = next_val(&mut args),
            _ if arg.starts_with("--code=") => parsed.code = split_eq("--code="),
            "--pacing" => {
                if let Some(v) = next_val(&mut args) {
                    parsed.pacing = parse_pacing(&v);
                }
            }
            _ if arg.starts_with("--pacing=") => {
                if let Some(v) = split_eq("--pacing=") {
                    parsed.pacing = parse_pacing(&v);
                }
            }
            "--bitrate" => {
                if let Some(v) = next_val(&mut args)
                    && let Ok(n) = v.parse::<u16>()
                {
                    parsed.bitrate_mbps = Some(n.clamp(5, 150));
                }
            }
            _ if arg.starts_with("--bitrate=") => {
                if let Some(v) = split_eq("--bitrate=")
                    && let Ok(n) = v.parse::<u16>()
                {
                    parsed.bitrate_mbps = Some(n.clamp(5, 150));
                }
            }
            "--fps" => {
                if let Some(v) = next_val(&mut args)
                    && let Ok(n) = v.parse::<u16>()
                {
                    parsed.fps_cap = Some(n.clamp(30, 360));
                }
            }
            _ if arg.starts_with("--fps=") => {
                if let Some(v) = split_eq("--fps=")
                    && let Ok(n) = v.parse::<u16>()
                {
                    parsed.fps_cap = Some(n.clamp(30, 360));
                }
            }
            "--ui-fixture" => parsed.ui_fixture = next_val(&mut args),
            _ if arg.starts_with("--ui-fixture=") => parsed.ui_fixture = split_eq("--ui-fixture="),
            "--theme" => {
                if let Some(v) = next_val(&mut args) {
                    parsed.theme_override = ThemePreference::parse(&v);
                }
            }
            _ if arg.starts_with("--theme=") => {
                if let Some(v) = split_eq("--theme=") {
                    parsed.theme_override = ThemePreference::parse(&v);
                }
            }
            _ => {}
        }
    }
    parsed
}

fn parse_pacing(raw: &str) -> Option<FramePacingMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low-latency" | "low_latency" | "lowest" | "lowest-latency" => {
            Some(FramePacingMode::LowLatency)
        }
        "balanced" => Some(FramePacingMode::Balanced),
        _ => None,
    }
}

fn exit_result(result: anyhow::Result<()>) -> (bool, i32) {
    match result {
        Ok(()) => (true, 0),
        Err(error) => {
            eprintln!("{error:#}");
            (true, 1)
        }
    }
}

/// Runs real non-GUI CLI modes (`--version`, `--help`, `--virtual-display-worker`,
/// `--macos-daemon`, `--macos-agent`, `--macos-install-service`, `--macos-uninstall-service`,
/// `--windows-service`, `--windows-service-worker`, `--windows-install-service`,
/// `--windows-uninstall-service`, `--linux-service`, `--headless`, `--mcp-stdio`).
/// Returns `(handled, exit_code)`.
pub fn run_cli_mode(args: &[String]) -> (bool, i32) {
    #[cfg(target_os = "macos")]
    if args.get(1).map(String::as_str) == Some("--virtual-display-worker") {
        return exit_result(crate::platform::display::virtual_display_worker());
    }

    let startup = StartupOptions::from_iter(args.iter().skip(1));
    if let Some(action) = startup.early_cli_action() {
        match action {
            EarlyCliAction::Version => println!("{}", version_text()),
            EarlyCliAction::Help => print!("{}", help_text()),
        }
        return (true, 0);
    }

    if let Some(config_dir) = startup.config_dir.as_deref() {
        // SAFETY: Applied early in process startup before spawning background threads.
        unsafe {
            std::env::set_var(remoters_core::account::CONFIG_DIR_ENV, config_dir);
        }
    }
    crate::debug::init_logging(startup.debug_log.as_deref());

    #[cfg(target_os = "macos")]
    {
        if startup.macos_daemon {
            return exit_result(crate::macos_service::run_macos_daemon(&startup));
        }
        if startup.macos_agent {
            return exit_result(crate::macos_service::run_macos_agent(&startup));
        }
        if startup.macos_install_service {
            return exit_result(crate::macos_service::run_macos_install_service(&startup));
        }
        if startup.macos_uninstall_service {
            return exit_result(crate::macos_service::run_macos_uninstall_service(&startup));
        }
    }

    #[cfg(target_os = "windows")]
    {
        if startup.windows_service {
            return exit_result(crate::windows_service::run_windows_service(&startup));
        }
        if startup.windows_service_worker {
            return exit_result(crate::windows_service::run_windows_service_worker(&startup));
        }
        if startup.windows_install_service {
            return exit_result(crate::windows_service::run_windows_install_service(
                &startup,
            ));
        }
        if startup.windows_uninstall_service {
            return exit_result(crate::windows_service::run_windows_uninstall_service(
                &startup,
            ));
        }
    }

    #[cfg(target_os = "linux")]
    {
        if startup.linux_service {
            return exit_result(crate::linux_service::run_linux_service(&startup));
        }
        if startup.linux_install_service {
            return exit_result(crate::linux_service::run_linux_install_service(&startup));
        }
        if startup.linux_uninstall_service {
            return exit_result(crate::linux_service::run_linux_uninstall_service(&startup));
        }
    }

    if startup.mcp_stdio {
        return exit_result(crate::mcp::run_mcp_stdio(&startup));
    }
    if startup.headless {
        return exit_result(crate::headless::run_headless_host(&startup));
    }

    (false, 0)
}
