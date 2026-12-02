#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

use std::path::Path;

use crate::host_service::{DEFAULT_WINDOWS_IPC_PIPE, ServiceConfig, ServicePlatformStatus};

pub const SERVICE_NAME: &str = "RemotersService";
pub const SERVICE_DISPLAY_NAME: &str = "Remote.rs Background Service";
pub const SERVICE_DESCRIPTION: &str =
    "Runs Remote.rs screen sharing across lock screens, login screens, and user sessions.";
pub const SERVICE_SUPPORT_DIR: &str = r"C:\ProgramData\Remote.rs";
pub const DEFAULT_SERVICE_CONFIG_PATH: &str = r"C:\ProgramData\Remote.rs\service.json";
pub const LEGACY_ELEVATED_TASK_NAME: &str = "RemotersHostElevated";
pub const INVALID_SESSION_ID: u32 = 0xFFFF_FFFF;

/// Protected DACL for `C:\ProgramData\Remote.rs`:
/// - `SY` (LocalSystem): Full Control (inherited)
/// - `BA` (BUILTIN\Administrators): Full Control (inherited)
/// - `IU` (Interactive Users): Modify (0x1301bf, inherited) so the interactive worker
///   can refresh `account.json`, write `invite.txt`, and append logs without granting
///   access to `Everyone` (`WD`) or network users.
pub const CONFIG_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;IU)";

/// Protected DACL for `C:\ProgramData\Remote.rs\service.json`:
/// - `SY` (LocalSystem): Full Control
/// - `BA` (BUILTIN\Administrators): Full Control
/// - `IU` (Interactive Users): Read-Only (prevents unprivileged tampering with service config).
pub const SERVICE_CONFIG_FILE_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;IU)";

/// Minimum worker uptime (ms) before its restart backoff resets to zero.
pub const STABLE_RUN_RESET_MS: u64 = 30_000;
/// Maximum exponential restart backoff (ms).
pub const MAX_RESTART_BACKOFF_MS: u64 = 30_000;
/// Default supervisor poll interval (ms) when idle or waiting for backoff.
pub const SUPERVISOR_POLL_INTERVAL_MS: u64 = 250;

/// Quotes a single argument according to Win32 `CommandLineToArgvW` rules.
pub fn windows_quote_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '"'));
    if !needs_quotes {
        return arg.to_owned();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Joins an executable path and argument vector into a properly escaped Win32 command line.
pub fn build_windows_command_line(exe: &Path, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(windows_quote_arg(&exe.to_string_lossy()));
    for arg in args {
        parts.push(windows_quote_arg(arg));
    }
    parts.join(" ")
}

/// Escapes XML special characters (used when rendering task/service XML snippets).
pub fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Builds the SCM `lpBinaryPathName` for `RemotersService`.
pub fn build_service_binary_path(exe: &Path, config_path: &Path, ipc_endpoint: &str) -> String {
    let args = vec![
        "--windows-service".to_owned(),
        "--service-config".to_owned(),
        config_path.to_string_lossy().into_owned(),
        "--ipc-endpoint".to_owned(),
        ipc_endpoint.to_owned(),
    ];
    build_windows_command_line(exe, &args)
}

/// Builds the Session-0 -> Console/Winlogon worker command line.
pub fn build_worker_command_line(
    exe: &Path,
    config_path: &Path,
    ipc_endpoint: &str,
    config_dir: &Path,
) -> String {
    let args = vec![
        "--windows-service-worker".to_owned(),
        "--headless".to_owned(),
        "--share".to_owned(),
        "--config-dir".to_owned(),
        config_dir.to_string_lossy().into_owned(),
        "--service-config".to_owned(),
        config_path.to_string_lossy().into_owned(),
        "--ipc-endpoint".to_owned(),
        ipc_endpoint.to_owned(),
    ];
    build_windows_command_line(exe, &args)
}

/// Builds the `ShellExecuteExW("runas")` parameter string for `--windows-install-service`.
pub fn build_uac_install_parameters(
    staged_config_path: &Path,
    user_config_dir: Option<&Path>,
) -> String {
    let mut args = vec![
        "--windows-install-service".to_owned(),
        "--service-config".to_owned(),
        staged_config_path.to_string_lossy().into_owned(),
    ];
    if let Some(dir) = user_config_dir {
        args.push("--config-dir".to_owned());
        args.push(dir.to_string_lossy().into_owned());
    }
    args.into_iter()
        .map(|arg| windows_quote_arg(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Builds the `sc.exe failure` fallback command arguments for automatic restart recovery.
pub fn build_sc_failure_args(service_name: &str) -> Vec<String> {
    vec![
        "failure".to_owned(),
        service_name.to_owned(),
        "reset=".to_owned(),
        "86400".to_owned(),
        "actions=".to_owned(),
        "restart/5000/restart/10000/restart/30000".to_owned(),
    ]
}

/// Maps a Win32 `SERVICE_STATUS.dwCurrentState` integer to [`ServicePlatformStatus`].
pub fn service_status_from_win32_state(current_state: u32) -> ServicePlatformStatus {
    // Win32 SERVICE_RUNNING == 4.
    const WIN32_SERVICE_RUNNING: u32 = 4;
    ServicePlatformStatus::Installed {
        running: current_state == WIN32_SERVICE_RUNNING,
    }
}

/// Parses `sc.exe query RemotersService` output into [`ServicePlatformStatus`].
/// Handles both English and localized Windows output by inspecting the numeric state code.
pub fn parse_sc_query_state(output: &str) -> ServicePlatformStatus {
    if output.contains("1060") || output.contains("FAILED 1060") {
        return ServicePlatformStatus::NotInstalled;
    }
    for line in output.lines() {
        let trimmed = line.trim();
        let Some((lhs, rhs)) = trimmed.split_once(':') else {
            continue;
        };
        let key = lhs.trim();
        if key.eq_ignore_ascii_case("STATE") || key == "状态" {
            if let Some(num) = rhs
                .split_whitespace()
                .next()
                .and_then(|token| token.parse::<u32>().ok())
            {
                return service_status_from_win32_state(num);
            }
            if rhs.to_ascii_uppercase().contains("RUNNING") {
                return ServicePlatformStatus::Installed { running: true };
            }
            return ServicePlatformStatus::Installed { running: false };
        }
    }
    ServicePlatformStatus::NotInstalled
}

/// Normalizes a `ServiceConfig` before writing it to `C:\ProgramData\Remote.rs\service.json`.
pub fn normalize_windows_service_config(mut config: ServiceConfig) -> ServiceConfig {
    if config
        .config_dir
        .as_deref()
        .is_none_or(|dir| dir.trim().is_empty())
    {
        config.config_dir = Some(SERVICE_SUPPORT_DIR.to_owned());
    }
    if config
        .invite_file
        .as_deref()
        .is_none_or(|path| path.trim().is_empty())
    {
        config.invite_file = Some(format!(r"{SERVICE_SUPPORT_DIR}\invite.txt"));
    }
    config
}

/// Computes exponential restart backoff in milliseconds for a given failure count (`1..`).
pub fn compute_restart_backoff_ms(consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        return 0;
    }
    match consecutive_failures {
        1 => 1_000,
        2 => 2_000,
        3 => 4_000,
        4 => 8_000,
        5 => 15_000,
        _ => MAX_RESTART_BACKOFF_MS,
    }
}

/// Target Windows desktop station for the session worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowsDesktopTarget {
    Default,
    Winlogon,
}

impl WindowsDesktopTarget {
    pub const fn desktop_name(self) -> &'static str {
        match self {
            Self::Default => r"winsta0\default",
            Self::Winlogon => r"winsta0\winlogon",
        }
    }
}

/// Target interactive session + token mode for the supervised worker process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkerSessionTarget {
    pub session_id: u32,
    pub desktop: WindowsDesktopTarget,
    pub use_local_system_token: bool,
}

/// Win32 `TOKEN_ELEVATION_TYPE`:
/// `TokenElevationTypeDefault = 1`, `TokenElevationTypeFull = 2`,
/// `TokenElevationTypeLimited = 3`.
/// Only a split-token Limited user token should be upgraded to its linked Full token.
pub const WIN32_TOKEN_ELEVATION_TYPE_LIMITED: u32 = 3;

