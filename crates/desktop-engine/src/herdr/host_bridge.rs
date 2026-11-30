//! Host-side `hc connect` discovery, privilege-dropped process spawning, and QUIC stream bridge.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use remoters_core::{AgentQuicRecv, AgentQuicSend, AgentStreamHandler};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub trait AsyncReadSend: AsyncRead + Unpin + Send {}
impl<T: AsyncRead + Unpin + Send> AsyncReadSend for T {}

pub trait AsyncWriteSend: AsyncWrite + Unpin + Send {}
impl<T: AsyncWrite + Unpin + Send> AsyncWriteSend for T {}

/// Locates the `hc` (`herdr-core`) CLI binary on this machine.
pub fn find_hc_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("REMOTERS_HC_PATH")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(explicit);
    }

    let exe_name = if cfg!(target_os = "windows") {
        "hc.exe"
    } else {
        "hc"
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(unix)]
    {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            candidates.push(home.join(".local/bin/hc"));
            candidates.push(home.join(".cargo/bin/hc"));
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/hc"));
        candidates.push(PathBuf::from("/usr/local/bin/hc"));
        candidates.push(PathBuf::from("/usr/bin/hc"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            candidates.push(local_app_data.join(r"Programs\herdr-core\hc.exe"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            candidates.push(profile.join(r".local\bin\hc.exe"));
            candidates.push(profile.join(r".cargo\bin\hc.exe"));
        }
        candidates.push(PathBuf::from(r"C:\Program Files\herdr-core\hc.exe"));
    }

    candidates.into_iter().find(|p| p.is_file())
}

pub struct HcConnectProcess {
    stdin: Option<Box<dyn AsyncWriteSend>>,
    stdout: Option<Box<dyn AsyncReadSend>>,
    kill_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl HcConnectProcess {
    pub fn split(
        &mut self,
    ) -> (
        Option<Box<dyn AsyncWriteSend>>,
        Option<Box<dyn AsyncReadSend>>,
    ) {
        (self.stdin.take(), self.stdout.take())
    }

    pub fn terminate(&mut self) {
        self.stdin.take();
        self.stdout.take();
        if let Some(kill) = self.kill_fn.take() {
            kill();
        }
    }
}

impl Drop for HcConnectProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Spawns `hc connect` on this machine, dropping administrator privileges on Windows
/// if the current process (e.g. `RemotersService` interactive worker) is elevated.
pub async fn spawn_hc_connect() -> Result<HcConnectProcess> {
    let hc_path = find_hc_binary().ok_or_else(|| {
        anyhow!(
            "`hc` (herdr-core) binary was not found. Install herdr-core to use Agent Terminals."
        )
    })?;

    #[cfg(target_os = "windows")]
    {
        if crate::windows_service::is_current_process_elevated() {
            // Fail closed: never spawn `hc.exe` or Coding Agent shells with elevated
            // Administrator/UIAccess privileges when running under an elevated service worker.
            return win32_spawn::spawn_hc_connect_medium_il(&hc_path).context(
                "Refusing to spawn elevated hc.exe after Medium-IL privilege drop failed",
            );
        }
        spawn_tokio_hc_connect(&hc_path)
    }

    #[cfg(not(target_os = "windows"))]
    {
        spawn_tokio_hc_connect(&hc_path)
    }
}

fn spawn_tokio_hc_connect(hc_path: &std::path::Path) -> Result<HcConnectProcess> {
    use std::process::Stdio;
    let mut cmd = tokio::process::Command::new(hc_path);
    cmd.arg("connect")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn `{} connect`.", hc_path.display()))?;
    let stdin = child.stdin.take().context("Missing hc connect stdin")?;
    let stdout = child.stdout.take().context("Missing hc connect stdout")?;
    let kill_fn: Box<dyn FnOnce() + Send> = Box::new(move || {
        let _ = child.start_kill();
    });

    Ok(HcConnectProcess {
        stdin: Some(Box::new(stdin)),
        stdout: Some(Box::new(stdout)),
        kill_fn: Some(kill_fn),
    })
}

/// Host-side `AgentStreamHandler` registered on `SessionHost` to bridge incoming
/// `AUX_AGENT` QUIC streams directly to `hc connect`.
pub fn make_host_agent_stream_handler() -> AgentStreamHandler {
    std::sync::Arc::new(
        |mut quic_send: AgentQuicSend, mut quic_recv: AgentQuicRecv| {
            Box::pin(async move {
                let mut proc_handle = spawn_hc_connect().await?;
                let (Some(mut hc_stdin), Some(mut hc_stdout)) = proc_handle.split() else {
                    anyhow::bail!("Failed to acquire hc connect stdio pipes.");
                };

                let upstream = async {
                    while let Some(chunk) = quic_recv.read_chunk(64 * 1024).await? {
                        if chunk.is_empty() {
                            continue;
                        }
                        hc_stdin.write_all(&chunk).await?;
                        hc_stdin.flush().await?;
                    }
                    let _ = hc_stdin.shutdown().await;
                    Ok::<_, anyhow::Error>(())
                };

                let downstream = async {
                    let mut buf = vec![0u8; 64 * 1024];
                    loop {
                        let n = hc_stdout.read(&mut buf).await?;
                        if n == 0 {
                            break;
                        }
                        quic_send.write_all(&buf[..n]).await?;
                    }
                    let _ = quic_send.finish();
                    Ok::<_, anyhow::Error>(())
                };

                tokio::select! {
                    res = upstream => res?,
                    res = downstream => res?,
                }
                proc_handle.terminate();
                Ok(())
            })
        },
    )
}

#[cfg(target_os = "windows")]
mod win32_spawn {
    use std::{
        ffi::{OsStr, c_void},
        fs::File,
        io::{Read, Write},
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, RawHandle},
        },
        path::Path,
    };

    use anyhow::{Context, Result, anyhow};
    use windows::Win32::{
        Foundation::{
            CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, LocalFree,
            SetHandleInformation,
        },
        Security::{
            Authorization::ConvertStringSidToSidW, CreateRestrictedToken, DuplicateTokenEx,
            GetLengthSid, LUA_TOKEN, PSID, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES,
            SecurityImpersonation, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
            TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL,
            TOKEN_QUERY, TokenIntegrityLevel, TokenPrimary, TokenUIAccess,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            Pipes::CreatePipe,
            Threading::{
                CreateProcessAsUserW, DETACHED_PROCESS, GetCurrentProcess, OpenProcessToken,
                PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
            },
        },
    };
    use windows_core::{BOOL, PCWSTR, PWSTR};

    use super::{AsyncReadSend, AsyncWriteSend, HcConnectProcess};
    use crate::windows_service::windows_quote_arg;

    const SE_GROUP_INTEGRITY_FLAG: u32 = 0x0000_0020;

    struct OwnedWinHandle(HANDLE);

    impl OwnedWinHandle {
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

        fn into_raw(self) -> HANDLE {
            let raw = self.0;
            std::mem::forget(self);
            raw
        }
    }

    impl Drop for OwnedWinHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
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

    fn create_medium_il_lua_token() -> Result<OwnedWinHandle> {
        let mut raw_cur = HANDLE::default();
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
                &mut raw_cur,
            )
            .context("OpenProcessToken failed")?;
        }
        let cur = OwnedWinHandle::new(raw_cur).ok_or_else(|| anyhow!("Invalid process token"))?;

        let mut raw_lua = HANDLE::default();
        unsafe {
            CreateRestrictedToken(cur.raw(), LUA_TOKEN, None, None, None, &mut raw_lua)
                .context("CreateRestrictedToken(LUA_TOKEN) failed")?;
        }
        let lua =
            OwnedWinHandle::new(raw_lua).ok_or_else(|| anyhow!("Invalid restricted token"))?;

        let mut raw_primary = HANDLE::default();
        unsafe {
            DuplicateTokenEx(
                lua.raw(),
                TOKEN_ASSIGN_PRIMARY
                    | TOKEN_DUPLICATE
                    | TOKEN_QUERY
                    | TOKEN_ADJUST_DEFAULT
                    | TOKEN_ADJUST_SESSIONID,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut raw_primary,
            )
            .context("DuplicateTokenEx(MediumIL) failed")?;
        }
        let primary = OwnedWinHandle::new(raw_primary)
            .ok_or_else(|| anyhow!("Invalid duplicated MediumIL token"))?;

        // Explicitly ensure Medium Integrity Level (S-1-16-8192) and clear UIAccess.
        let sid_wide = wide_null("S-1-16-8192");
        let mut medium_sid = PSID::default();
        unsafe {
            ConvertStringSidToSidW(PCWSTR(sid_wide.as_ptr()), &mut medium_sid)
                .context("ConvertStringSidToSidW(S-1-16-8192) failed")?;
        }
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: medium_sid,
                Attributes: SE_GROUP_INTEGRITY_FLAG,
            },
        };
        let sid_len = unsafe { GetLengthSid(medium_sid) };
        let set_il_res = unsafe {
            SetTokenInformation(
                primary.raw(),
                TokenIntegrityLevel,
                (&label as *const TOKEN_MANDATORY_LABEL).cast::<c_void>(),
                (size_of::<TOKEN_MANDATORY_LABEL>() as u32).saturating_add(sid_len),
            )
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(medium_sid.0)));
        }
        set_il_res.context("SetTokenInformation(TokenIntegrityLevel=Medium) failed")?;

        let ui_access_off: u32 = 0;
        let _ = unsafe {
            SetTokenInformation(
                primary.raw(),
                TokenUIAccess,
                (&ui_access_off as *const u32).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
        };
        Ok(primary)
    }

    pub fn spawn_hc_connect_medium_il(hc_path: &Path) -> Result<HcConnectProcess> {
        let token = create_medium_il_lua_token()?;

        let sa_inherit = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: BOOL(1),
        };

        let mut raw_stdin_r = HANDLE::default();
        let mut raw_stdin_w = HANDLE::default();
        unsafe {
            CreatePipe(&mut raw_stdin_r, &mut raw_stdin_w, Some(&sa_inherit), 0)
                .context("CreatePipe(stdin) failed")?;
        }
        let stdin_r = OwnedWinHandle::new(raw_stdin_r).context("stdin_r invalid")?;
        let stdin_w = OwnedWinHandle::new(raw_stdin_w).context("stdin_w invalid")?;
        unsafe {
            SetHandleInformation(stdin_w.raw(), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                .context("SetHandleInformation(stdin_w) failed")?;
        }

        let mut raw_stdout_r = HANDLE::default();
        let mut raw_stdout_w = HANDLE::default();
        unsafe {
            CreatePipe(&mut raw_stdout_r, &mut raw_stdout_w, Some(&sa_inherit), 0)
                .context("CreatePipe(stdout) failed")?;
        }
        let stdout_r = OwnedWinHandle::new(raw_stdout_r).context("stdout_r invalid")?;
        let stdout_w = OwnedWinHandle::new(raw_stdout_w).context("stdout_w invalid")?;
        unsafe {
            SetHandleInformation(stdout_r.raw(), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                .context("SetHandleInformation(stdout_r) failed")?;
        }

        let nul_wide = wide_null("NUL");
        let nul_raw = unsafe {
            CreateFileW(
                PCWSTR(nul_wide.as_ptr()),
                0x4000_0000, // GENERIC_WRITE
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&sa_inherit),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .context("CreateFileW(NUL) for stderr failed")?;
        let stderr_w = OwnedWinHandle::new(nul_raw).context("stderr_w invalid")?;

        let cmd_str = format!("{} connect", windows_quote_arg(&hc_path.to_string_lossy()));
        let mut cmd_wide = wide_null(&cmd_str);
        let cwd_wide = hc_path.parent().map(|p| wide_null(&p.to_string_lossy()));

        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: stdin_r.raw(),
            hStdOutput: stdout_w.raw(),
            hStdError: stderr_w.raw(),
            ..Default::default()
        };
        let mut proc_info = PROCESS_INFORMATION::default();

        unsafe {
            // Use `DETACHED_PROCESS` instead of `CREATE_NO_WINDOW`: `hc connect` communicates
            // solely over redirected stdio pipes, and `CREATE_NO_WINDOW` spawns `conhost.exe`
            // attached to the parent's Window Station which fails with `STATUS_DLL_INIT_FAILED`
            // (`0xC0000142`) under a Medium-IL restricted token in non-interactive sessions.
            CreateProcessAsUserW(
                Some(token.raw()),
                PCWSTR::null(),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                true,
                DETACHED_PROCESS,
                None,
                cwd_wide
                    .as_ref()
                    .map(|w| PCWSTR(w.as_ptr()))
                    .unwrap_or(PCWSTR::null()),
                &startup,
                &mut proc_info,
            )
            .context("CreateProcessAsUserW(hc connect, MediumIL) failed")?;
        }

        drop(stdin_r);
        drop(stdout_w);
        drop(stderr_w);
        let _thread_guard = OwnedWinHandle::new(proc_info.hThread);
        let proc_handle =
            OwnedWinHandle::new(proc_info.hProcess).context("Child process handle invalid")?;

        let mut pipe_in = unsafe { File::from_raw_handle(stdin_w.into_raw().0 as RawHandle) };
        let mut pipe_out = unsafe { File::from_raw_handle(stdout_r.into_raw().0 as RawHandle) };

        let (stdin_async_w, mut stdin_async_r) = tokio::io::duplex(64 * 1024);
        let (mut stdout_async_w, stdout_async_r) = tokio::io::duplex(64 * 1024);

        let rt = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("hc-pipe-in".into())
            .spawn(move || {
                let mut buf = vec![0u8; 32 * 1024];
                while let Ok(n) =
                    rt.block_on(tokio::io::AsyncReadExt::read(&mut stdin_async_r, &mut buf))
                {
                    if n == 0 || pipe_in.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    let _ = pipe_in.flush();
                }
            })
            .ok();

        let rt2 = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("hc-pipe-out".into())
            .spawn(move || {
                let mut buf = vec![0u8; 32 * 1024];
                while let Ok(n) = pipe_out.read(&mut buf) {
                    if n == 0
                        || rt2
                            .block_on(tokio::io::AsyncWriteExt::write_all(
                                &mut stdout_async_w,
                                &buf[..n],
                            ))
                            .is_err()
                    {
                        break;
                    }
                    let _ = rt2.block_on(tokio::io::AsyncWriteExt::flush(&mut stdout_async_w));
                }
            })
            .ok();

        let proc_raw = proc_handle.into_raw().0 as usize;
        let kill_fn: Box<dyn FnOnce() + Send> = Box::new(move || unsafe {
            let h = HANDLE(proc_raw as *mut c_void);
            let _ = TerminateProcess(h, 0);
            let _ = CloseHandle(h);
        });

        let stdin_box: Box<dyn AsyncWriteSend> = Box::new(stdin_async_w);
        let stdout_box: Box<dyn AsyncReadSend> = Box::new(stdout_async_r);
        Ok(HcConnectProcess {
            stdin: Some(stdin_box),
            stdout: Some(stdout_box),
            kill_fn: Some(kill_fn),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn medium_il_lua_token_creation_succeeds_on_windows() {
            let token = create_medium_il_lua_token().expect("create Medium-IL LUA token");
            assert!(!token.raw().is_invalid());
            assert!(!token.raw().0.is_null());
        }
    }
}
