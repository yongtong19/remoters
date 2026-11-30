//! Windows native Coherence Mode host backend using Win32 + DWM + Shell APIs.

use std::{
    collections::HashSet,
    ffi::c_void,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use remoters_core::{
    CoherenceAppEntry, CoherenceWindowDescriptor, CoherenceWindowRect, CoherenceWindowState,
    MAX_COHERENCE_APPS, MAX_COHERENCE_WINDOWS,
};
use windows::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM},
    System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
        SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_CLOSE,
    },
};
use windows_core::PWSTR;

use super::{
    CoherenceBackend, CoherencePlatformSnapshot, assign_popup_owners, canonical_path_within_roots,
    monitor_relative_to_virtual_rect, normalize_window_rect_to_monitor, prune_degenerate_popups,
    resolve_whitelisted_app, scale_rect_div, scale_rect_mul, scale_screen_div,
};

const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
const DWMWA_CLOAKED: u32 = 14;
const GW_OWNER_RAW: u32 = 4;
const GWL_STYLE_RAW: i32 = -16;
const GWL_EXSTYLE_RAW: i32 = -20;
const WS_POPUP_RAW: u32 = 0x8000_0000;
const WS_CHILD_RAW: u32 = 0x4000_0000;
const WS_EX_TRANSPARENT_RAW: u32 = 0x0000_0020;
const WS_EX_TOOLWINDOW_RAW: u32 = 0x0000_0080;
const WS_EX_APPWINDOW_RAW: u32 = 0x0004_0000;
const WS_EX_LAYERED_RAW: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE_RAW: u32 = 0x0800_0000;
const LWA_ALPHA_RAW: u32 = 0x0000_0002;
const ASFW_ANY_RAW: u32 = u32::MAX;
const SWP_SHOWWINDOW_RAW: u32 = 0x0040;

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(
        hwnd: *mut c_void,
        dw_attribute: u32,
        pv_attribute: *mut c_void,
        cb_attribute: u32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(
        lp_enum_func: unsafe extern "system" fn(*mut c_void, isize) -> i32,
        l_param: isize,
    ) -> i32;
    fn IsWindow(hwnd: *mut c_void) -> i32;
    fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn IsZoomed(hwnd: *mut c_void) -> i32;
    fn GetWindow(hwnd: *mut c_void, u_cmd: u32) -> *mut c_void;
    fn GetWindowRect(hwnd: *mut c_void, lp_rect: *mut RECT) -> i32;
    fn GetWindowLongW(hwnd: *mut c_void, n_index: i32) -> i32;
    fn GetWindowTextLengthW(hwnd: *mut c_void) -> i32;
    fn GetWindowTextW(hwnd: *mut c_void, lp_string: *mut u16, n_max_count: i32) -> i32;
    fn GetClassNameW(hwnd: *mut c_void, lp_class_name: *mut u16, n_max_count: i32) -> i32;
    fn SetWindowPos(
        hwnd: *mut c_void,
        hwnd_insert_after: *mut c_void,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: u32,
    ) -> i32;
    fn ShowWindow(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
    fn ShowWindowAsync(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
    fn AttachThreadInput(id_attach: u32, id_attach_to: u32, f_attach: i32) -> i32;
    fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
    fn BringWindowToTop(hwnd: *mut c_void) -> i32;
    fn PostMessageW(hwnd: *mut c_void, msg: u32, w_param: WPARAM, l_param: LPARAM) -> i32;
    fn GetSystemMetrics(n_index: i32) -> i32;
    fn MonitorFromPoint(pt: POINT, dw_flags: u32) -> *mut c_void;
    fn GetLayeredWindowAttributes(
        hwnd: *mut c_void,
        pcr_key: *mut u32,
        pb_alpha: *mut u8,
        pdw_flags: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

pub struct WindowsCoherenceBackend;

impl WindowsCoherenceBackend {
    pub fn new() -> Self {
        Self
    }
}

struct EnumContext {
    self_pid: u32,
    fg_hwnd: *mut c_void,
    monitor_bounds: Option<(i32, i32, u32, u32)>,
    screen_width: u32,
    screen_height: u32,
    windows: Vec<CoherenceWindowDescriptor>,
}

fn read_window_title(hwnd: *mut c_void) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let cap = (len as usize).min(512) + 1;
    let mut buf = vec![0u16; cap];
    let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), cap as i32) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
        .trim()
        .to_owned()
}

fn read_window_class(hwnd: *mut c_void) -> String {
    let mut buf = [0u16; 128];
    let copied = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn is_window_cloaked(hwnd: *mut c_void) -> bool {
    let mut cloaked: u32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    hr == 0 && cloaked != 0
}

fn query_window_rect(hwnd: *mut c_void) -> Option<RECT> {
    let mut rect = RECT::default();
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if hr == 0 && rect.right > rect.left && rect.bottom > rect.top {
        return Some(rect);
    }
    if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
        return Some(rect);
    }
    None
}

fn monitor_dpi_scale(monitor_bounds: Option<(i32, i32, u32, u32)>) -> f32 {
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const MDT_EFFECTIVE_DPI: u32 = 0;
    let center = match monitor_bounds {
        Some((mx, my, mw, mh)) => POINT {
            x: mx.saturating_add((mw / 2) as i32),
            y: my.saturating_add((mh / 2) as i32),
        },
        None => POINT { x: 0, y: 0 },
    };
    unsafe {
        let hmon = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_null() {
            let shcore = to_wide_null("shcore.dll");
            let mut hmod = GetModuleHandleW(shcore.as_ptr());
            if hmod.is_null() {
                hmod = LoadLibraryW(shcore.as_ptr());
            }
            if !hmod.is_null() {
                let proc = GetProcAddress(hmod, b"GetDpiForMonitor\0".as_ptr());
                if !proc.is_null() {
                    let func: unsafe extern "system" fn(
                        *mut c_void,
                        u32,
                        *mut u32,
                        *mut u32,
                    ) -> i32 = std::mem::transmute(proc);
                    let mut dpi_x = 96u32;
                    let mut dpi_y = 96u32;
                    if func(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0 && dpi_x > 0 {
                        return (dpi_x as f32 / 96.0).clamp(1.0, 4.0);
                    }
                }
            }
        }
        let user32 = to_wide_null("user32.dll");
        let huser = GetModuleHandleW(user32.as_ptr());
        if !huser.is_null() {
            let proc = GetProcAddress(huser, b"GetDpiForSystem\0".as_ptr());
            if !proc.is_null() {
                let func: unsafe extern "system" fn() -> u32 = std::mem::transmute(proc);
                let dpi = func();
                if dpi > 0 {
                    return (dpi as f32 / 96.0).clamp(1.0, 4.0);
                }
            }
        }
    }
    1.0
}

fn dwm_frame_insets(hwnd: *mut c_void) -> (i32, i32, i32, i32) {
    let mut win_rect = RECT::default();
    let mut ext_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut win_rect) } == 0 {
        return (0, 0, 0, 0);
    }
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext_rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if hr != 0 || ext_rect.right <= ext_rect.left || ext_rect.bottom <= ext_rect.top {
        return (0, 0, 0, 0);
    }
    (
        (ext_rect.left - win_rect.left).max(0),
        (ext_rect.top - win_rect.top).max(0),
        (win_rect.right - ext_rect.right).max(0),
        (win_rect.bottom - ext_rect.bottom).max(0),
    )
}