/// Returns `true` when `elevation_type_raw` matches `TokenElevationTypeLimited`.
pub fn should_prefer_linked_elevated_token(elevation_type_raw: u32) -> bool {
    elevation_type_raw == WIN32_TOKEN_ELEVATION_TYPE_LIMITED
}

/// Normalized `SERVICE_CONTROL_SESSIONCHANGE` events received from SCM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionChangeKind {
    ConsoleConnect(u32),
    ConsoleDisconnect(u32),
    SessionLogon(u32),
    SessionLogoff(u32),
    SessionLock(u32),
    SessionUnlock(u32),
}

/// Next step computed by [`WorkerSupervisorState::reconcile`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupervisorAction {
    /// Terminate the currently running worker (session switched, locked/unlocked, or stopping).
    StopWorker,
    /// Spawn a worker for the requested session/desktop target.
    StartWorker(WorkerSessionTarget),
    /// Wait for the given duration (ms) before reconciling again.
    Wait(u64),
    /// Service stop completed and no worker is running; exit supervisor loop.
    Exit,
}

/// Pure-Rust state machine governing Session-0 -> Console/Winlogon worker handover & backoff.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkerSupervisorState {
    pub active_session_id: Option<u32>,
    pub session_locked: bool,
    pub user_logged_in: bool,
    pub running_target: Option<WorkerSessionTarget>,
    pub consecutive_failures: u32,
    pub next_restart_after_ms: u64,
    pub last_start_ms: Option<u64>,
    pub stop_requested: bool,
}

impl WorkerSupervisorState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request_stop(&mut self) {
        self.stop_requested = true;
    }

    /// Updates active console session state from `WTSGetActiveConsoleSessionId` + token probe.
    pub fn sync_console_session(&mut self, console_session_id: u32, user_has_token: bool) {
        if console_session_id == INVALID_SESSION_ID || console_session_id == 0 {
            self.active_session_id = None;
            self.user_logged_in = false;
            return;
        }
        if self.active_session_id != Some(console_session_id) {
            self.active_session_id = Some(console_session_id);
            self.session_locked = false;
            self.consecutive_failures = 0;
            self.next_restart_after_ms = 0;
        }
        self.user_logged_in = user_has_token;
    }

    /// Applies an SCM `SERVICE_CONTROL_SESSIONCHANGE` notification.
    pub fn on_session_change(&mut self, event: SessionChangeKind, _now_ms: u64) {
        match event {
            SessionChangeKind::ConsoleConnect(session_id) => {
                if session_id != INVALID_SESSION_ID && session_id != 0 {
                    self.active_session_id = Some(session_id);
                    self.session_locked = false;
                    self.consecutive_failures = 0;
                    self.next_restart_after_ms = 0;
                }
            }
            SessionChangeKind::ConsoleDisconnect(session_id) => {
                if self.active_session_id == Some(session_id) {
                    self.active_session_id = None;
                    self.user_logged_in = false;
                    self.session_locked = false;
                }
            }
            SessionChangeKind::SessionLogon(session_id) => {
                if self.active_session_id == Some(session_id) || self.active_session_id.is_none() {
                    self.active_session_id = Some(session_id);
                    self.user_logged_in = true;
                    self.session_locked = false;
                    self.consecutive_failures = 0;
                    self.next_restart_after_ms = 0;
                }
            }
            SessionChangeKind::SessionLogoff(session_id) => {
                if self.active_session_id == Some(session_id) {
                    self.user_logged_in = false;
                    self.session_locked = false;
                    self.consecutive_failures = 0;
                    self.next_restart_after_ms = 0;
                }
            }
            SessionChangeKind::SessionLock(session_id) => {
                if self.active_session_id == Some(session_id) {
                    self.session_locked = true;
                    self.consecutive_failures = 0;
                    self.next_restart_after_ms = 0;
                }
            }
            SessionChangeKind::SessionUnlock(session_id) => {
                if self.active_session_id == Some(session_id) {
                    self.session_locked = false;
                    self.user_logged_in = true;
                    self.consecutive_failures = 0;
                    self.next_restart_after_ms = 0;
                }
            }
        }
    }

    /// Computes the single desired worker target for the current console session state.
    pub fn desired_target(&self) -> Option<WorkerSessionTarget> {
        if self.stop_requested {
            return None;
        }
        let session_id = self.active_session_id?;
        if session_id == INVALID_SESSION_ID || session_id == 0 {
            return None;
        }
        if self.session_locked || !self.user_logged_in {
            Some(WorkerSessionTarget {
                session_id,
                desktop: WindowsDesktopTarget::Winlogon,
                use_local_system_token: true,
            })
        } else {
            Some(WorkerSessionTarget {
                session_id,
                desktop: WindowsDesktopTarget::Default,
                use_local_system_token: false,
            })
        }
    }

    pub fn on_worker_started(&mut self, target: WorkerSessionTarget, now_ms: u64) {
        self.running_target = Some(target);
        self.last_start_ms = Some(now_ms);
    }

    pub fn on_worker_spawn_failed(&mut self, now_ms: u64) {
        self.running_target = None;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let backoff = compute_restart_backoff_ms(self.consecutive_failures);
        self.next_restart_after_ms = now_ms.saturating_add(backoff);
    }

    pub fn on_worker_exited(&mut self, now_ms: u64, expected_handover: bool) {
        self.running_target = None;
        if expected_handover || self.stop_requested {
            self.consecutive_failures = 0;
            self.next_restart_after_ms = now_ms;
            return;
        }
        let ran_ms = self
            .last_start_ms
            .map(|started| now_ms.saturating_sub(started))
            .unwrap_or(0);
        if ran_ms >= STABLE_RUN_RESET_MS {
            self.consecutive_failures = 1;
        } else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        }
        let backoff = compute_restart_backoff_ms(self.consecutive_failures);
        self.next_restart_after_ms = now_ms.saturating_add(backoff);
    }

    /// Reconciles actual worker state against desired session target.
    pub fn reconcile(&mut self, worker_alive: bool, now_ms: u64) -> SupervisorAction {
        if self.stop_requested {
            return if worker_alive {
                SupervisorAction::StopWorker
            } else {
                SupervisorAction::Exit
            };
        }

        let desired = self.desired_target();
        if worker_alive {
            if self.running_target != desired {
                return SupervisorAction::StopWorker;
            }
            return SupervisorAction::Wait(SUPERVISOR_POLL_INTERVAL_MS);
        }

        let Some(target) = desired else {
            return SupervisorAction::Wait(SUPERVISOR_POLL_INTERVAL_MS);
        };

        if now_ms < self.next_restart_after_ms {
            let remaining = self.next_restart_after_ms.saturating_sub(now_ms);
            return SupervisorAction::Wait(remaining.min(SUPERVISOR_POLL_INTERVAL_MS));
        }

        SupervisorAction::StartWorker(target)
    }
}

/// Resolves the Windows IPC endpoint string from an optional CLI override.
pub fn resolve_ipc_endpoint(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_WINDOWS_IPC_PIPE)
        .to_owned()
}

