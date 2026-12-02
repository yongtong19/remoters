#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};

use crate::host_service::{DEFAULT_LINUX_SYSTEM_IPC_SOCKET, ServiceConfig, ServicePlatformStatus};

pub const SERVICE_UNIT_NAME: &str = "remoters.service";
pub const SYSTEM_UNIT_PATH: &str = "/etc/systemd/system/remoters.service";
pub const SYSTEM_CONFIG_DIR: &str = "/etc/remoters";
pub const DEFAULT_SYSTEM_SERVICE_CONFIG_PATH: &str = "/etc/remoters/service.json";
pub const SYSTEM_IPC_RUNTIME_DIR: &str = "/run/remoters";
pub const DEFAULT_SYSTEM_BINARY_PATH: &str = "/usr/bin/remoters";

/// systemd installation scope on Linux.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxServiceScope {
    /// System-wide unit (`/etc/systemd/system/remoters.service`), elevated via `pkexec` / `sudo`.
    System,
    /// Per-user graphical/session unit (`~/.config/systemd/user/remoters.service`), no root required.
    User,
}

/// Parsed fields from `systemctl [--user] show remoters.service`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SystemdShowStatus {
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub unit_file_state: String,
}

impl SystemdShowStatus {
    pub fn is_installed(&self) -> bool {
        !self.load_state.is_empty() && self.load_state != "not-found"
    }

    pub fn is_running(&self) -> bool {
        self.active_state == "active"
            || (self.active_state == "activating" && self.sub_state == "start")
    }
}

/// Captured desktop session environment used when rendering a Linux systemd unit.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinuxSessionEnv {
    pub user: Option<String>,
    pub uid: Option<u32>,
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_runtime_dir: Option<String>,
    pub dbus_session_bus_address: Option<String>,
    pub xauthority: Option<String>,
}

impl LinuxSessionEnv {
    pub fn has_graphical_session(&self) -> bool {
        self.wayland_display
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty())
            || self
                .display
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty())
    }
}

/// Quotes a shell argument safely using POSIX single quotes.
pub fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

/// Escapes a single argument for a systemd `ExecStart=` directive.
/// Doubles `%` so systemd specifier expansion does not corrupt literal paths/values.
pub fn systemd_escape_arg(arg: &str) -> String {
    let specifier_escaped = arg.replace('%', "%%");
    let needs_quotes = specifier_escaped.is_empty()
        || specifier_escaped
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\'' | '\\' | ';' | '$' | '#'));
    if !needs_quotes {
        return specifier_escaped;
    }
    let mut out = String::with_capacity(specifier_escaped.len() + 2);
    out.push('"');
    for ch in specifier_escaped.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Escapes a `KEY=VALUE` assignment for a systemd `Environment=` directive.
pub fn systemd_escape_env(key: &str, value: &str) -> String {
    let assignment = format!("{key}={value}");
    systemd_escape_arg(&assignment)
}

/// Parses key=value lines from `systemctl [--user] show ...`.
pub fn parse_systemctl_show(output: &str) -> SystemdShowStatus {
    let mut status = SystemdShowStatus::default();
    for line in output.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let value = value.trim().to_owned();
        match key.trim() {
            "LoadState" => status.load_state = value,
            "ActiveState" => status.active_state = value,
            "SubState" => status.sub_state = value,
            "UnitFileState" => status.unit_file_state = value,
            _ => {}
        }
    }
    status
}

/// Parses `loginctl show-user <user> -p Linger` (with or without `--value`).
pub fn parse_loginctl_linger(output: &str) -> bool {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("yes") || trimmed.eq_ignore_ascii_case("linger=yes") {
            return true;
        }
    }
    false
}

/// Combines system-scope and user-scope systemd queries into a single [`ServicePlatformStatus`].
pub fn combine_scope_statuses(
    system: Option<&SystemdShowStatus>,
    user: Option<&SystemdShowStatus>,
) -> ServicePlatformStatus {
    let sys_installed = system.is_some_and(SystemdShowStatus::is_installed);
    let user_installed = user.is_some_and(SystemdShowStatus::is_installed);
    if !sys_installed && !user_installed {
        return ServicePlatformStatus::NotInstalled;
    }
    let running = system.is_some_and(SystemdShowStatus::is_running)
        || user.is_some_and(SystemdShowStatus::is_running);
    ServicePlatformStatus::Installed { running }
}

/// Chooses the default installation scope for GUI one-click install.
/// - Preserves an existing System unit when updating.
/// - Prefers User scope when `systemd --user` is active (works with GNOME/Wayland portals & PipeWire without root).
/// - Falls back to System scope (via `pkexec`) on headless servers or when user systemd is unavailable.
pub fn select_install_scope(
    system_unit_exists: bool,
    user_systemd_active: bool,
) -> LinuxServiceScope {
    if system_unit_exists {
        LinuxServiceScope::System
    } else if user_systemd_active {
        LinuxServiceScope::User
    } else {
        LinuxServiceScope::System
    }
}

fn join_posix_path(base: &Path, tail: &str) -> PathBuf {
    let base_str = base.to_string_lossy();
    let trimmed = base_str.trim_end_matches('/');
    if trimmed.is_empty() {
        PathBuf::from(format!("/{tail}"))
    } else {
        PathBuf::from(format!("{trimmed}/{tail}"))
    }
}

