use serde::{Deserialize, Serialize};

use crate::settings::{FramePacingMode, ThemePreference};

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

/// Runs early non-GUI CLI modes (`--version`, `--help`, daemons/services).
/// Returns `(handled, exit_code)`.
pub fn run_cli_mode(args: &[String]) -> (bool, i32) {
    let parsed = parse_cli_args(args.iter().skip(1));
    match parsed.action {
        CliAction::None => (false, 0),
        CliAction::Version => {
            println!("{}", version_text());
            (true, 0)
        }
        CliAction::Help => {
            print!("{}", help_text());
            (true, 0)
        }
        // Phase 2 extracts full daemon/service/headless/MCP loops from `crates/desktop` directly
        // into `crates/desktop-engine`. Returning a clean diagnostic exit code keeps the CLI
        // contract wired and testable now while `crates/desktop` remains unbroken.
        other => {
            eprintln!(
                "remoters-desktop-engine: CLI mode {:?} is delegated to the background daemon binary until Phase 2 extraction completes.",
                other
            );
            (true, 2)
        }
    }
}
