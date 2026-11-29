#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

#[cfg(target_os = "windows")]
fn main() {
    use std::sync::Arc;

    use remoters_windows_shell::{
        cli::parse_cli_args, engine_bridge::FixtureEngineBridge, main_window::MainWindow,
    };
    use windows::Win32::{
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            LibraryLoader::GetModuleHandleW,
        },
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
    };

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let opts = parse_cli_args(&raw_args);

    if opts.show_version {
        println!("Remote.rs {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if opts.show_help {
        println!(
            "remoters-win [--ui-fixture <scene>] [--theme light|dark|system] [--locale en|zh-CN] [--window-size WxH]"
        );
        return;
    }
    if opts.is_non_gui_service_mode() {
        // Wired directly to `desktop_engine::cli::run_cli_mode` upon workspace integration.
        return;
    }

    let com_ok =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() };

    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    let bridge = Arc::new(FixtureEngineBridge);
    let exit_code = MainWindow::run(hinstance, opts, bridge).unwrap_or(1);

    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }
    std::process::exit(exit_code);
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!(
        "remoters-win is a native Windows desktop shell; run `cargo test --lib` on non-Windows hosts."
    );
}