fn process_name_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || len == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&full)
        .to_owned()
}

fn should_skip_shell_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "DV2ControlHost"
            | "MsgrIMEWindowClass"
            | "SysShadow"
            | "Button"
            | "Shell_InputSwitchTopLevelWindow"
            | "EdgeUiInputTopWndClass"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
            | "ApplicationManager_DesktopShellWindow"
            | "Windows.UI.Core.CoreWindow"
            | "ApplicationFrameInputSinkWindow"
            | "Shell_LightDismissOverlay"
            | "EdgeUiInputWndClass"
            | "NativeHWNDHost"
            | "ImmersiveLauncher"
            | "Windows.Internal.Shell.TabProxyWindow"
            | "PseudoConsoleWindow"
            | "CEF-OSC-WIDGET"
            | "IME"
            | "MSCTFIME UI"
            | "CicMarshalWndClass"
            | "SoPY_Status"
            | "Sogou_TSF_UI"
            | "TaskListThumbnailWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Windows.UI.Composition.DesktopWindowContentBridge"
            | "DummyDWMListenerWindow"
    )
}

fn should_skip_shell_process(
    app_name: &str,
    is_popup: bool,
    is_menu_class: bool,
    title: &str,
) -> bool {
    let lower = app_name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "textinputhost"
            | "searchhost"
            | "searchapp"
            | "startmenuexperiencehost"
            | "shellexperiencehost"
            | "lockapp"
            | "screenclippinghost"
            | "nvidia overlay"
            | "nvidia share"
            | "nvdisplay.container"
            | "widgets"
            | "widgetservice"
            | "ctfmon"
            | "dwm"
            | "csrss"
            | "inputapp"
            | "crossdeviceresume"
    ) {
        return true;
    }
    if lower == "applicationframehost" && title.is_empty() {
        return true;
    }
    if lower == "explorer" && is_popup && !is_menu_class && title.is_empty() {
        return true;
    }
    false
}

