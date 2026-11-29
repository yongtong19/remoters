#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

#[cfg(target_os = "windows")]
fn main() {
    use std::sync::Arc;

    use remoters_windows_shell::{
        cli::parse_cli_args,
        engine_bridge::{EngineBridge, FixtureEngineBridge, LiveEngineBridge},
        main_window::MainWindow,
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

    let full_args: Vec<String> = std::env::args().collect();
    let (handled, cli_exit_code) = remoters_desktop_engine::cli::run_cli_mode(&full_args);
    if handled {
        std::process::exit(cli_exit_code);
    }

    let raw_args: Vec<String> = full_args.into_iter().skip(1).collect();
    let opts = parse_cli_args(&raw_args);

    let com_ok =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() };

    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    let bridge: Arc<dyn EngineBridge> = if opts.ui_fixture.is_some() {
        Arc::new(FixtureEngineBridge)
    } else {
        Arc::new(LiveEngineBridge::new())
    };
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
