#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use gpui::{App, Application, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_component::{Root, TitleBar};
pub(crate) use remoters_core::Button;

#[allow(unused_imports)]
pub(crate) use remoters_desktop_engine::{
    account_runtime as account, audio, codec, debug, gamepad, headless, host_service, i18n,
    linux_service, macos_service, mcp, metrics, privacy, sharing, sidecar, soft_kvm, webrtc_http,
    windows_service,
};

mod account_ui;
mod app;
mod clipboard;
mod coherence;
mod platform;
mod preview;
mod replay_dvr;
mod static_overlay;
mod tray;
mod ui;
mod viewer;

pub(crate) use app::{
    ActiveTab, ControlDock, CustomCursorRender, Desktop, MenuDrag, Role, SessionTab,
    SessionTabStatus, Viewer,
};

#[cfg(all(windows, not(debug_assertions)))]
fn attach_parent_console_if_needed() {
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if handle == 0 || handle == -1 {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(target_os = "windows")]
fn enable_windows_dpi_awareness() {
    use std::ffi::c_void;
    const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDPIAware() -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    }
    unsafe {
        let user32: Vec<u16> = "user32.dll\0".encode_utf16().collect();
        let hmod = GetModuleHandleW(user32.as_ptr());
        if !hmod.is_null() {
            let proc = GetProcAddress(hmod, b"SetProcessDpiAwarenessContext\0".as_ptr());
            if !proc.is_null() {
                let func: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(proc);
                if func(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 as *mut c_void) != 0 {
                    return;
                }
            }
        }
        let _ = SetProcessDPIAware();
    }
}

fn main() {
    #[cfg(target_os = "windows")]
    enable_windows_dpi_awareness();
    #[cfg(target_os = "macos")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--virtual-display-worker"))
    {
        if let Err(error) = platform::display::virtual_display_worker() {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    let startup = std::rc::Rc::new(app::StartupOptions::from_args());
    if let Some(action) = startup.early_cli_action() {
        #[cfg(all(windows, not(debug_assertions)))]
        attach_parent_console_if_needed();
        match action {
            app::EarlyCliAction::Version => println!("{}", app::version_text()),
            app::EarlyCliAction::Help => print!("{}", app::help_text()),
        }
        return;
    }
    if let Some(config_dir) = startup.config_dir.as_deref() {
        // Applied once before spawning background runtimes or threads.
        unsafe {
            std::env::set_var(remoters_core::account::CONFIG_DIR_ENV, config_dir);
        }
    }
    debug::init_logging(startup.debug_log.as_deref());
    #[cfg(target_os = "macos")]
    if startup.macos_daemon {
        if let Err(error) = macos_service::run_macos_daemon(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if startup.macos_agent {
        if let Err(error) = macos_service::run_macos_agent(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if startup.macos_install_service {
        if let Err(error) = macos_service::run_macos_install_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if startup.macos_uninstall_service {
        if let Err(error) = macos_service::run_macos_uninstall_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "windows")]
    if startup.windows_service {
        if let Err(error) = windows_service::run_windows_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "windows")]
    if startup.windows_service_worker {
        if let Err(error) = windows_service::run_windows_service_worker(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "windows")]
    if startup.windows_install_service {
        if let Err(error) = windows_service::run_windows_install_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "windows")]
    if startup.windows_uninstall_service {
        if let Err(error) = windows_service::run_windows_uninstall_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if startup.linux_service {
        if let Err(error) = linux_service::run_linux_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if startup.linux_install_service {
        if let Err(error) = linux_service::run_linux_install_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if startup.linux_uninstall_service {
        if let Err(error) = linux_service::run_linux_uninstall_service(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    if startup.mcp_stdio {
        if let Err(error) = mcp::run_mcp_stdio(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    if startup.headless {
        if let Err(error) = headless::run_headless_host(&startup) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    Application::new()
        .with_assets(app::DesktopAssets)
        .run(move |app: &mut App| {
            gpui_component::init(app);
            app.bind_keys(app::remote_screen_passthrough_bindings());
            ui::configure_theme(app);
            let bounds = Bounds::centered(None, size(px(1110.), px(705.)), app);
            let startup = startup.clone();
            app.open_window(
                WindowOptions {
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("Remote.rs".into()),
                        traffic_light_position: Some(gpui::point(px(9.), px(14.))),
                        ..TitleBar::title_bar_options()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(740.), px(540.))),
                    ..Default::default()
                },
                move |window, app| {
                    ui::sync_theme(Some(window), app);
                    window
                        .observe_window_appearance(|window, cx| {
                            ui::sync_theme(Some(window), cx);
                            window.refresh();
                        })
                        .detach();
                    let desktop = app.new(|cx| Desktop::new(window, &startup, cx));
                    let desktop_handle = desktop.downgrade();
                    window.on_window_should_close(app, move |window, cx| {
                        let allow_close = desktop_handle
                            .read_with(cx, |desktop, _| desktop.should_allow_window_close())
                            .unwrap_or(true);
                        if allow_close {
                            true
                        } else {
                            tray::hide_main_window(window, cx);
                            false
                        }
                    });
                    app.new(|cx| Root::new(desktop, window, cx))
                },
            )
            .expect("open the Remote.rs window");
            #[cfg(target_os = "macos")]
            platform::install_drag_handlers();
            app.activate(true);
            app.on_window_closed(|app| {
                if app.windows().is_empty() {
                    app.quit();
                }
            })
            .detach();
        });
}