unsafe extern "system" fn enum_windows_proc(hwnd: *mut c_void, lparam: isize) -> i32 {
    if lparam == 0 || hwnd.is_null() {
        return 1;
    }
    let ctx = unsafe { &mut *(lparam as *mut EnumContext) };
    if ctx.windows.len() >= MAX_COHERENCE_WINDOWS {
        return 0;
    }
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    if is_window_cloaked(hwnd) {
        return 1;
    }

    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE_RAW) } as u32;
    if (style & WS_CHILD_RAW) != 0 {
        return 1;
    }
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE_RAW) } as u32;
    if (ex_style & WS_EX_TRANSPARENT_RAW) != 0 && (ex_style & WS_EX_LAYERED_RAW) != 0 {
        return 1;
    }
    if (ex_style & WS_EX_LAYERED_RAW) != 0 {
        let mut alpha = 255u8;
        let mut flags = 0u32;
        if unsafe { GetLayeredWindowAttributes(hwnd, std::ptr::null_mut(), &mut alpha, &mut flags) }
            != 0
            && (flags & LWA_ALPHA_RAW) != 0
            && alpha == 0
        {
            return 1;
        }
    }

    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(HWND(hwnd), Some(&mut pid));
    }
    if pid == 0 || pid == ctx.self_pid {
        return 1;
    }

    let class_name = read_window_class(hwnd);
    if should_skip_shell_class(&class_name) {
        return 1;
    }

    let owner_ptr = unsafe { GetWindow(hwnd, GW_OWNER_RAW) };
    let owner_id = (!owner_ptr.is_null()).then_some(owner_ptr as usize as u64);
    let is_menu_class = class_name == "#32768"
        || class_name == "#32770"
        || class_name.contains("Popup")
        || class_name.contains("DropDown")
        || class_name.contains("Menu");
    let is_explicit_app_window = (ex_style & WS_EX_APPWINDOW_RAW) != 0
        && !is_menu_class
        && owner_id.is_none()
        && (ex_style & WS_EX_TOOLWINDOW_RAW) == 0
        && (ex_style & WS_EX_NOACTIVATE_RAW) == 0;
    let is_popup = !is_explicit_app_window
        && (owner_id.is_some()
            || is_menu_class
            || (style & WS_POPUP_RAW) != 0
            || (ex_style & WS_EX_TOOLWINDOW_RAW) != 0
            || (ex_style & WS_EX_NOACTIVATE_RAW) != 0);

    let title = read_window_title(hwnd);
    if !is_popup && title.is_empty() {
        return 1;
    }

    let minimized = unsafe { IsIconic(hwnd) } != 0;
    let maximized = !minimized && unsafe { IsZoomed(hwnd) } != 0;
    let state = if minimized {
        CoherenceWindowState::Minimized
    } else if maximized {
        CoherenceWindowState::Maximized
    } else {
        CoherenceWindowState::Normal
    };

    let Some(rect) = query_window_rect(hwnd) else {
        return 1;
    };
    let raw_w = rect.right.saturating_sub(rect.left).max(0) as u32;
    let raw_h = rect.bottom.saturating_sub(rect.top).max(0) as u32;
    let min_dim = if is_popup { 8 } else { 24 };
    if !minimized && (raw_w < min_dim || raw_h < min_dim) {
        return 1;
    }

    let bounds =
        normalize_window_rect_to_monitor(rect.left, rect.top, raw_w, raw_h, ctx.monitor_bounds);
    if !minimized && !bounds.intersects_screen(ctx.screen_width, ctx.screen_height) {
        return 1;
    }

    let app_name = process_name_for_pid(pid);
    if should_skip_shell_process(&app_name, is_popup, is_menu_class, &title) {
        return 1;
    }
    let z_order = ctx.windows.len() as u32;
    let is_focused = hwnd == ctx.fg_hwnd;
    let window_id = hwnd as usize as u64;
    let display_title = if title.is_empty() {
        if is_menu_class {
            "Menu".to_owned()
        } else {
            app_name.clone()
        }
    } else {
        title
    };

    ctx.windows.push(CoherenceWindowDescriptor {
        window_id,
        owner_id,
        pid,
        title: display_title,
        app_name,
        bounds,
        atlas_rect: None,
        z_order,
        state,
        is_popup,
        is_focused,
    });
    1
}