#[cfg(target_os = "windows")]
mod win32_runtime {
    use std::{
        collections::VecDeque,
        ffi::{OsStr, c_void},
        fs,
        mem::size_of,
        os::windows::ffi::OsStrExt,
        path::{Path, PathBuf},
        process::Command,
        sync::{
            Mutex, OnceLock,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result, anyhow, bail};
    use windows::Win32::{
        Foundation::{
            CloseHandle, ERROR_CALL_NOT_IMPLEMENTED, ERROR_CANCELLED, ERROR_NO_TOKEN,
            ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, HANDLE, HLOCAL, LocalFree,
            NO_ERROR, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{
            ACL,
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
                SE_FILE_OBJECT, SetNamedSecurityInfoW,
            },
            DACL_SECURITY_INFORMATION, DuplicateTokenEx, GetSecurityDescriptorDacl,
            GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
            SecurityImpersonation, SetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_ADJUST_SESSIONID,
            TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE,
            TOKEN_LINKED_TOKEN, TOKEN_QUERY, TokenElevation, TokenElevationType, TokenLinkedToken,
            TokenPrimary, TokenSessionId, TokenUIAccess,
        },
        System::{
            Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
            RemoteDesktop::{
                WTSGetActiveConsoleSessionId, WTSQueryUserToken, WTSSESSION_NOTIFICATION,
            },
            Services::{
                ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
                CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
                RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE,
                SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO,
                SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
                SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION,
                SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
                SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
                SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
                SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONS_FLAG, SERVICE_FAILURE_ACTIONSW,
                SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
                SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STATUS_PROCESS,
                SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
                SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
                StartServiceW,
            },
            Threading::{
                CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
                GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken,
                PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
            },
        },
        UI::{
            Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::{
                SW_HIDE, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_SESSION_LOCK,
                WTS_SESSION_LOGOFF, WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
            },
        },
    };
    use windows_core::{BOOL, PCWSTR, PWSTR};

    use super::{
        CONFIG_DIR_SDDL, DEFAULT_SERVICE_CONFIG_PATH, LEGACY_ELEVATED_TASK_NAME,
        SERVICE_CONFIG_FILE_SDDL, SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME, SERVICE_NAME,
        SERVICE_SUPPORT_DIR, SessionChangeKind, SupervisorAction, WindowsDesktopTarget,
        WorkerSessionTarget, WorkerSupervisorState, build_sc_failure_args,
        build_service_binary_path, build_uac_install_parameters, build_worker_command_line,
        normalize_windows_service_config, resolve_ipc_endpoint, service_status_from_win32_state,
    };
    use crate::host_service::{
        HostServiceClient, IpcEndpoint, ServiceActionResult, ServiceConfig, ServicePlatformStatus,
    };

    const MAXIMUM_ALLOWED_TOKEN: TOKEN_ACCESS_MASK = TOKEN_ACCESS_MASK(0x0200_0000);
    const WORKER_GRACEFUL_STOP_MS: u32 = 2_500;

    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn new(handle: HANDLE) -> Option<Self> {
            if handle.is_invalid() || handle.0.is_null() {
                None
            } else {
                Some(Self(handle))
            }
        }

        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedScHandle(SC_HANDLE);

    impl OwnedScHandle {
        fn raw(&self) -> SC_HANDLE {
            self.0
        }
    }

    impl Drop for OwnedScHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseServiceHandle(self.0);
                }
            }
        }
    }

    struct OwnedEnvBlock(*mut c_void);

    impl OwnedEnvBlock {
        fn ptr(&self) -> *const c_void {
            self.0.cast_const()
        }
    }

    impl Drop for OwnedEnvBlock {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = DestroyEnvironmentBlock(self.0.cast_const());
                }
            }
        }
    }

    struct OwnedLocalAlloc(*mut c_void);

    impl Drop for OwnedLocalAlloc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0)));
                }
            }
        }
    }

    fn wide_null(raw: &str) -> Vec<u16> {
        OsStr::new(raw)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn error_matches_win32(err: &windows_core::Error, code: u32) -> bool {
        let raw = err.code().0 as u32;
        raw == code || (raw & 0xFFFF) == code
    }

    fn apply_sddl_to_path(path: &Path, sddl: &str) -> Result<()> {
        let sddl_wide = wide_null(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl_wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .with_context(|| {
                format!("ConvertStringSecurityDescriptorToSecurityDescriptorW failed for {sddl}")
            })?;
        }
        let _sd_guard = OwnedLocalAlloc(sd.0);

        let mut dacl_present = BOOL(0);
        let mut dacl_defaulted = BOOL(0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        unsafe {
            GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted)
                .context("GetSecurityDescriptorDacl failed")?;
        }
        if !dacl_present.as_bool() || dacl.is_null() {
            bail!("Security descriptor parsed from SDDL contained no DACL");
        }

        let path_wide = wide_path(path);
        let win_err = unsafe {
            SetNamedSecurityInfoW(
                PCWSTR(path_wide.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl.cast_const()),
                None,
            )
        };
        if win_err != NO_ERROR {
            bail!(
                "SetNamedSecurityInfoW failed on {} (error {})",
                path.display(),
                win_err.0
            );
        }
        Ok(())
    }

    pub fn is_current_process_elevated() -> bool {
        let mut raw_token = HANDLE::default();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
        if opened.is_err() {
            return false;
        }
        let Some(token) = OwnedHandle::new(raw_token) else {
            return false;
        };
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token.raw(),
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
        };
        ok.is_ok() && elevation.TokenIsElevated != 0
    }

    #[allow(dead_code)]
    pub fn query_service_status() -> ServicePlatformStatus {
        let Ok(scm_raw) =
            (unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) })
        else {
            return ServicePlatformStatus::NotInstalled;
        };
        let scm = OwnedScHandle(scm_raw);
        let name_wide = wide_null(SERVICE_NAME);
        let svc_raw = match unsafe {
            OpenServiceW(scm.raw(), PCWSTR(name_wide.as_ptr()), SERVICE_QUERY_STATUS)
        } {
            Ok(handle) => handle,
            Err(err) => {
                if error_matches_win32(&err, ERROR_SERVICE_DOES_NOT_EXIST.0) {
                    return ServicePlatformStatus::NotInstalled;
                }
                return ServicePlatformStatus::NotInstalled;
            }
        };
        let svc = OwnedScHandle(svc_raw);
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut bytes_needed = 0u32;
        let buf = unsafe {
            std::slice::from_raw_parts_mut(
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                size_of::<SERVICE_STATUS_PROCESS>(),
            )
        };
        if unsafe {
            QueryServiceStatusEx(
                svc.raw(),
                SC_STATUS_PROCESS_INFO,
                Some(buf),
                &mut bytes_needed,
            )
        }
        .is_err()
        {
            return ServicePlatformStatus::Installed { running: false };
        }
        service_status_from_win32_state(status.dwCurrentState.0)
    }

    struct ServiceLaunchContext {
        config_path: PathBuf,
        ipc_endpoint: String,
    }

    struct ScmControlState {
        status_handle: AtomicUsize,
        stop_requested: AtomicBool,
        events: Mutex<VecDeque<SessionChangeKind>>,
    }

    static SERVICE_LAUNCH_CTX: OnceLock<ServiceLaunchContext> = OnceLock::new();
    static SCM_CONTROL_STATE: OnceLock<ScmControlState> = OnceLock::new();

    fn scm_control() -> &'static ScmControlState {
        SCM_CONTROL_STATE.get_or_init(|| ScmControlState {
            status_handle: AtomicUsize::new(0),
            stop_requested: AtomicBool::new(false),
            events: Mutex::new(VecDeque::new()),
        })
    }

    fn report_service_status(
        status_handle: SERVICE_STATUS_HANDLE,
        state: SERVICE_STATUS_CURRENT_STATE,
        controls_accepted: u32,
        win32_exit_code: u32,
        checkpoint: u32,
        wait_hint_ms: u32,
    ) {
        if status_handle.is_invalid() {
            return;
        }
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls_accepted,
            dwWin32ExitCode: win32_exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: checkpoint,
            dwWaitHint: wait_hint_ms,
        };
        unsafe {
            let _ = SetServiceStatus(status_handle, &status);
        }
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        event_type: u32,
        event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                let ctrl = scm_control();
                ctrl.stop_requested.store(true, Ordering::SeqCst);
                let handle = SERVICE_STATUS_HANDLE(
                    ctrl.status_handle.load(Ordering::Acquire) as *mut c_void
                );
                report_service_status(handle, SERVICE_STOP_PENDING, 0, 0, 1, 5_000);
                NO_ERROR.0
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
            SERVICE_CONTROL_SESSIONCHANGE => {
                if !event_data.is_null() {
                    let notif = unsafe { *(event_data as *const WTSSESSION_NOTIFICATION) };
                    let sid = notif.dwSessionId;
                    let kind = match event_type {
                        WTS_CONSOLE_CONNECT => Some(SessionChangeKind::ConsoleConnect(sid)),
                        WTS_CONSOLE_DISCONNECT => Some(SessionChangeKind::ConsoleDisconnect(sid)),
                        WTS_SESSION_LOGON => Some(SessionChangeKind::SessionLogon(sid)),
                        WTS_SESSION_LOGOFF => Some(SessionChangeKind::SessionLogoff(sid)),
                        WTS_SESSION_LOCK => Some(SessionChangeKind::SessionLock(sid)),
                        WTS_SESSION_UNLOCK => Some(SessionChangeKind::SessionUnlock(sid)),
                        _ => None,
                    };
                    if let Some(ev) = kind
                        && let Ok(mut queue) = scm_control().events.lock()
                    {
                        queue.push_back(ev);
                    }
                }
                NO_ERROR.0
            }
            _ => ERROR_CALL_NOT_IMPLEMENTED.0,
        }
    }

    fn probe_session_has_user_token(session_id: u32) -> bool {
        if session_id == super::INVALID_SESSION_ID || session_id == 0 {
            return false;
        }
        let mut raw_token = HANDLE::default();
        let res = unsafe { WTSQueryUserToken(session_id, &mut raw_token) };
        if res.is_ok() {
            let _guard = OwnedHandle::new(raw_token);
            return true;
        }
        false
    }

    fn enable_token_ui_access(token: HANDLE) -> Result<()> {
        let ui_access: u32 = 1;
        unsafe {
            SetTokenInformation(
                token,
                TokenUIAccess,
                (&ui_access as *const u32).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
            .context("SetTokenInformation(TokenUIAccess=1) failed")
        }
    }

    fn maybe_resolve_linked_elevated_token(user_token: HANDLE) -> Option<OwnedHandle> {
        let mut elevation_type = TOKEN_ELEVATION_TYPE::default();
        let mut returned = 0u32;
        if unsafe {
            GetTokenInformation(
                user_token,
                TokenElevationType,
                Some((&mut elevation_type as *mut TOKEN_ELEVATION_TYPE).cast::<c_void>()),
                size_of::<TOKEN_ELEVATION_TYPE>() as u32,
                &mut returned,
            )
        }
        .is_err()
        {
            return None;
        }
        if !super::should_prefer_linked_elevated_token(elevation_type.0 as u32) {
            return None;
        }
        let mut linked = TOKEN_LINKED_TOKEN::default();
        let mut linked_returned = 0u32;
        if unsafe {
            GetTokenInformation(
                user_token,
                TokenLinkedToken,
                Some((&mut linked as *mut TOKEN_LINKED_TOKEN).cast::<c_void>()),
                size_of::<TOKEN_LINKED_TOKEN>() as u32,
                &mut linked_returned,
            )
        }
        .is_err()
        {
            return None;
        }
        OwnedHandle::new(linked.LinkedToken)
    }

    fn acquire_local_system_session_token(session_id: u32) -> Result<OwnedHandle> {
        let mut raw_self = HANDLE::default();
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_SESSIONID | TOKEN_ASSIGN_PRIMARY,
                &mut raw_self,
            )
            .context("OpenProcessToken(LocalSystem) failed")?;
        }
        let self_token = OwnedHandle::new(raw_self)
            .ok_or_else(|| anyhow!("LocalSystem token handle invalid"))?;

        let mut raw_primary = HANDLE::default();
        unsafe {
            DuplicateTokenEx(
                self_token.raw(),
                MAXIMUM_ALLOWED_TOKEN,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut raw_primary,
            )
            .context("DuplicateTokenEx(LocalSystem) failed")?;
        }
        let primary = OwnedHandle::new(raw_primary)
            .ok_or_else(|| anyhow!("Duplicated LocalSystem token handle invalid"))?;

        unsafe {
            SetTokenInformation(
                primary.raw(),
                TokenSessionId,
                (&session_id as *const u32).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
            .with_context(|| format!("SetTokenInformation(TokenSessionId={session_id}) failed"))?;
        }
        if let Err(err) = enable_token_ui_access(primary.raw()) {
            eprintln!(
                "RemotersService warning: could not enable TokenUIAccess on LocalSystem token for session {session_id}: {err:#}"
            );
        }
        Ok(primary)
    }

    fn acquire_worker_token(
        target: WorkerSessionTarget,
    ) -> Result<(OwnedHandle, WindowsDesktopTarget)> {
        if target.use_local_system_token {
            let token = acquire_local_system_session_token(target.session_id)?;
            return Ok((token, WindowsDesktopTarget::Winlogon));
        }

        let mut raw_user = HANDLE::default();
        match unsafe { WTSQueryUserToken(target.session_id, &mut raw_user) } {
            Ok(()) => {
                let user_token = OwnedHandle::new(raw_user)
                    .ok_or_else(|| anyhow!("WTSQueryUserToken returned invalid handle"))?;
                let linked_elevated = maybe_resolve_linked_elevated_token(user_token.raw());

                let mut raw_primary = HANDLE::default();
                let mut used_linked = false;
                if let Some(linked) = linked_elevated.as_ref()
                    && unsafe {
                        DuplicateTokenEx(
                            linked.raw(),
                            MAXIMUM_ALLOWED_TOKEN,
                            None,
                            SecurityImpersonation,
                            TokenPrimary,
                            &mut raw_primary,
                        )
                    }
                    .is_ok()
                {
                    used_linked = true;
                } else {
                    unsafe {
                        DuplicateTokenEx(
                            user_token.raw(),
                            MAXIMUM_ALLOWED_TOKEN,
                            None,
                            SecurityImpersonation,
                            TokenPrimary,
                            &mut raw_primary,
                        )
                        .context("DuplicateTokenEx(UserToken) failed")?;
                    }
                }
                let primary = OwnedHandle::new(raw_primary)
                    .ok_or_else(|| anyhow!("Duplicated user token handle invalid"))?;
                let ui_access_ok = match enable_token_ui_access(primary.raw()) {
                    Ok(()) => true,
                    Err(err) => {
                        eprintln!(
                            "RemotersService warning: could not enable TokenUIAccess on user token for session {}: {err:#}",
                            target.session_id
                        );
                        false
                    }
                };
                eprintln!(
                    "RemotersService prepared interactive worker token for session {} (linked_elevated={used_linked}, ui_access={ui_access_ok})",
                    target.session_id
                );
                Ok((primary, target.desktop))
            }
            Err(err) if error_matches_win32(&err, ERROR_NO_TOKEN.0) => {
                // No user logged in yet (login screen): fall back to LocalSystem targeting
                // the active console session on winsta0\winlogon.
                let token = acquire_local_system_session_token(target.session_id)?;
                Ok((token, WindowsDesktopTarget::Winlogon))
            }
            Err(err) => Err(anyhow!(
                "WTSQueryUserToken(session={}) failed: {err}",
                target.session_id
            )),
        }
    }

    struct RunningWorker {
        process: OwnedHandle,
        pid: u32,
        target: WorkerSessionTarget,
    }

    impl RunningWorker {
        fn is_alive(&self, wait_ms: u32) -> bool {
            let status = unsafe { WaitForSingleObject(self.process.raw(), wait_ms) };
            status == WAIT_TIMEOUT
        }

        fn stop_gracefully(&self, ipc_endpoint: &str) {
            if let Ok(endpoint) = IpcEndpoint::parse(ipc_endpoint) {
                let client = HostServiceClient::new(endpoint);
                let _ = client.shutdown();
            }
            let waited =
                unsafe { WaitForSingleObject(self.process.raw(), WORKER_GRACEFUL_STOP_MS) };
            if waited != WAIT_OBJECT_0 {
                unsafe {
                    let _ = TerminateProcess(self.process.raw(), 0);
                    let _ = WaitForSingleObject(self.process.raw(), 2_000);
                }
            }
        }
    }

    fn spawn_session_worker(
        exe: &Path,
        config_path: &Path,
        ipc_endpoint: &str,
        target: WorkerSessionTarget,
    ) -> Result<RunningWorker> {
        let (primary_token, actual_desktop) = acquire_worker_token(target)?;
        let config_dir = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(SERVICE_SUPPORT_DIR));

        let mut env_ptr: *mut c_void = std::ptr::null_mut();
        let env_block = unsafe {
            if CreateEnvironmentBlock(&mut env_ptr, Some(primary_token.raw()), false).is_ok()
                && !env_ptr.is_null()
            {
                Some(OwnedEnvBlock(env_ptr))
            } else {
                None
            }
        };

        let cmd_str = build_worker_command_line(exe, config_path, ipc_endpoint, config_dir);
        let mut cmd_wide = wide_null(&cmd_str);
        let mut desktop_wide = wide_null(actual_desktop.desktop_name());
        let cwd_wide = exe
            .parent()
            .map(wide_path)
            .unwrap_or_else(|| wide_null(SERVICE_SUPPORT_DIR));

        let startup_info = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop_wide.as_mut_ptr()),
            ..Default::default()
        };
        let mut proc_info = PROCESS_INFORMATION::default();
        let mut creation_flags = CREATE_NO_WINDOW;
        if env_block.is_some() {
            creation_flags |= CREATE_UNICODE_ENVIRONMENT;
        }

        unsafe {
            CreateProcessAsUserW(
                Some(primary_token.raw()),
                PCWSTR::null(),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                creation_flags,
                env_block.as_ref().map(OwnedEnvBlock::ptr),
                PCWSTR(cwd_wide.as_ptr()),
                &startup_info,
                &mut proc_info,
            )
            .with_context(|| {
                format!(
                    "CreateProcessAsUserW failed for session {} ({})",
                    target.session_id,
                    actual_desktop.desktop_name()
                )
            })?;
        }

        let _thread_guard = OwnedHandle::new(proc_info.hThread);
        let process = OwnedHandle::new(proc_info.hProcess)
            .ok_or_else(|| anyhow!("CreateProcessAsUserW returned invalid process handle"))?;
        Ok(RunningWorker {
            process,
            pid: proc_info.dwProcessId,
            target,
        })
    }

    fn run_session_supervisor(
        status_handle: SERVICE_STATUS_HANDLE,
        config_path: &Path,
        ipc_endpoint: &str,
    ) {
        let exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => {
                eprintln!("RemotersService could not locate current executable: {err}");
                report_service_status(status_handle, SERVICE_STOPPED, 0, 1, 0, 0);
                return;
            }
        };

        let accepted = SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE;
        report_service_status(status_handle, SERVICE_RUNNING, accepted, 0, 0, 0);

        let started_at = Instant::now();
        let mut state = WorkerSupervisorState::new();
        let mut worker: Option<RunningWorker> = None;

        loop {
            let now_ms = started_at.elapsed().as_millis() as u64;

            if scm_control().stop_requested.load(Ordering::Acquire) {
                state.request_stop();
            }

            if let Ok(mut queue) = scm_control().events.lock() {
                while let Some(ev) = queue.pop_front() {
                    state.on_session_change(ev, now_ms);
                }
            }

            let active_session = unsafe { WTSGetActiveConsoleSessionId() };
            let has_user_token = probe_session_has_user_token(active_session);
            state.sync_console_session(active_session, has_user_token);

            let worker_alive = match worker.as_ref() {
                Some(running) => {
                    if running.is_alive(0) {
                        true
                    } else {
                        let exited_pid = running.pid;
                        worker = None;
                        state.on_worker_exited(now_ms, false);
                        eprintln!(
                            "RemotersService worker (PID {exited_pid}) exited; failures={}",
                            state.consecutive_failures
                        );
                        false
                    }
                }
                None => false,
            };

            match state.reconcile(worker_alive, now_ms) {
                SupervisorAction::StopWorker => {
                    if let Some(running) = worker.take() {
                        eprintln!(
                            "RemotersService stopping worker PID {} (session {}, {:?})",
                            running.pid, running.target.session_id, running.target.desktop
                        );
                        running.stop_gracefully(ipc_endpoint);
                        state.on_worker_exited(started_at.elapsed().as_millis() as u64, true);
                    }
                }
                SupervisorAction::StartWorker(target) => {
                    match spawn_session_worker(&exe, config_path, ipc_endpoint, target) {
                        Ok(spawned) => {
                            eprintln!(
                                "RemotersService spawned worker PID {} for session {} ({})",
                                spawned.pid,
                                target.session_id,
                                target.desktop.desktop_name()
                            );
                            state
                                .on_worker_started(target, started_at.elapsed().as_millis() as u64);
                            worker = Some(spawned);
                        }
                        Err(err) => {
                            eprintln!("RemotersService failed to spawn worker: {err:#}");
                            state.on_worker_spawn_failed(started_at.elapsed().as_millis() as u64);
                        }
                    }
                }
                SupervisorAction::Wait(wait_ms) => {
                    let wait_ms = wait_ms.clamp(50, 500) as u32;
                    if let Some(running) = worker.as_ref() {
                        if !running.is_alive(wait_ms) {
                            let exited_pid = running.pid;
                            worker = None;
                            state.on_worker_exited(started_at.elapsed().as_millis() as u64, false);
                            eprintln!(
                                "RemotersService worker (PID {exited_pid}) exited during wait; failures={}",
                                state.consecutive_failures
                            );
                        }
                    } else {
                        thread::sleep(Duration::from_millis(u64::from(wait_ms)));
                    }
                }
                SupervisorAction::Exit => break,
            }
        }

        if let Some(running) = worker.take() {
            running.stop_gracefully(ipc_endpoint);
        }
        report_service_status(status_handle, SERVICE_STOPPED, 0, 0, 0, 0);
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let name_wide = wide_null(SERVICE_NAME);
        let status_handle = match unsafe {
            RegisterServiceCtrlHandlerExW(
                PCWSTR(name_wide.as_ptr()),
                Some(service_ctrl_handler),
                None,
            )
        } {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!("RegisterServiceCtrlHandlerExW failed: {err}");
                return;
            }
        };

        let ctrl = scm_control();
        ctrl.status_handle
            .store(status_handle.0 as usize, Ordering::Release);
        ctrl.stop_requested.store(false, Ordering::Release);
        if let Ok(mut queue) = ctrl.events.lock() {
            queue.clear();
        }

        report_service_status(status_handle, SERVICE_START_PENDING, 0, 0, 1, 5_000);

        let (config_path, ipc_endpoint) = match SERVICE_LAUNCH_CTX.get() {
            Some(ctx) => (ctx.config_path.clone(), ctx.ipc_endpoint.clone()),
            None => (
                PathBuf::from(DEFAULT_SERVICE_CONFIG_PATH),
                resolve_ipc_endpoint(None),
            ),
        };

        run_session_supervisor(status_handle, &config_path, &ipc_endpoint);
    }

    pub fn run_windows_service(startup: &crate::cli::StartupOptions) -> Result<()> {
        let config_path = startup
            .service_config
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SERVICE_CONFIG_PATH));
        let ipc_endpoint = resolve_ipc_endpoint(startup.ipc_endpoint.as_deref());
        let _ = SERVICE_LAUNCH_CTX.set(ServiceLaunchContext {
            config_path,
            ipc_endpoint,
        });

        let mut service_name_wide = wide_null(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(service_name_wide.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];

        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr())
                .context("StartServiceCtrlDispatcherW failed (must be launched by Windows SCM)")?;
        }
        Ok(())
    }

    pub fn run_windows_service_worker(startup: &crate::cli::StartupOptions) -> Result<()> {
        let config_path = startup
            .service_config
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_SERVICE_CONFIG_PATH));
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
        let ipc_endpoint =
            IpcEndpoint::parse(&resolve_ipc_endpoint(startup.ipc_endpoint.as_deref()))?;
        crate::headless::run_headless_host_with_service_config(&service_cfg, Some(ipc_endpoint))
    }

    fn stop_service_and_wait(svc: SC_HANDLE, timeout: Duration) {
        let mut status = SERVICE_STATUS::default();
        let _ = unsafe { ControlService(svc, SERVICE_CONTROL_STOP, &mut status) };
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let mut proc_status = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let buf = unsafe {
                std::slice::from_raw_parts_mut(
                    (&mut proc_status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )
            };
            if unsafe { QueryServiceStatusEx(svc, SC_STATUS_PROCESS_INFO, Some(buf), &mut needed) }
                .is_ok()
                && proc_status.dwCurrentState == SERVICE_STOPPED
            {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn wait_for_service_running(svc: SC_HANDLE, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let mut proc_status = SERVICE_STATUS_PROCESS::default();
            let mut needed = 0u32;
            let buf = unsafe {
                std::slice::from_raw_parts_mut(
                    (&mut proc_status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )
            };
            if unsafe { QueryServiceStatusEx(svc, SC_STATUS_PROCESS_INFO, Some(buf), &mut needed) }
                .is_ok()
                && proc_status.dwCurrentState == SERVICE_RUNNING
            {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn disable_legacy_elevated_scheduled_task() {
        let _ = Command::new("schtasks.exe")
            .args(["/End", "/TN", LEGACY_ELEVATED_TASK_NAME])
            .output();
        let _ = Command::new("schtasks.exe")
            .args(["/Change", "/TN", LEGACY_ELEVATED_TASK_NAME, "/DISABLE"])
            .output();
    }

    fn configure_service_metadata_and_recovery(svc: SC_HANDLE) {
        let mut desc_wide = wide_null(SERVICE_DESCRIPTION);
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(desc_wide.as_mut_ptr()),
        };
        unsafe {
            let _ = ChangeServiceConfig2W(
                svc,
                SERVICE_CONFIG_DESCRIPTION,
                Some((&desc as *const SERVICE_DESCRIPTIONW).cast::<c_void>()),
            );
        }

        let mut actions = [
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 5_000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 10_000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 30_000,
            },
        ];
        let failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        let failure_ok = unsafe {
            ChangeServiceConfig2W(
                svc,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                Some((&failure as *const SERVICE_FAILURE_ACTIONSW).cast::<c_void>()),
            )
            .is_ok()
        };
        if failure_ok {
            let flag = SERVICE_FAILURE_ACTIONS_FLAG {
                fFailureActionsOnNonCrashFailures: BOOL(1),
            };
            unsafe {
                let _ = ChangeServiceConfig2W(
                    svc,
                    SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
                    Some((&flag as *const SERVICE_FAILURE_ACTIONS_FLAG).cast::<c_void>()),
                );
            }
        } else {
            let args = build_sc_failure_args(SERVICE_NAME);
            let _ = Command::new("sc.exe").args(&args).output();
        }
    }

    fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Could not create directory {}", parent.display()))?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, bytes)
            .with_context(|| format!("Could not write temporary file {}", tmp.display()))?;
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp, path).with_context(|| format!("Could not replace {}", path.display()))?;
        Ok(())
    }

    fn migrate_user_account_json(user_config_dir: Option<&Path>, support_dir: &Path) {
        let target = support_dir.join("account.json");
        let candidate = user_config_dir
            .map(|dir| dir.join("account.json"))
            .or_else(|| {
                std::env::var_os("APPDATA")
                    .map(PathBuf::from)
                    .map(|base| base.join("remoters").join("account.json"))
            });
        let Some(src) = candidate.filter(|p| p.is_file()) else {
            return;
        };
        let existing = crate::host_service::load_existing_account_storage(&target);
        if let Some(user_account) = crate::host_service::load_existing_account_storage(&src) {
            if let Some(merged) = crate::host_service::merge_migrated_account_storage(
                existing.as_ref(),
                &user_account,
            ) && let Ok(bytes) = serde_json::to_vec_pretty(&merged)
            {
                let _ = write_file_atomic(&target, &bytes);
            }
            return;
        }
        if !target.exists()
            && let Ok(bytes) = fs::read(&src)
        {
            let _ = write_file_atomic(&target, &bytes);
        }
    }

    pub fn install_service_elevated(
        staged_config: Option<&Path>,
        user_config_dir: Option<&Path>,
        ipc_endpoint_override: Option<&str>,
    ) -> Result<()> {
        if !is_current_process_elevated() {
            bail!("--windows-install-service requires Administrator privileges");
        }

        let support_dir = Path::new(SERVICE_SUPPORT_DIR);
        fs::create_dir_all(support_dir)
            .with_context(|| format!("Could not create {}", support_dir.display()))?;
        apply_sddl_to_path(support_dir, CONFIG_DIR_SDDL)?;

        let target_config_path = Path::new(DEFAULT_SERVICE_CONFIG_PATH);
        let loaded = match staged_config {
            Some(path) if path != target_config_path && path.exists() => {
                ServiceConfig::load_from(path)?
            }
            _ if target_config_path.exists() => ServiceConfig::load_from(target_config_path)?,
            _ => ServiceConfig::default(),
        };
        let normalized = normalize_windows_service_config(loaded);
        let json = serde_json::to_vec_pretty(&normalized)?;
        write_file_atomic(target_config_path, &json)?;
        apply_sddl_to_path(target_config_path, SERVICE_CONFIG_FILE_SDDL)?;

        migrate_user_account_json(user_config_dir, support_dir);

        // Cleanly stop/disable legacy RemotersHostElevated scheduled task ONLY during explicit install/migration.
        disable_legacy_elevated_scheduled_task();

        let exe =
            std::env::current_exe().context("Could not determine current remoters.exe path")?;
        let ipc_endpoint = resolve_ipc_endpoint(ipc_endpoint_override);
        let binary_path_str = build_service_binary_path(&exe, target_config_path, &ipc_endpoint);

        let scm_raw =
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .context("OpenSCManagerW failed")?;
        let scm = OwnedScHandle(scm_raw);

        let name_wide = wide_null(SERVICE_NAME);
        let display_wide = wide_null(SERVICE_DISPLAY_NAME);
        let bin_wide = wide_null(&binary_path_str);

        let svc = match unsafe {
            OpenServiceW(scm.raw(), PCWSTR(name_wide.as_ptr()), SERVICE_ALL_ACCESS)
        } {
            Ok(existing_raw) => {
                let existing = OwnedScHandle(existing_raw);
                stop_service_and_wait(existing.raw(), Duration::from_secs(10));
                unsafe {
                    ChangeServiceConfigW(
                        existing.raw(),
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(bin_wide.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR(display_wide.as_ptr()),
                    )
                    .context("ChangeServiceConfigW failed")?;
                }
                existing
            }
            Err(err) if error_matches_win32(&err, ERROR_SERVICE_DOES_NOT_EXIST.0) => {
                let created_raw = unsafe {
                    CreateServiceW(
                        scm.raw(),
                        PCWSTR(name_wide.as_ptr()),
                        PCWSTR(display_wide.as_ptr()),
                        SERVICE_ALL_ACCESS,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(bin_wide.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(), // LocalSystem
                        PCWSTR::null(),
                    )
                    .context("CreateServiceW failed")?
                };
                OwnedScHandle(created_raw)
            }
            Err(err) => return Err(anyhow!("OpenServiceW failed: {err}")),
        };

        configure_service_metadata_and_recovery(svc.raw());

        if let Err(err) = unsafe { StartServiceW(svc.raw(), None) }
            && !error_matches_win32(&err, ERROR_SERVICE_ALREADY_RUNNING.0)
        {
            return Err(anyhow!("StartServiceW failed: {err}"));
        }
        wait_for_service_running(svc.raw(), Duration::from_secs(5));
        Ok(())
    }

    pub fn uninstall_service_elevated() -> Result<()> {
        if !is_current_process_elevated() {
            bail!("--windows-uninstall-service requires Administrator privileges");
        }
        let scm_raw =
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .context("OpenSCManagerW failed")?;
        let scm = OwnedScHandle(scm_raw);
        let name_wide = wide_null(SERVICE_NAME);
        let svc_raw = match unsafe {
            OpenServiceW(scm.raw(), PCWSTR(name_wide.as_ptr()), SERVICE_ALL_ACCESS)
        } {
            Ok(handle) => handle,
            Err(err) if error_matches_win32(&err, ERROR_SERVICE_DOES_NOT_EXIST.0) => return Ok(()),
            Err(err) => return Err(anyhow!("OpenServiceW failed: {err}")),
        };
        let svc = OwnedScHandle(svc_raw);
        stop_service_and_wait(svc.raw(), Duration::from_secs(10));
        unsafe {
            DeleteService(svc.raw()).context("DeleteService failed")?;
        }
        Ok(())
    }

    pub fn run_windows_install_service(startup: &crate::cli::StartupOptions) -> Result<()> {
        install_service_elevated(
            startup.service_config.as_deref(),
            startup.config_dir.as_deref(),
            startup.ipc_endpoint.as_deref(),
        )
    }

    pub fn run_windows_uninstall_service(_startup: &crate::cli::StartupOptions) -> Result<()> {
        uninstall_service_elevated()
    }

    #[allow(dead_code)]
    fn run_elevated_self(parameters: &str) -> std::result::Result<(), (String, bool)> {
        let exe = std::env::current_exe()
            .map_err(|err| (format!("Could not locate remoters.exe: {err}"), false))?;
        let verb_wide = wide_null("runas");
        let exe_wide = wide_path(&exe);
        let params_wide = wide_null(parameters);

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb_wide.as_ptr()),
            lpFile: PCWSTR(exe_wide.as_ptr()),
            lpParameters: PCWSTR(params_wide.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };

        if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
            if error_matches_win32(&err, ERROR_CANCELLED.0) {
                return Err(("Authorization cancelled".to_owned(), true));
            }
            return Err((format!("UAC elevation failed: {err}"), false));
        }

        let Some(proc_handle) = OwnedHandle::new(sei.hProcess) else {
            return Ok(());
        };
        unsafe {
            let _ = WaitForSingleObject(proc_handle.raw(), INFINITE);
        }
        let mut exit_code = 0u32;
        if unsafe { GetExitCodeProcess(proc_handle.raw(), &mut exit_code) }.is_ok()
            && exit_code != 0
        {
            return Err((
                format!("Elevated service installer exited with code {exit_code}"),
                false,
            ));
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn install_service_with_uac_prompt(config: &ServiceConfig) -> ServiceActionResult {
        let normalized = normalize_windows_service_config(config.clone());
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp_cfg = std::env::temp_dir().join(format!(
            "remoters-win-service-{}-{nanos}.json",
            std::process::id()
        ));
        let raw_json = match serde_json::to_vec_pretty(&normalized) {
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

        let user_config_dir = remoters_core::account::app_config_dir().ok();
        let (outcome, cancelled) = if is_current_process_elevated() {
            match install_service_elevated(Some(&temp_cfg), user_config_dir.as_deref(), None) {
                Ok(()) => (Ok(()), false),
                Err(err) => (Err(format!("{err:#}")), false),
            }
        } else {
            let params = build_uac_install_parameters(&temp_cfg, user_config_dir.as_deref());
            match run_elevated_self(&params) {
                Ok(()) => (Ok(()), false),
                Err((msg, cancelled)) => (Err(msg), cancelled),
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

    #[allow(dead_code)]
    pub fn uninstall_service_with_uac_prompt() -> ServiceActionResult {
        let (outcome, cancelled) = if is_current_process_elevated() {
            match uninstall_service_elevated() {
                Ok(()) => (Ok(()), false),
                Err(err) => (Err(format!("{err:#}")), false),
            }
        } else {
            match run_elevated_self("--windows-uninstall-service") {
                Ok(()) => (Ok(()), false),
                Err((msg, cancelled)) => (Err(msg), cancelled),
            }
        };

        ServiceActionResult {
            install: false,
            status: query_service_status(),
            outcome,
            cancelled,
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unused_imports)]
pub use win32_runtime::{
    install_service_with_uac_prompt, is_current_process_elevated, query_service_status,
    uninstall_service_with_uac_prompt,
};

#[cfg(target_os = "windows")]
pub use win32_runtime::{
    run_windows_install_service, run_windows_service, run_windows_service_worker,
    run_windows_uninstall_service,
};

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        CONFIG_DIR_SDDL, DEFAULT_SERVICE_CONFIG_PATH, INVALID_SESSION_ID, MAX_RESTART_BACKOFF_MS,
        SERVICE_CONFIG_FILE_SDDL, SERVICE_NAME, SERVICE_SUPPORT_DIR, STABLE_RUN_RESET_MS,
        SessionChangeKind, SupervisorAction, WindowsDesktopTarget, WorkerSessionTarget,
        WorkerSupervisorState, build_sc_failure_args, build_service_binary_path,
        build_uac_install_parameters, build_windows_command_line, build_worker_command_line,
        compute_restart_backoff_ms, normalize_windows_service_config, parse_sc_query_state,
        service_status_from_win32_state, should_prefer_linked_elevated_token, windows_quote_arg,
        xml_escape,
    };
    use crate::host_service::{DEFAULT_WINDOWS_IPC_PIPE, ServiceConfig, ServicePlatformStatus};

    #[test]
    fn windows_command_line_quoting_and_xml_escaping_handle_edge_cases() {
        assert_eq!(windows_quote_arg("plain"), "plain");
        assert_eq!(windows_quote_arg(""), "\"\"");
        assert_eq!(
            windows_quote_arg(r"C:\Program Files\Remote.rs\remoters.exe"),
            r#""C:\Program Files\Remote.rs\remoters.exe""#
        );
        assert_eq!(windows_quote_arg(r#"say "hi"\"#), r#""say \"hi\"\\""#);
        assert_eq!(
            windows_quote_arg(r"C:\ProgramData\Remote.rs\"),
            r"C:\ProgramData\Remote.rs\"
        );
        assert_eq!(
            windows_quote_arg(r"C:\Program Files\Remote.rs\"),
            r#""C:\Program Files\Remote.rs\\""#
        );

        assert_eq!(
            xml_escape(r#"<Task name="A & B">'x'</Task>"#),
            "&lt;Task name=&quot;A &amp; B&quot;&gt;&apos;x&apos;&lt;/Task&gt;"
        );

        let bin_cmd = build_service_binary_path(
            Path::new(r"C:\Program Files\Remote.rs\remoters.exe"),
            Path::new(DEFAULT_SERVICE_CONFIG_PATH),
            DEFAULT_WINDOWS_IPC_PIPE,
        );
        assert_eq!(
            bin_cmd,
            r#""C:\Program Files\Remote.rs\remoters.exe" --windows-service --service-config C:\ProgramData\Remote.rs\service.json --ipc-endpoint \\.\pipe\remoters-service"#
        );

        let worker_cmd = build_worker_command_line(
            Path::new(r"C:\Program Files\Remote.rs\remoters.exe"),
            Path::new(DEFAULT_SERVICE_CONFIG_PATH),
            DEFAULT_WINDOWS_IPC_PIPE,
            Path::new(SERVICE_SUPPORT_DIR),
        );
        assert!(worker_cmd.contains("--windows-service-worker --headless --share"));
        assert!(worker_cmd.contains("--config-dir C:\\ProgramData\\Remote.rs"));
        assert!(worker_cmd.contains("--service-config C:\\ProgramData\\Remote.rs\\service.json"));
        assert!(worker_cmd.contains(r"--ipc-endpoint \\.\pipe\remoters-service"));

        let uac_params = build_uac_install_parameters(
            Path::new(r"C:\Users\Alice Smith\AppData\Local\Temp\cfg.json"),
            Some(Path::new(r"C:\Users\Alice Smith\AppData\Roaming\remoters")),
        );
        assert!(uac_params.contains("--windows-install-service"));
        assert!(uac_params.contains(r#""C:\Users\Alice Smith\AppData\Local\Temp\cfg.json""#));
        assert!(uac_params.contains(r#""C:\Users\Alice Smith\AppData\Roaming\remoters""#));

        let joined = build_windows_command_line(
            Path::new(r"C:\remoters.exe"),
            &["--share".into(), "with space".into()],
        );
        assert_eq!(joined, r#"C:\remoters.exe --share "with space""#);

        let failure_args = build_sc_failure_args(SERVICE_NAME);
        assert_eq!(failure_args[0], "failure");
        assert_eq!(failure_args[1], SERVICE_NAME);
        assert!(failure_args.iter().any(|arg| arg.contains("restart/5000")));
    }

    #[test]
    fn sddl_strings_never_grant_world_access() {
        assert!(!CONFIG_DIR_SDDL.contains("WD"));
        assert!(!SERVICE_CONFIG_FILE_SDDL.contains("WD"));
        assert!(CONFIG_DIR_SDDL.contains("SY"));
        assert!(CONFIG_DIR_SDDL.contains("BA"));
        assert!(SERVICE_CONFIG_FILE_SDDL.contains("FR;;;IU"));
    }

    #[test]
    fn service_config_serialization_and_defaults() {
        let cfg = normalize_windows_service_config(ServiceConfig {
            bind: Some("192.168.1.20:47821".to_owned()),
            display: Some("primary".to_owned()),
            view_only: false,
            control_mode: Some("single".to_owned()),
            privacy_screen: true,
            account_server: Some("http://100.64.0.10:8787".to_owned()),
            invite_file: None,
            config_dir: None,
        });
        assert_eq!(cfg.config_dir.as_deref(), Some(SERVICE_SUPPORT_DIR));
        assert_eq!(
            cfg.invite_file.as_deref(),
            Some(r"C:\ProgramData\Remote.rs\invite.txt")
        );
        let serialized = serde_json::to_string(&cfg).unwrap();
        let roundtrip: ServiceConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(roundtrip, cfg);
    }

    #[test]
    fn sc_query_and_win32_state_parsing() {
        assert_eq!(
            service_status_from_win32_state(4),
            ServicePlatformStatus::Installed { running: true }
        );
        assert_eq!(
            service_status_from_win32_state(1),
            ServicePlatformStatus::Installed { running: false }
        );

        let running_en = "SERVICE_NAME: RemotersService\n        TYPE               : 10  WIN32_OWN_PROCESS\n        STATE              : 4  RUNNING\n";
        assert_eq!(
            parse_sc_query_state(running_en),
            ServicePlatformStatus::Installed { running: true }
        );

        let stopped_zh = "SERVICE_NAME: RemotersService\n        状态              : 1  STOPPED\n";
        assert_eq!(
            parse_sc_query_state(stopped_zh),
            ServicePlatformStatus::Installed { running: false }
        );

        let missing = "[SC] EnumQueryServicesStatus:OpenService FAILED 1060:\nThe specified service does not exist as an installed service.\n";
        assert_eq!(
            parse_sc_query_state(missing),
            ServicePlatformStatus::NotInstalled
        );
    }

    #[test]
    fn supervisor_handover_covers_login_unlock_lock_switch_backoff_and_stop() {
        let mut sup = WorkerSupervisorState::new();

        // No active console session yet (Session 0 or INVALID_SESSION_ID).
        sup.sync_console_session(INVALID_SESSION_ID, false);
        assert_eq!(sup.desired_target(), None);
        assert!(matches!(sup.reconcile(false, 0), SupervisorAction::Wait(_)));

        // Boot at Windows login screen (session 1 active, no user token -> LocalSystem on winlogon).
        sup.sync_console_session(1, false);
        let login_target = WorkerSessionTarget {
            session_id: 1,
            desktop: WindowsDesktopTarget::Winlogon,
            use_local_system_token: true,
        };
        assert_eq!(
            sup.reconcile(false, 100),
            SupervisorAction::StartWorker(login_target)
        );
        assert_eq!(login_target.desktop.desktop_name(), r"winsta0\winlogon");
        sup.on_worker_started(login_target, 100);
        assert!(matches!(
            sup.reconcile(true, 200),
            SupervisorAction::Wait(_)
        ));

        // User logs into session 1 -> must stop Winlogon worker and spawn Default user worker.
        sup.on_session_change(SessionChangeKind::SessionLogon(1), 500);
        sup.sync_console_session(1, true);
        assert_eq!(sup.reconcile(true, 500), SupervisorAction::StopWorker);
        sup.on_worker_exited(550, true);
        let user_target = WorkerSessionTarget {
            session_id: 1,
            desktop: WindowsDesktopTarget::Default,
            use_local_system_token: false,
        };
        assert_eq!(user_target.desktop.desktop_name(), r"winsta0\default");
        assert_eq!(
            sup.reconcile(false, 550),
            SupervisorAction::StartWorker(user_target)
        );
        sup.on_worker_started(user_target, 550);

        // User locks screen -> handover back to LocalSystem on winsta0\winlogon.
        sup.on_session_change(SessionChangeKind::SessionLock(1), 2_000);
        assert_eq!(sup.reconcile(true, 2_000), SupervisorAction::StopWorker);
        sup.on_worker_exited(2_100, true);
        assert_eq!(
            sup.reconcile(false, 2_100),
            SupervisorAction::StartWorker(login_target)
        );
        sup.on_worker_started(login_target, 2_100);

        // User unlocks -> handover back to Default user session.
        sup.on_session_change(SessionChangeKind::SessionUnlock(1), 3_000);
        assert_eq!(sup.reconcile(true, 3_000), SupervisorAction::StopWorker);
        sup.on_worker_exited(3_100, true);
        assert_eq!(
            sup.reconcile(false, 3_100),
            SupervisorAction::StartWorker(user_target)
        );
        sup.on_worker_started(user_target, 3_100);

        // Fast user switch to session 2.
        sup.on_session_change(SessionChangeKind::ConsoleConnect(2), 4_000);
        sup.sync_console_session(2, true);
        assert_eq!(sup.reconcile(true, 4_000), SupervisorAction::StopWorker);
        sup.on_worker_exited(4_100, true);
        let session2 = WorkerSessionTarget {
            session_id: 2,
            desktop: WindowsDesktopTarget::Default,
            use_local_system_token: false,
        };
        assert_eq!(
            sup.reconcile(false, 4_100),
            SupervisorAction::StartWorker(session2)
        );
        sup.on_worker_started(session2, 4_100);

        // Crash loop exponential backoff: 1s, 2s, 4s, 8s, 15s, 30s cap.
        assert_eq!(compute_restart_backoff_ms(0), 0);
        assert_eq!(compute_restart_backoff_ms(1), 1_000);
        assert_eq!(compute_restart_backoff_ms(2), 2_000);
        assert_eq!(compute_restart_backoff_ms(3), 4_000);
        assert_eq!(compute_restart_backoff_ms(4), 8_000);
        assert_eq!(compute_restart_backoff_ms(5), 15_000);
        assert_eq!(compute_restart_backoff_ms(6), MAX_RESTART_BACKOFF_MS);
        assert_eq!(compute_restart_backoff_ms(20), MAX_RESTART_BACKOFF_MS);

        // Unexpected quick exit triggers backoff wait until now_ms >= 4_200 + 1_000.
        sup.on_worker_exited(4_200, false);
        assert_eq!(sup.consecutive_failures, 1);
        assert!(matches!(
            sup.reconcile(false, 4_500),
            SupervisorAction::Wait(_)
        ));
        assert_eq!(
            sup.reconcile(false, 5_200),
            SupervisorAction::StartWorker(session2)
        );
        sup.on_worker_started(session2, 5_200);

        // Stable run (>= 30s) resets backoff count back to 1 on a later exit.
        sup.on_worker_exited(5_200 + STABLE_RUN_RESET_MS + 100, false);
        assert_eq!(sup.consecutive_failures, 1);

        // Service stop cleanly terminates running worker, then exits.
        sup.on_worker_started(session2, 40_000);
        sup.request_stop();
        assert_eq!(sup.reconcile(true, 40_100), SupervisorAction::StopWorker);
        sup.on_worker_exited(40_200, true);
        assert_eq!(sup.reconcile(false, 40_200), SupervisorAction::Exit);
    }

    #[test]
    fn linked_elevated_token_only_replaces_limited_split_tokens() {
        assert!(!should_prefer_linked_elevated_token(0));
        assert!(!should_prefer_linked_elevated_token(1)); // TokenElevationTypeDefault
        assert!(!should_prefer_linked_elevated_token(2)); // TokenElevationTypeFull
        assert!(should_prefer_linked_elevated_token(3)); // TokenElevationTypeLimited
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_sddl_parses_and_status_query_succeeds_non_destructively() {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::Security::{
            ACL,
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            GetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR, TokenElevationTypeLimited,
        };
        use windows_core::{BOOL, PCWSTR};

        assert_eq!(
            super::WIN32_TOKEN_ELEVATION_TYPE_LIMITED,
            TokenElevationTypeLimited.0 as u32
        );

        for sddl in [CONFIG_DIR_SDDL, SERVICE_CONFIG_FILE_SDDL] {
            let wide: Vec<u16> = OsStr::new(sddl)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut sd = PSECURITY_DESCRIPTOR::default();
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(wide.as_ptr()),
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )
                .expect("SDDL should parse cleanly on Windows");
            }
            let mut dacl_present = BOOL(0);
            let mut dacl_defaulted = BOOL(0);
            let mut dacl: *mut ACL = std::ptr::null_mut();
            unsafe {
                GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted)
                    .expect("DACL should be extractable");
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
            assert!(dacl_present.as_bool(), "DACL must be present for {sddl}");
            assert!(!dacl.is_null(), "DACL pointer must be non-null for {sddl}");
        }

        let _elevated = super::is_current_process_elevated();
        let _status = super::query_service_status();
    }
}