/// Resolves the per-user systemd unit path for a given home directory.
pub fn user_unit_path_for_home(home: &Path) -> PathBuf {
    join_posix_path(home, &format!(".config/systemd/user/{SERVICE_UNIT_NAME}"))
}

/// Resolves the per-user service config directory for a given home directory.
pub fn user_config_dir_for_home(home: &Path) -> PathBuf {
    join_posix_path(home, ".config/remoters")
}

/// Resolves the per-user `service.json` path for a given home directory.
pub fn user_service_config_path_for_home(home: &Path) -> PathBuf {
    join_posix_path(&user_config_dir_for_home(home), "service.json")
}

/// Resolves the default user IPC socket path from `XDG_RUNTIME_DIR` or UID fallback.
pub fn user_ipc_socket_path(xdg_runtime_dir: Option<&str>, uid: u32) -> PathBuf {
    if let Some(dir) = xdg_runtime_dir.map(str::trim).filter(|s| !s.is_empty()) {
        join_posix_path(Path::new(dir), "remoters-service.sock")
    } else {
        PathBuf::from(format!("/tmp/remoters-service-{uid}.sock"))
    }
}

/// Normalizes a `ServiceConfig` for the chosen Linux scope before saving to disk.
pub fn normalize_linux_service_config(
    mut config: ServiceConfig,
    config_dir: &Path,
) -> ServiceConfig {
    let dir_str = config_dir.to_string_lossy().into_owned();
    if config
        .config_dir
        .as_deref()
        .is_none_or(|d| d.trim().is_empty())
    {
        config.config_dir = Some(dir_str.clone());
    }
    if config
        .invite_file
        .as_deref()
        .is_none_or(|p| p.trim().is_empty())
    {
        config.invite_file = Some(
            join_posix_path(config_dir, "invite.txt")
                .to_string_lossy()
                .into_owned(),
        );
    }
    config
}

/// Renders the `ExecStart=` command line for the Linux systemd unit.
pub fn render_exec_start(
    binary_path: &Path,
    config_dir: &Path,
    config_path: &Path,
    ipc_socket: &Path,
) -> String {
    let args = [
        binary_path.to_string_lossy().into_owned(),
        "--linux-service".to_owned(),
        "--headless".to_owned(),
        "--share".to_owned(),
        "--config-dir".to_owned(),
        config_dir.to_string_lossy().into_owned(),
        "--service-config".to_owned(),
        config_path.to_string_lossy().into_owned(),
        "--ipc-endpoint".to_owned(),
        ipc_socket.to_string_lossy().into_owned(),
    ];
    args.iter()
        .map(|arg| systemd_escape_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Renders a complete systemd `.service` unit file for either System or User scope.
pub fn render_systemd_unit(
    scope: LinuxServiceScope,
    binary_path: &Path,
    config_dir: &Path,
    config_path: &Path,
    ipc_socket: &Path,
    session_env: &LinuxSessionEnv,
) -> String {
    let exec_start = render_exec_start(binary_path, config_dir, config_path, ipc_socket);
    let mut unit = String::new();
    unit.push_str("[Unit]\n");
    unit.push_str("Description=Remote.rs Background Host Service\n");
    match scope {
        LinuxServiceScope::User => {
            unit.push_str("After=network-online.target graphical-session.target\n");
            unit.push_str("Wants=network-online.target\n\n");
            unit.push_str("[Service]\n");
            unit.push_str("Type=simple\n");
            unit.push_str(
                "PassEnvironment=DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS XAUTHORITY\n",
            );
            unit.push_str(&format!("ExecStart={exec_start}\n"));
            unit.push_str("Restart=always\n");
            unit.push_str("RestartSec=3\n\n");
            unit.push_str("[Install]\n");
            unit.push_str("WantedBy=graphical-session.target default.target\n");
        }
        LinuxServiceScope::System => {
            unit.push_str("After=network-online.target graphical.target display-manager.service\n");
            unit.push_str("Wants=network-online.target\n\n");
            unit.push_str("[Service]\n");
            unit.push_str("Type=simple\n");
            if let Some(user) = session_env
                .user
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty() && *u != "root")
            {
                unit.push_str(&format!("User={user}\n"));
            }
            unit.push_str("RuntimeDirectory=remoters\n");
            unit.push_str("RuntimeDirectoryMode=0755\n");

            if let Some(display) = session_env
                .display
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                unit.push_str(&format!(
                    "Environment={}\n",
                    systemd_escape_env("DISPLAY", display)
                ));
            } else if !session_env.has_graphical_session() {
                // Default X11 display fallback when installed from a non-graphical shell.
                unit.push_str(&format!(
                    "Environment={}\n",
                    systemd_escape_env("DISPLAY", ":0")
                ));
            }
            if let Some(wayland) = session_env
                .wayland_display
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                unit.push_str(&format!(
                    "Environment={}\n",
                    systemd_escape_env("WAYLAND_DISPLAY", wayland)
                ));
            }
            if let Some(runtime_dir) = session_env
                .xdg_runtime_dir
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                unit.push_str(&format!(
                    "Environment={}\n",
                    systemd_escape_env("XDG_RUNTIME_DIR", runtime_dir)
                ));
            } else if let Some(uid) = session_env.uid.filter(|&uid| uid > 0) {
                unit.push_str(&format!(
                    "Environment={}\n",
                    systemd_escape_env("XDG_RUNTIME_DIR", &format!("/run/user/{uid}"))
                ));
            }
            if let Some(dbus) = session_env
                .dbus_session_bus_address
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                unit.push_str(&format!(
                    "Environment={}\n",
                    systemd_escape_env("DBUS_SESSION_BUS_ADDRESS", dbus)
                ));
            }
            if let Some(xauth) = session_env
                .xauthority
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                unit.push_str(&format!(
                    "Environment={}\n",
                    systemd_escape_env("XAUTHORITY", xauth)
                ));
            }

            unit.push_str(&format!("ExecStart={exec_start}\n"));
            unit.push_str("Restart=always\n");
            unit.push_str("RestartSec=3\n\n");
            unit.push_str("[Install]\n");
            unit.push_str("WantedBy=multi-user.target graphical.target\n");
        }
    }
    unit
}