fn hwnd_from_id(window_id: u64) -> Result<*mut c_void> {
    ensure!(window_id != 0, "Invalid zero window_id.");
    let ptr = usize::try_from(window_id).context("Window ID out of pointer range.")? as *mut c_void;
    ensure!(
        unsafe { IsWindow(ptr) } != 0,
        "Target window {window_id} no longer exists."
    );
    Ok(ptr)
}

fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(program_data) = std::env::var("ProgramData") {
        let path = PathBuf::from(program_data)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        if path.is_dir() {
            roots.push(path);
        }
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        let path = PathBuf::from(app_data)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        if path.is_dir() {
            roots.push(path);
        }
    }
    roots
}

fn collect_lnk_entries(
    dir: &Path,
    depth: u8,
    seen_names: &mut HashSet<String>,
    out: &mut Vec<CoherenceAppEntry>,
) {
    if depth == 0 || out.len() >= MAX_COHERENCE_APPS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_COHERENCE_APPS {
            break;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_lnk_entries(&path, depth - 1, seen_names, out);
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let name = stem.trim();
        let lower = name.to_ascii_lowercase();
        if name.is_empty()
            || lower.contains("uninstall")
            || lower.contains("readme")
            || lower.contains("help")
            || lower.contains("manual")
            || lower.contains("documentation")
        {
            continue;
        }
        if !seen_names.insert(lower) {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        let id = canon.to_string_lossy().into_owned();
        let exec_hint = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name)
            .to_owned();
        let mut app = CoherenceAppEntry {
            id,
            name: name.to_owned(),
            exec_hint,
        };
        app.sanitize();
        out.push(app);
    }
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

impl CoherenceBackend for WindowsCoherenceBackend {
    fn snapshot_windows(
        &self,
        monitor_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Result<CoherencePlatformSnapshot> {
        let dpi_scale = monitor_dpi_scale(monitor_bounds);
        let (phys_width, phys_height) = match monitor_bounds {
            Some((_, _, w, h)) if w > 0 && h > 0 => (w, h),
            _ => {
                let w = unsafe { GetSystemMetrics(0) }.max(1) as u32;
                let h = unsafe { GetSystemMetrics(1) }.max(1) as u32;
                (w, h)
            }
        };
        let fg_hwnd = unsafe { GetForegroundWindow() }.0;
        let self_pid = unsafe { GetCurrentProcessId() };
        let mut ctx = EnumContext {
            self_pid,
            fg_hwnd,
            monitor_bounds,
            screen_width: phys_width,
            screen_height: phys_height,
            windows: Vec::with_capacity(32),
        };
        unsafe {
            let _ = EnumWindows(enum_windows_proc, (&mut ctx as *mut EnumContext) as isize);
        }
        let (logical_w, logical_h) =
            scale_screen_div(ctx.screen_width, ctx.screen_height, dpi_scale);
        for win in &mut ctx.windows {
            win.bounds = scale_rect_div(win.bounds, dpi_scale);
        }
        assign_popup_owners(&mut ctx.windows);
        prune_degenerate_popups(&mut ctx.windows, logical_w, logical_h);
        Ok(CoherencePlatformSnapshot {
            screen_width: logical_w,
            screen_height: logical_h,
            atlas_width: None,
            atlas_height: None,
            windows: ctx.windows,
        })
    }

    fn focus_window(&self, window_id: u64) -> Result<()> {
        let hwnd = hwnd_from_id(window_id)?;
        unsafe {
            if IsIconic(hwnd) != 0 {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE.0);
            }
            let _ = AllowSetForegroundWindow(ASFW_ANY_RAW);
            let fg_hwnd = GetForegroundWindow().0;
            let cur_tid = GetCurrentThreadId();
            let fg_tid = if !fg_hwnd.is_null() {
                GetWindowThreadProcessId(HWND(fg_hwnd), None)
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(HWND(hwnd), None);
            let attached_fg =
                fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, 1) != 0;

            let _ = SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_SHOWWINDOW_RAW,
            );
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);

            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, 0);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
        Ok(())
    }

    fn move_resize_window(
        &self,
        window_id: u64,
        bounds: CoherenceWindowRect,
        monitor_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Result<()> {
        bounds.validate()?;
        let hwnd = hwnd_from_id(window_id)?;
        let dpi_scale = monitor_dpi_scale(monitor_bounds);
        let phys_bounds = scale_rect_mul(bounds, dpi_scale);
        let (vx, vy, vw, vh) = monitor_relative_to_virtual_rect(phys_bounds, monitor_bounds);
        unsafe {
            if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 {
                let _ = ShowWindow(hwnd, SW_RESTORE.0);
            }
            let (in_l, in_t, in_r, in_b) = dwm_frame_insets(hwnd);
            let mut flags = SWP_NOZORDER.0 | SWP_NOACTIVATE.0;
            if let Some(cur) = query_window_rect(hwnd) {
                let cur_w = cur.right.saturating_sub(cur.left);
                let cur_h = cur.bottom.saturating_sub(cur.top);
                if (cur.left - vx).abs() <= 1 && (cur.top - vy).abs() <= 1 {
                    flags |= SWP_NOMOVE.0;
                }
                if (cur_w - vw).abs() <= 1 && (cur_h - vh).abs() <= 1 {
                    flags |= SWP_NOSIZE.0;
                }
            }
            if (flags & SWP_NOMOVE.0) != 0 && (flags & SWP_NOSIZE.0) != 0 {
                return Ok(());
            }
            let ok = SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                vx.saturating_sub(in_l),
                vy.saturating_sub(in_t),
                vw.saturating_add(in_l).saturating_add(in_r),
                vh.saturating_add(in_t).saturating_add(in_b),
                flags,
            );
            ensure!(ok != 0, "SetWindowPos failed for window {window_id}.");
        }
        Ok(())
    }

    fn set_window_state(&self, window_id: u64, state: CoherenceWindowState) -> Result<()> {
        let hwnd = hwnd_from_id(window_id)?;
        let cmd = match state {
            CoherenceWindowState::Normal => SW_RESTORE.0,
            CoherenceWindowState::Minimized => SW_MINIMIZE.0,
            CoherenceWindowState::Maximized => SW_MAXIMIZE.0,
        };
        unsafe {
            let _ = ShowWindowAsync(hwnd, cmd);
        }
        Ok(())
    }

    fn close_window(&self, window_id: u64) -> Result<()> {
        let hwnd = hwnd_from_id(window_id)?;
        let ok = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        ensure!(
            ok != 0,
            "PostMessageW(WM_CLOSE) failed for window {window_id}."
        );
        Ok(())
    }

    fn list_apps(&self) -> Result<Vec<CoherenceAppEntry>> {
        let roots = start_menu_roots();
        let mut seen = HashSet::new();
        let mut apps = Vec::with_capacity(64);
        for root in &roots {
            collect_lnk_entries(root, 3, &mut seen, &mut apps);
        }
        apps.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        apps.truncate(MAX_COHERENCE_APPS);
        Ok(apps)
    }

    fn launch_app(&self, app_id: &str, allowed_apps: &[CoherenceAppEntry]) -> Result<()> {
        let Some(entry) = resolve_whitelisted_app(app_id, allowed_apps) else {
            bail!("App ID is not in the host-approved Start Menu whitelist.");
        };
        let roots = start_menu_roots();
        let canonical = canonical_path_within_roots(Path::new(&entry.id), &roots)?;
        let is_lnk = canonical
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        ensure!(is_lnk, "Only Start Menu .lnk shortcuts can be launched.");
        let op = to_wide_null("open");
        let file = to_wide_null(&canonical.to_string_lossy());
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL.0,
            )
        };
        ensure!(
            rc > 32,
            "ShellExecuteW failed to launch {} (code {rc}).",
            entry.name
        );
        Ok(())
    }
}