/// Checks whether a `pkexec` exit status / stderr indicates the user dismissed the auth dialog.
pub fn is_pkexec_cancelled(exit_code: Option<i32>, stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    exit_code == Some(126)
        || lower.contains("dismissed")
        || lower.contains("not authorized")
        || lower.contains("cancelled")
        || lower.contains("canceled")
}

/// Resolves the Linux IPC endpoint string from an optional CLI override and scope.
pub fn resolve_ipc_endpoint_for_scope(
    explicit: Option<&str>,
    scope: LinuxServiceScope,
    xdg_runtime_dir: Option<&str>,
    uid: u32,
) -> String {
    if let Some(value) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return value.to_owned();
    }
    match scope {
        LinuxServiceScope::System => DEFAULT_LINUX_SYSTEM_IPC_SOCKET.to_owned(),
        LinuxServiceScope::User => user_ipc_socket_path(xdg_runtime_dir, uid)
            .to_string_lossy()
            .into_owned(),
    }
}

#[cfg(target_os = "linux")]
mod linux_runtime {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Command,
    };

    use anyhow::{Context, Result, bail};

    use super::{
        DEFAULT_SYSTEM_BINARY_PATH, DEFAULT_SYSTEM_SERVICE_CONFIG_PATH, LinuxServiceScope,
        LinuxSessionEnv, SERVICE_UNIT_NAME, SYSTEM_CONFIG_DIR, SYSTEM_IPC_RUNTIME_DIR,
        SYSTEM_UNIT_PATH, SystemdShowStatus, combine_scope_statuses, is_pkexec_cancelled,
        normalize_linux_service_config, parse_loginctl_linger, parse_systemctl_show,
        render_systemd_unit, resolve_ipc_endpoint_for_scope, select_install_scope,
        user_config_dir_for_home, user_ipc_socket_path, user_service_config_path_for_home,
        user_unit_path_for_home,
    };
    use crate::host_service::{
        DEFAULT_LINUX_SYSTEM_IPC_SOCKET, IpcEndpoint, ServiceActionResult, ServiceConfig,
        ServicePlatformStatus,
    };

    unsafe extern "C" {
        fn geteuid() -> u32;
    }

    fn current_euid() -> u32 {
        unsafe { geteuid() }
    }

    fn run_command_checked(program: &str, args: &[&str]) -> Result<String> {
        let output = Command::new(program)
            .args(args)
            .output()
            .with_context(|| format!("Failed to execute {program}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            bail!(
                "{program} {} failed ({}): {detail}",
                args.join(" "),
                output.status
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn current_username() -> Option<String> {
        if let Ok(user) = std::env::var("USER")
            && !user.trim().is_empty()
        {
            return Some(user.trim().to_owned());
        }
        run_command_checked("id", &["-un"])
            .ok()
            .filter(|u| !u.is_empty())
    }

    fn current_home_dir() -> Option<PathBuf> {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    fn lookup_user_info(explicit_user: Option<&str>) -> Option<(String, u32, PathBuf)> {
        let username = explicit_user
            .map(str::trim)
            .filter(|u| !u.is_empty() && *u != "root")
            .map(ToOwned::to_owned)
            .or_else(|| {
                std::env::var("SUDO_USER")
                    .ok()
                    .map(|u| u.trim().to_owned())
                    .filter(|u| !u.is_empty() && u != "root")
            })
            .or_else(|| {
                std::env::var("PKEXEC_UID")
                    .ok()
                    .and_then(|uid| run_command_checked("id", &["-un", uid.trim()]).ok())
                    .filter(|u| !u.is_empty() && u != "root")
            })
            .or_else(|| current_username().filter(|u| u != "root"))?;

        let entry = run_command_checked("getent", &["passwd", &username]).ok()?;
        let parts: Vec<&str> = entry.split(':').collect();
        if parts.len() < 6 {
            return None;
        }
        let uid: u32 = parts[2].parse().ok()?;
        let home = PathBuf::from(parts[5]);
        Some((username, uid, home))
    }

    fn capture_session_env(explicit_user: Option<&str>) -> LinuxSessionEnv {
        let user_info = lookup_user_info(explicit_user);
        let (user, uid) = match user_info {
            Some((u, uid, _)) => (Some(u), Some(uid)),
            None => (current_username(), Some(current_euid())),
        };
        let env_opt = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        LinuxSessionEnv {
            user,
            uid,
            display: env_opt("DISPLAY"),
            wayland_display: env_opt("WAYLAND_DISPLAY"),
            xdg_runtime_dir: env_opt("XDG_RUNTIME_DIR"),
            dbus_session_bus_address: env_opt("DBUS_SESSION_BUS_ADDRESS"),
            xauthority: env_opt("XAUTHORITY"),
        }
    }

    #[allow(dead_code)]
    fn query_systemd_show(scope: LinuxServiceScope) -> Option<SystemdShowStatus> {
        let mut cmd = Command::new("systemctl");
        if scope == LinuxServiceScope::User {
            cmd.arg("--user");
        }
        cmd.args([
            "show",
            SERVICE_UNIT_NAME,
            "--property=LoadState,ActiveState,SubState,UnitFileState",
            "--no-pager",
        ]);
        let output = cmd.output().ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if stdout.trim().is_empty() {
            return None;
        }
        Some(parse_systemctl_show(&stdout))
    }

    #[allow(dead_code)]
    pub fn is_user_systemd_active() -> bool {
        if current_euid() == 0 {
            return false;
        }
        if let Ok(output) = Command::new("systemctl")
            .args(["--user", "is-system-running"])
            .output()
        {
            let state = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if matches!(
                state.as_str(),
                "running" | "degraded" | "starting" | "maintenance"
            ) {
                return true;
            }
        }
        std::env::var("XDG_RUNTIME_DIR")
            .ok()
            .map(|dir| PathBuf::from(dir).join("systemd/private").exists())
            .unwrap_or(false)
    }

    #[allow(dead_code)]
    pub fn detect_preferred_scope() -> LinuxServiceScope {
        select_install_scope(
            Path::new(SYSTEM_UNIT_PATH).exists(),
            is_user_systemd_active(),
        )
    }

    pub fn query_linger_enabled(username: &str) -> bool {
        Command::new("loginctl")
            .args(["show-user", username, "-p", "Linger", "--value"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| parse_loginctl_linger(&String::from_utf8_lossy(&out.stdout)))
            .unwrap_or(false)
    }

    fn enable_linger_best_effort(username: &str) {
        if query_linger_enabled(username) {
            return;
        }
        let res = Command::new("loginctl")
            .args(["enable-linger", username])
            .output();
        if let Ok(out) = res
            && !out.status.success()
        {
            let stderr = String::from_utf8_lossy(&out.stderr);
            eprintln!(
                "Note: could not enable systemd user lingering for {username}: {}",
                stderr.trim()
            );
        }
    }

    #[allow(dead_code)]
    pub fn query_service_status() -> ServicePlatformStatus {
        let system = query_systemd_show(LinuxServiceScope::System);
        let user = if current_euid() != 0 {
            query_systemd_show(LinuxServiceScope::User)
        } else {
            None
        };
        combine_scope_statuses(system.as_ref(), user.as_ref())
    }

    fn write_file_atomic_mode(path: &Path, content: &[u8], mode: u32) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Could not create directory {}", parent.display()))?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, content)
            .with_context(|| format!("Could not write temporary file {}", tmp.display()))?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))
            .with_context(|| format!("Could not set permissions on {}", tmp.display()))?;
        fs::rename(&tmp, path)
            .with_context(|| format!("Could not move {} to {}", tmp.display(), path.display()))?;
        Ok(())
    }

    fn resolve_service_binary() -> Result<PathBuf> {
        let exe = std::env::current_exe().context("Could not determine current executable path")?;
        if exe.is_file() {
            return Ok(exe);
        }
        let default = PathBuf::from(DEFAULT_SYSTEM_BINARY_PATH);
        if default.is_file() {
            return Ok(default);
        }
        bail!("Could not locate remoters executable")
    }

    fn migrate_user_account_file(
        user_home: Option<&Path>,
        target_config_dir: &Path,
        owner: Option<&str>,
    ) {
        let target_account = target_config_dir.join("account.json");
        let Some(home) = user_home else {
            return;
        };
        let src_account = home.join(".config/remoters/account.json");
        if !src_account.is_file() {
            return;
        }
        let bytes = match crate::host_service::load_existing_account_storage(&src_account) {
            Some(user_account) => {
                let existing = crate::host_service::load_existing_account_storage(&target_account);
                let Some(merged) = crate::host_service::merge_migrated_account_storage(
                    existing.as_ref(),
                    &user_account,
                ) else {
                    return;
                };
                match serde_json::to_vec_pretty(&merged) {
                    Ok(bytes) => bytes,
                    Err(_) => return,
                }
            }
            None if !target_account.exists() => match fs::read(&src_account) {
                Ok(bytes) => bytes,
                Err(_) => return,
            },
            None => return,
        };
        if write_file_atomic_mode(&target_account, &bytes, 0o600).is_ok()
            && let Some(owner) = owner
        {
            let target_str = target_account.to_string_lossy().into_owned();
            let _ = run_command_checked("chown", &[owner, &target_str]);
        }
    }

    pub fn install_user_service(config: &ServiceConfig) -> Result<()> {
        let home = current_home_dir()
            .context("Could not determine HOME directory for user systemd service")?;
        let config_dir = user_config_dir_for_home(&home);
        fs::create_dir_all(&config_dir)?;
        let _ = fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o700));

        let config_path = user_service_config_path_for_home(&home);
        let normalized = normalize_linux_service_config(config.clone(), &config_dir);
        let cfg_bytes = serde_json::to_vec_pretty(&normalized)?;
        write_file_atomic_mode(&config_path, &cfg_bytes, 0o600)?;

        let binary = resolve_service_binary()?;
        let uid = current_euid();
        let xdg_runtime = std::env::var("XDG_RUNTIME_DIR").ok();
        let ipc_socket = user_ipc_socket_path(xdg_runtime.as_deref(), uid);
        let session_env = capture_session_env(None);
        let unit_text = render_systemd_unit(
            LinuxServiceScope::User,
            &binary,
            &config_dir,
            &config_path,
            &ipc_socket,
            &session_env,
        );

        let unit_path = user_unit_path_for_home(&home);
        write_file_atomic_mode(&unit_path, unit_text.as_bytes(), 0o644)?;

        run_command_checked("systemctl", &["--user", "daemon-reload"])?;
        run_command_checked(
            "systemctl",
            &["--user", "enable", "--now", SERVICE_UNIT_NAME],
        )?;
        let _ = run_command_checked("systemctl", &["--user", "restart", SERVICE_UNIT_NAME]);

        if let Some(username) = current_username() {
            enable_linger_best_effort(&username);
        }
        Ok(())
    }

    pub fn uninstall_user_service() -> Result<()> {
        let Some(home) = current_home_dir() else {
            return Ok(());
        };
        let unit_path = user_unit_path_for_home(&home);
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", SERVICE_UNIT_NAME])
            .output();
        if unit_path.exists() {
            fs::remove_file(&unit_path)
                .with_context(|| format!("Could not remove {}", unit_path.display()))?;
        }
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
        Ok(())
    }

    pub fn install_system_service_as_root(
        staged_config: Option<&Path>,
        explicit_user: Option<&str>,
    ) -> Result<()> {
        if current_euid() != 0 {
            bail!("Installing system systemd service requires root privileges");
        }

        let config_dir = Path::new(SYSTEM_CONFIG_DIR);
        fs::create_dir_all(config_dir)?;
        fs::set_permissions(config_dir, fs::Permissions::from_mode(0o750))?;

        let target_config_path = Path::new(DEFAULT_SYSTEM_SERVICE_CONFIG_PATH);
        let loaded = match staged_config {
            Some(path) if path != target_config_path && path.exists() => {
                ServiceConfig::load_from(path)?
            }
            _ if target_config_path.exists() => ServiceConfig::load_from(target_config_path)?,
            _ => ServiceConfig::default(),
        };
        let normalized = normalize_linux_service_config(loaded, config_dir);
        let cfg_bytes = serde_json::to_vec_pretty(&normalized)?;
        write_file_atomic_mode(target_config_path, &cfg_bytes, 0o640)?;

        let user_info = lookup_user_info(explicit_user);
        let owner = user_info.as_ref().map(|(u, _, _)| format!("{u}:{u}"));
        if let Some(ref owner_spec) = owner {
            let _ = run_command_checked("chown", &[owner_spec, SYSTEM_CONFIG_DIR]);
            let cfg_str = target_config_path.to_string_lossy().into_owned();
            let _ = run_command_checked("chown", &[owner_spec, &cfg_str]);
        }
        migrate_user_account_file(
            user_info.as_ref().map(|(_, _, h)| h.as_path()),
            config_dir,
            owner.as_deref(),
        );

        let runtime_dir = Path::new(SYSTEM_IPC_RUNTIME_DIR);
        let _ = fs::create_dir_all(runtime_dir);
        if let Some(ref owner_spec) = owner {
            let _ = run_command_checked("chown", &[owner_spec, SYSTEM_IPC_RUNTIME_DIR]);
        }

        let binary = resolve_service_binary()?;
        let session_env = capture_session_env(explicit_user);
        let unit_text = render_systemd_unit(
            LinuxServiceScope::System,
            &binary,
            config_dir,
            target_config_path,
            Path::new(DEFAULT_LINUX_SYSTEM_IPC_SOCKET),
            &session_env,
        );
        write_file_atomic_mode(Path::new(SYSTEM_UNIT_PATH), unit_text.as_bytes(), 0o644)?;

        run_command_checked("systemctl", &["daemon-reload"])?;
        run_command_checked("systemctl", &["enable", "--now", SERVICE_UNIT_NAME])?;
        let _ = run_command_checked("systemctl", &["restart", SERVICE_UNIT_NAME]);
        Ok(())
    }

    pub fn uninstall_system_service_as_root() -> Result<()> {
        if current_euid() != 0 {
            bail!("Uninstalling system systemd service requires root privileges");
        }
        let _ = Command::new("systemctl")
            .args(["disable", "--now", SERVICE_UNIT_NAME])
            .output();
        let unit_path = Path::new(SYSTEM_UNIT_PATH);
        if unit_path.exists() {
            fs::remove_file(unit_path)
                .with_context(|| format!("Could not remove {}", unit_path.display()))?;
        }
        let _ = fs::remove_file(DEFAULT_LINUX_SYSTEM_IPC_SOCKET);
        let _ = Command::new("systemctl").arg("daemon-reload").output();
        Ok(())
    }

    #[allow(dead_code)]
    fn run_with_pkexec(args: &[String]) -> std::result::Result<(), (String, bool)> {
        let output = Command::new("pkexec").args(args).output().map_err(|err| {
            (
                format!("Failed to launch pkexec authorization prompt: {err}"),
                false,
            )
        })?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let cancelled = is_pkexec_cancelled(output.status.code(), &stderr);
        let msg = if cancelled {
            "Authorization cancelled".to_owned()
        } else if stderr.is_empty() {
            format!("pkexec failed ({})", output.status)
        } else {
            stderr
        };
        Err((msg, cancelled))
    }

    pub fn run_linux_service(startup: &crate::cli::StartupOptions) -> Result<()> {
        let scope = if current_euid() == 0 {
            LinuxServiceScope::System
        } else if startup
            .service_config
            .as_deref()
            .is_some_and(|p| p.starts_with(SYSTEM_CONFIG_DIR))
        {
            LinuxServiceScope::System
        } else {
            LinuxServiceScope::User
        };

        let config_path = startup
            .service_config
            .clone()
            .unwrap_or_else(|| match scope {
                LinuxServiceScope::System => PathBuf::from(DEFAULT_SYSTEM_SERVICE_CONFIG_PATH),
                LinuxServiceScope::User => current_home_dir()
                    .map(|home| user_service_config_path_for_home(&home))
                    .unwrap_or_else(|| PathBuf::from(DEFAULT_SYSTEM_SERVICE_CONFIG_PATH)),
            });

        let service_cfg = ServiceConfig::load_or_default(&config_path);
        if let Some(config_dir) = service_cfg
            .config_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            unsafe {
                std::env::set_var(remoters_core::account::CONFIG_DIR_ENV, config_dir);
            }
        }

        let xdg_runtime = std::env::var("XDG_RUNTIME_DIR").ok();
        let endpoint_str = resolve_ipc_endpoint_for_scope(
            startup.ipc_endpoint.as_deref(),
            scope,
            xdg_runtime.as_deref(),
            current_euid(),
        );
        let endpoint = IpcEndpoint::parse(&endpoint_str)?;
        crate::headless::run_headless_host_with_service_config(&service_cfg, Some(endpoint))
    }

    pub fn run_linux_install_service(startup: &crate::cli::StartupOptions) -> Result<()> {
        if current_euid() == 0 {
            install_system_service_as_root(
                startup.service_config.as_deref(),
                startup.service_user.as_deref(),
            )
        } else {
            let cfg = match startup.service_config.as_deref() {
                Some(path) if path.exists() => ServiceConfig::load_from(path)?,
                _ => ServiceConfig::default(),
            };
            install_user_service(&cfg)
        }
    }

    pub fn run_linux_uninstall_service(_startup: &crate::cli::StartupOptions) -> Result<()> {
        if current_euid() == 0 {
            uninstall_system_service_as_root()
        } else {
            uninstall_user_service()
        }
    }

    #[allow(dead_code)]
    pub fn install_service_with_prompt(config: &ServiceConfig) -> ServiceActionResult {
        let scope = detect_preferred_scope();
        match scope {
            LinuxServiceScope::User => {
                let outcome = install_user_service(config).map_err(|err| format!("{err:#}"));
                ServiceActionResult {
                    install: true,
                    status: query_service_status(),
                    outcome,
                    cancelled: false,
                }
            }
            LinuxServiceScope::System => {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let temp_cfg = std::env::temp_dir().join(format!(
                    "remoters-linux-service-{}-{nanos}.json",
                    std::process::id()
                ));
                let raw_json = match serde_json::to_vec_pretty(config) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        return ServiceActionResult {
                            install: true,
                            status: query_service_status(),
                            outcome: Err(format!("Could not serialize service config: {err}")),
                            cancelled: false,
                        };
                    }
                };
                if let Err(err) = fs::write(&temp_cfg, &raw_json) {
                    return ServiceActionResult {
                        install: true,
                        status: query_service_status(),
                        outcome: Err(format!("Could not stage temporary service config: {err}")),
                        cancelled: false,
                    };
                }

                let (outcome, cancelled) = if current_euid() == 0 {
                    match install_system_service_as_root(Some(&temp_cfg), None) {
                        Ok(()) => (Ok(()), false),
                        Err(err) => (Err(format!("{err:#}")), false),
                    }
                } else {
                    match resolve_service_binary() {
                        Ok(binary) => {
                            let mut args = vec![
                                binary.to_string_lossy().into_owned(),
                                "--linux-install-service".to_owned(),
                                "--service-config".to_owned(),
                                temp_cfg.to_string_lossy().into_owned(),
                            ];
                            if let Some(user) = current_username().filter(|u| u != "root") {
                                args.push("--user".to_owned());
                                args.push(user);
                            }
                            match run_with_pkexec(&args) {
                                Ok(()) => (Ok(()), false),
                                Err((msg, cancelled)) => (Err(msg), cancelled),
                            }
                        }
                        Err(err) => (Err(format!("{err:#}")), false),
                    }
                };

                let _ = fs::remove_file(&temp_cfg);
                ServiceActionResult {
                    install: true,
                    status: query_service_status(),
                    outcome,
                    cancelled,
                }
            }
        }
    }

    #[allow(dead_code)]
    pub fn uninstall_service_with_prompt() -> ServiceActionResult {
        let mut last_err: Option<String> = None;
        let mut cancelled = false;

        if current_euid() != 0
            && current_home_dir().is_some_and(|h| user_unit_path_for_home(&h).exists())
            && let Err(err) = uninstall_user_service()
        {
            last_err = Some(format!("{err:#}"));
        }

        if Path::new(SYSTEM_UNIT_PATH).exists() {
            if current_euid() == 0 {
                if let Err(err) = uninstall_system_service_as_root() {
                    last_err = Some(format!("{err:#}"));
                }
            } else {
                match resolve_service_binary() {
                    Ok(binary) => {
                        let args = vec![
                            binary.to_string_lossy().into_owned(),
                            "--linux-uninstall-service".to_owned(),
                        ];
                        if let Err((msg, was_cancelled)) = run_with_pkexec(&args) {
                            last_err = Some(msg);
                            cancelled = was_cancelled;
                        }
                    }
                    Err(err) => last_err = Some(format!("{err:#}")),
                }
            }
        }

        ServiceActionResult {
            install: false,
            status: query_service_status(),
            outcome: match last_err {
                Some(err) => Err(err),
                None => Ok(()),
            },
            cancelled,
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub use linux_runtime::{
    detect_preferred_scope, install_service_with_prompt, install_user_service,
    is_user_systemd_active, query_linger_enabled, query_service_status,
    uninstall_service_with_prompt,
};

#[cfg(target_os = "linux")]
pub use linux_runtime::{
    run_linux_install_service, run_linux_service, run_linux_uninstall_service,
};

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        DEFAULT_SYSTEM_SERVICE_CONFIG_PATH, LinuxServiceScope, LinuxSessionEnv, SYSTEM_CONFIG_DIR,
        combine_scope_statuses, is_pkexec_cancelled, normalize_linux_service_config,
        parse_loginctl_linger, parse_systemctl_show, render_exec_start, render_systemd_unit,
        resolve_ipc_endpoint_for_scope, select_install_scope, shell_single_quote,
        systemd_escape_arg, systemd_escape_env, user_ipc_socket_path,
        user_service_config_path_for_home, user_unit_path_for_home,
    };
    use crate::host_service::{
        DEFAULT_LINUX_SYSTEM_IPC_SOCKET, ServiceConfig, ServicePlatformStatus,
    };

    #[test]
    fn systemd_argument_and_env_escaping_handle_spaces_quotes_and_specifiers() {
        assert_eq!(systemd_escape_arg("/usr/bin/remoters"), "/usr/bin/remoters");
        assert_eq!(
            systemd_escape_arg("/opt/My Apps/remoters"),
            "\"/opt/My Apps/remoters\""
        );
        assert_eq!(
            systemd_escape_arg("/tmp/100%safe/a\"b\\c"),
            "\"/tmp/100%%safe/a\\\"b\\\\c\""
        );
        assert_eq!(systemd_escape_arg(""), "\"\"");
        assert_eq!(systemd_escape_env("DISPLAY", ":0"), "DISPLAY=:0");
        assert_eq!(
            systemd_escape_env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus"
        );
        assert_eq!(
            systemd_escape_env("XAUTHORITY", "/home/my user/.Xauthority"),
            "\"XAUTHORITY=/home/my user/.Xauthority\""
        );
        assert_eq!(
            shell_single_quote("/tmp/a's file.json"),
            "'/tmp/a'\\''s file.json'"
        );
    }

    #[test]
    fn systemctl_show_and_loginctl_parsing_and_scope_combining() {
        let active_out =
            "LoadState=loaded\nActiveState=active\nSubState=running\nUnitFileState=enabled\n";
        let active = parse_systemctl_show(active_out);
        assert!(active.is_installed());
        assert!(active.is_running());

        let stopped_out =
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\nUnitFileState=enabled\n";
        let stopped = parse_systemctl_show(stopped_out);
        assert!(stopped.is_installed());
        assert!(!stopped.is_running());

        let missing_out =
            "LoadState=not-found\nActiveState=inactive\nSubState=dead\nUnitFileState=\n";
        let missing = parse_systemctl_show(missing_out);
        assert!(!missing.is_installed());
        assert!(!missing.is_running());

        assert_eq!(
            combine_scope_statuses(Some(&missing), Some(&missing)),
            ServicePlatformStatus::NotInstalled
        );
        assert_eq!(
            combine_scope_statuses(Some(&missing), Some(&active)),
            ServicePlatformStatus::Installed { running: true }
        );
        assert_eq!(
            combine_scope_statuses(Some(&stopped), Some(&missing)),
            ServicePlatformStatus::Installed { running: false }
        );
        assert_eq!(
            combine_scope_statuses(Some(&stopped), Some(&active)),
            ServicePlatformStatus::Installed { running: true }
        );

        assert!(parse_loginctl_linger("yes\n"));
        assert!(parse_loginctl_linger("Linger=yes\n"));
        assert!(!parse_loginctl_linger("no\n"));
        assert!(!parse_loginctl_linger("Linger=no\n"));

        assert_eq!(select_install_scope(true, true), LinuxServiceScope::System);
        assert_eq!(select_install_scope(false, true), LinuxServiceScope::User);
        assert_eq!(
            select_install_scope(false, false),
            LinuxServiceScope::System
        );

        assert!(is_pkexec_cancelled(Some(126), ""));
        assert!(is_pkexec_cancelled(
            Some(127),
            "Error executing command: Request dismissed"
        ));
        assert!(!is_pkexec_cancelled(Some(1), "permission denied"));
    }

    #[test]
    fn unit_rendering_covers_user_wayland_and_system_headless_modes() {
        let user_env = LinuxSessionEnv {
            user: Some("ops".to_owned()),
            uid: Some(1000),
            display: Some(":0".to_owned()),
            wayland_display: Some("wayland-0".to_owned()),
            xdg_runtime_dir: Some("/run/user/1000".to_owned()),
            dbus_session_bus_address: Some("unix:path=/run/user/1000/bus".to_owned()),
            xauthority: None,
        };
        let user_unit = render_systemd_unit(
            LinuxServiceScope::User,
            Path::new("/usr/bin/remoters"),
            Path::new("/home/alice/.config/remoters"),
            Path::new("/home/alice/.config/remoters/service.json"),
            Path::new("/run/user/1000/remoters-service.sock"),
            &user_env,
        );
        assert!(user_unit.contains("After=network-online.target graphical-session.target"));
        assert!(user_unit.contains("PassEnvironment=DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR"));
        assert!(user_unit.contains("--linux-service --headless --share"));
        assert!(user_unit.contains("--ipc-endpoint /run/user/1000/remoters-service.sock"));
        assert!(user_unit.contains("Restart=always"));
        assert!(user_unit.contains("WantedBy=graphical-session.target default.target"));
        assert!(!user_unit.contains("User="));

        let system_unit = render_systemd_unit(
            LinuxServiceScope::System,
            Path::new("/usr/bin/remoters"),
            Path::new(SYSTEM_CONFIG_DIR),
            Path::new(DEFAULT_SYSTEM_SERVICE_CONFIG_PATH),
            Path::new(DEFAULT_LINUX_SYSTEM_IPC_SOCKET),
            &user_env,
        );
        assert!(system_unit.contains("User=ops"));
        assert!(system_unit.contains("RuntimeDirectory=remoters"));
        assert!(system_unit.contains("Environment=DISPLAY=:0"));
        assert!(system_unit.contains("Environment=WAYLAND_DISPLAY=wayland-0"));
        assert!(system_unit.contains("Environment=XDG_RUNTIME_DIR=/run/user/1000"));
        assert!(system_unit.contains("--ipc-endpoint /run/remoters/service.sock"));
        assert!(system_unit.contains("WantedBy=multi-user.target graphical.target"));

        // Headless server with no graphical session vars gets DISPLAY=:0 fallback.
        let headless_env = LinuxSessionEnv {
            user: Some("root".to_owned()),
            uid: Some(0),
            ..Default::default()
        };
        let headless_unit = render_systemd_unit(
            LinuxServiceScope::System,
            Path::new("/opt/My Dir/remoters"),
            Path::new(SYSTEM_CONFIG_DIR),
            Path::new(DEFAULT_SYSTEM_SERVICE_CONFIG_PATH),
            Path::new(DEFAULT_LINUX_SYSTEM_IPC_SOCKET),
            &headless_env,
        );
        assert!(!headless_unit.contains("User=root"));
        assert!(headless_unit.contains("Environment=DISPLAY=:0"));
        assert!(headless_unit.contains("\"/opt/My Dir/remoters\""));
    }

    #[test]
    fn paths_and_config_normalization() {
        let home = Path::new("/home/alice");
        assert_eq!(
            user_unit_path_for_home(home),
            PathBuf::from("/home/alice/.config/systemd/user/remoters.service")
        );
        assert_eq!(
            user_service_config_path_for_home(home),
            PathBuf::from("/home/alice/.config/remoters/service.json")
        );
        assert_eq!(
            user_ipc_socket_path(Some("/run/user/1000"), 1000),
            PathBuf::from("/run/user/1000/remoters-service.sock")
        );
        assert_eq!(
            user_ipc_socket_path(None, 1000),
            PathBuf::from("/tmp/remoters-service-1000.sock")
        );
        assert_eq!(
            resolve_ipc_endpoint_for_scope(
                None,
                LinuxServiceScope::System,
                Some("/run/user/1000"),
                1000
            ),
            DEFAULT_LINUX_SYSTEM_IPC_SOCKET
        );
        assert_eq!(
            resolve_ipc_endpoint_for_scope(
                None,
                LinuxServiceScope::User,
                Some("/run/user/1000"),
                1000
            ),
            "/run/user/1000/remoters-service.sock"
        );
        assert_eq!(
            resolve_ipc_endpoint_for_scope(
                Some("/tmp/custom.sock"),
                LinuxServiceScope::User,
                Some("/run/user/1000"),
                1000
            ),
            "/tmp/custom.sock"
        );

        let cfg =
            normalize_linux_service_config(ServiceConfig::default(), Path::new(SYSTEM_CONFIG_DIR));
        assert_eq!(cfg.config_dir.as_deref(), Some(SYSTEM_CONFIG_DIR));
        assert_eq!(cfg.invite_file.as_deref(), Some("/etc/remoters/invite.txt"));

        let exec = render_exec_start(
            Path::new("/usr/bin/remoters"),
            Path::new("/etc/remoters"),
            Path::new("/etc/remoters/service.json"),
            Path::new("/run/remoters/service.sock"),
        );
        assert!(exec.starts_with("/usr/bin/remoters --linux-service --headless --share "));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_status_and_scope_queries_succeed_non_destructively() {
        let _status = super::query_service_status();
        let _scope = super::detect_preferred_scope();
        let _user_active = super::is_user_systemd_active();
    }
}
