//! C11 ABI FFI layer for Remote.rs native desktop shells (`apps/macos`, `apps/windows`).
//!
//! Strictly matches `crates/desktop-ffi/include/remoters_desktop.h`.
//! Every `extern "C"` entrypoint catches panics, validates pointers and UTF-8, and
//! guarantees safe idempotent release semantics.

pub mod types;

#[cfg(test)]
mod tests;

use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
};

use remoters_core::{CoherenceViewerCommand, Input, kvm::SidecarDisplaySpec};
use remoters_desktop_engine::{
    DesktopEngine, ENGINE_VERSION, EngineConfig, cli, discovery,
    host::{HostControlMode, HostStartConfig, ServiceConfig, ServiceRequest},
    settings::{EngineSettingsPatch, FramePacingMode, ThemePreference, list_locales},
    video::{StaticOverlaySnapshot, VideoFrameSnapshot},
    viewer::{
        ConnectParams, StreamQualityPatch, button_from_u8, clipboard_image_format_from_u8,
        make_gamepad, make_point,
    },
};
use serde::Serialize;

pub use types::*;

thread_local! {
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn clear_last_error() {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = None);
}

fn set_last_error(msg: impl Into<String>) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = Some(msg.into()));
}

fn ffi_guard(f: impl FnOnce() -> Result<(), (RemotersStatus, String)>) -> RemotersStatus {
    clear_last_error();
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => REMOTERS_OK,
        Ok(Err((code, msg))) => {
            set_last_error(msg);
            code
        }
        Err(_) => {
            set_last_error("Unexpected panic inside remoters-desktop-ffi.");
            REMOTERS_ERR_PANIC
        }
    }
}

fn err_arg(msg: impl Into<String>) -> (RemotersStatus, String) {
    (REMOTERS_ERR_INVALID_ARG, msg.into())
}

fn err_null(name: &str) -> (RemotersStatus, String) {
    (REMOTERS_ERR_NULL_POINTER, format!("Null pointer: {name}"))
}

fn map_anyhow(err: anyhow::Error) -> (RemotersStatus, String) {
    let msg = format!("{err:#}");
    let code = if msg.contains("not found") || msg.contains("Not found") {
        REMOTERS_ERR_NOT_FOUND
    } else if msg.contains("Not signed in") {
        REMOTERS_ERR_AUTH
    } else if msg.contains("not supported") || msg.contains("only supported on") {
        REMOTERS_ERR_NOT_SUPPORTED
    } else if msg.contains("not active")
        || msg.contains("is closed")
        || msg.contains("already shut")
    {
        REMOTERS_ERR_INVALID_STATE
    } else {
        REMOTERS_ERR_INVALID_ARG
    };
    (code, msg)
}

unsafe fn engine_ref<'a>(
    ptr: *mut RemotersEngine,
) -> Result<&'a DesktopEngine, (RemotersStatus, String)> {
    if ptr.is_null() {
        return Err(err_null("engine"));
    }
    Ok(&unsafe { &*ptr }.inner)
}

unsafe fn read_required_str<'a>(
    ptr: *const c_char,
    name: &str,
) -> Result<&'a str, (RemotersStatus, String)> {
    if ptr.is_null() {
        return Err(err_null(name));
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().map_err(|_| {
        (
            REMOTERS_ERR_INVALID_UTF8,
            format!("Invalid UTF-8 in {name}"),
        )
    })
}

unsafe fn read_optional_str<'a>(
    ptr: *const c_char,
    name: &str,
) -> Result<Option<&'a str>, (RemotersStatus, String)> {
    if ptr.is_null() {
        return Ok(None);
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map(Some)
        .map_err(|_| {
            (
                REMOTERS_ERR_INVALID_UTF8,
                format!("Invalid UTF-8 in {name}"),
            )
        })
}

fn into_c_string(s: impl AsRef<str>) -> Result<*mut c_char, (RemotersStatus, String)> {
    let cleaned = s.as_ref().replace('\0', "");
    CString::new(cleaned)
        .map(CString::into_raw)
        .map_err(|e| (REMOTERS_ERR_INTERNAL, e.to_string()))
}

unsafe fn write_out_string(
    out: *mut *mut c_char,
    value: impl AsRef<str>,
) -> Result<(), (RemotersStatus, String)> {
    if out.is_null() {
        return Err(err_null("out_string"));
    }
    let ptr = into_c_string(value)?;
    unsafe { *out = ptr };
    Ok(())
}

unsafe fn write_out_json<T: Serialize>(
    out: *mut *mut c_char,
    value: &T,
) -> Result<(), (RemotersStatus, String)> {
    if out.is_null() {
        return Err(err_null("out_json"));
    }
    let json = serde_json::to_string(value).map_err(|e| {
        (
            REMOTERS_ERR_INTERNAL,
            format!("JSON serialization failed: {e}"),
        )
    })?;
    unsafe { write_out_string(out, json) }
}

fn fill_video_frame(snapshot: VideoFrameSnapshot, out: &mut RemotersVideoFrame) {
    let surface_kind = snapshot.payload.surface_kind() as u32;
    let native_surface = snapshot.payload.native_surface_ptr();
    let native_aux_handle = snapshot.payload.native_aux_handle_ptr();
    let (cpu_bgra_data, cpu_bgra_len, cpu_bgra_stride) = snapshot.payload.cpu_bgra();
    let session_id = snapshot.session_id;
    let frame_seq = snapshot.frame_seq;
    let width = snapshot.width;
    let height = snapshot.height;
    let frame_source = snapshot.frame_source as u32;
    let color_space = snapshot.color_space as u32;
    let pixel_format = snapshot.pixel_format;
    let is_hdr = snapshot.is_hdr;
    let is_sdr_8bit = snapshot.is_sdr_8bit;
    let timestamp_us = snapshot.timestamp_us;

    // Box owns the retained GPU surface (`RetainedCvPixelBuffer` / `ID3D11Texture2D` / `Arc<Vec<u8>>`).
    // `native_surface` and `cpu_bgra_data` remain valid borrowed pointers until `remoters_video_frame_release`.
    let owner_ptr = Box::into_raw(Box::new(snapshot)).cast::<c_void>();

    *out = RemotersVideoFrame {
        session_id,
        frame_seq,
        width,
        height,
        surface_kind,
        frame_source,
        color_space,
        pixel_format,
        is_hdr,
        is_sdr_8bit,
        timestamp_us,
        native_surface,
        native_aux_handle,
        cpu_bgra_data,
        cpu_bgra_len,
        cpu_bgra_stride,
        _rust_owner: owner_ptr,
    };
}

fn fill_static_overlay(snapshot: StaticOverlaySnapshot, out: &mut RemotersStaticOverlayFrame) {
    let session_id = snapshot.session_id;
    let generation = snapshot.generation;
    let width = snapshot.width;
    let height = snapshot.height;
    let stride_bytes = snapshot.stride_bytes;
    let bgra_data = snapshot.bgra.as_ptr();
    let bgra_len = snapshot.bgra.len();
    let dirty_rects = if snapshot.dirty_rects.is_empty() {
        std::ptr::null()
    } else {
        snapshot.dirty_rects.as_ptr()
    };
    let dirty_rect_count = snapshot.dirty_rects.len();
    let owner_ptr = Box::into_raw(Box::new(snapshot)).cast::<c_void>();

    *out = RemotersStaticOverlayFrame {
        session_id,
        generation,
        width,
        height,
        stride_bytes,
        bgra_data,
        bgra_len,
        dirty_rects,
        dirty_rect_count,
        _rust_owner: owner_ptr,
    };
}

// ============================================================================
// Versioning, Memory & Diagnostics
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn remoters_abi_version() -> u32 {
    REMOTERS_DESKTOP_ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn remoters_engine_version() -> *const c_char {
    static VERSION_Z: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
    VERSION_Z.as_ptr().cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn remoters_last_error_message() -> *mut c_char {
    LAST_ERROR.with(|slot| {
        slot.borrow()
            .as_deref()
            .and_then(|s| into_c_string(s).ok())
            .unwrap_or(std::ptr::null_mut())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(CString::from_raw(ptr));
        }));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_bytes_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(Vec::from_raw_parts(ptr, len, len));
        }));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_event_free(event: *mut RemotersEvent) {
    if event.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let ev = &mut *event;
        if !ev.payload_json.is_null() {
            drop(CString::from_raw(ev.payload_json));
        }
        *ev = RemotersEvent::default();
    }));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_video_frame_release(frame: *mut RemotersVideoFrame) {
    if frame.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let f = &mut *frame;
        if !f._rust_owner.is_null() {
            let boxed = Box::from_raw(f._rust_owner.cast::<VideoFrameSnapshot>());
            drop(boxed);
        }
        *f = RemotersVideoFrame::default();
    }));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_static_overlay_release(overlay: *mut RemotersStaticOverlayFrame) {
    if overlay.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let o = &mut *overlay;
        if !o._rust_owner.is_null() {
            let boxed = Box::from_raw(o._rust_owner.cast::<StaticOverlaySnapshot>());
            drop(boxed);
        }
        *o = RemotersStaticOverlayFrame::default();
    }));
}

// ============================================================================
// CLI & Headless / Daemon / Service Entrypoint
// ============================================================================

unsafe fn collect_argv(
    argc: i32,
    argv: *const *const c_char,
) -> Result<Vec<String>, (RemotersStatus, String)> {
    if argc < 0 {
        return Err(err_arg("argc must be non-negative."));
    }
    if argc == 0 {
        return Ok(Vec::new());
    }
    if argv.is_null() {
        return Err(err_null("argv"));
    }
    let mut out = Vec::with_capacity(argc as usize);
    for idx in 0..(argc as usize) {
        let ptr = unsafe { *argv.add(idx) };
        if ptr.is_null() {
            out.push(String::new());
        } else {
            let s = unsafe { CStr::from_ptr(ptr) }.to_str().map_err(|_| {
                (
                    REMOTERS_ERR_INVALID_UTF8,
                    format!("Invalid UTF-8 in argv[{idx}]"),
                )
            })?;
            out.push(s.to_owned());
        }
    }
    Ok(out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_parse_cli_args(
    argc: i32,
    argv: *const *const c_char,
    out_parsed_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let args = unsafe { collect_argv(argc, argv)? };
        let parsed = cli::parse_cli_args(args.iter().skip(1));
        unsafe { write_out_json(out_parsed_json, &parsed) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_run_cli_mode(
    argc: i32,
    argv: *const *const c_char,
    out_handled: *mut bool,
    out_exit_code: *mut i32,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_handled.is_null() {
            return Err(err_null("out_handled"));
        }
        if out_exit_code.is_null() {
            return Err(err_null("out_exit_code"));
        }
        let args = unsafe { collect_argv(argc, argv)? };
        let (handled, code) = cli::run_cli_mode(&args);
        unsafe {
            *out_handled = handled;
            *out_exit_code = code;
        }
        Ok(())
    })
}

// ============================================================================
// Engine Lifecycle, GPU Device Binding & Event Polling
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_engine_create(
    config: *const RemotersEngineConfig,
    out_engine: *mut *mut RemotersEngine,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_engine.is_null() {
            return Err(err_null("out_engine"));
        }
        unsafe { *out_engine = std::ptr::null_mut() };

        let engine_cfg = if config.is_null() {
            EngineConfig::default()
        } else {
            let cfg = unsafe { &*config };
            if cfg.abi_version != REMOTERS_DESKTOP_ABI_VERSION {
                return Err((
                    REMOTERS_ERR_ABI_MISMATCH,
                    format!(
                        "ABI mismatch: expected {}, got {}",
                        REMOTERS_DESKTOP_ABI_VERSION, cfg.abi_version
                    ),
                ));
            }
            EngineConfig {
                config_dir: unsafe { read_optional_str(cfg.config_dir, "config_dir")? }
                    .map(PathBuf::from),
                account_server_url: unsafe {
                    read_optional_str(cfg.account_server_url, "account_server_url")?
                }
                .map(ToOwned::to_owned),
                debug_log_path: unsafe { read_optional_str(cfg.debug_log_path, "debug_log_path")? }
                    .map(PathBuf::from),
                wake_callback: cfg.wake_callback,
                wake_user_data: cfg.wake_user_data,
                video_wake_callback: cfg.video_wake_callback,
                video_wake_user_data: cfg.video_wake_user_data,
                d3d11_device: cfg.d3d11_device,
            }
        };

        let inner = DesktopEngine::create(engine_cfg).map_err(map_anyhow)?;
        let raw = Box::into_raw(Box::new(RemotersEngine { inner }));
        unsafe { *out_engine = raw };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_engine_shutdown(engine: *mut RemotersEngine) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.shutdown();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_engine_destroy(engine: *mut RemotersEngine) {
    if engine.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        let boxed = Box::from_raw(engine);
        boxed.inner.shutdown();
        drop(boxed);
    }));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_engine_set_d3d11_device(
    engine: *mut RemotersEngine,
    d3d11_device: *mut c_void,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        unsafe { eng.gpu().set_d3d11_device(d3d11_device) }.map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_engine_get_d3d11_device(
    engine: *mut RemotersEngine,
    out_d3d11_device: *mut *mut c_void,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_d3d11_device.is_null() {
            return Err(err_null("out_d3d11_device"));
        }
        unsafe { *out_d3d11_device = std::ptr::null_mut() };
        let eng = unsafe { engine_ref(engine)? };
        let ptr = eng.gpu().get_d3d11_device_raw().map_err(map_anyhow)?;
        unsafe { *out_d3d11_device = ptr };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_engine_poll_event(
    engine: *mut RemotersEngine,
    out_event: *mut RemotersEvent,
    out_has_event: *mut bool,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_event.is_null() {
            return Err(err_null("out_event"));
        }
        if out_has_event.is_null() {
            return Err(err_null("out_has_event"));
        }
        unsafe {
            *out_event = RemotersEvent::default();
            *out_has_event = false;
        }
        let eng = unsafe { engine_ref(engine)? };
        if let Some(ev) = eng.poll_event() {
            let payload_json = match ev.payload_json {
                Some(s) => into_c_string(s)?,
                None => std::ptr::null_mut(),
            };
            unsafe {
                *out_event = RemotersEvent {
                    seq: ev.seq,
                    kind: ev.kind as u32,
                    session_id: ev.session_id,
                    payload_json,
                };
                *out_has_event = true;
            }
        }
        Ok(())
    })
}

// ============================================================================
// Settings, i18n, Theme, Discovery & Updater
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_settings_get_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let snap = eng.settings().snapshot();
        unsafe { write_out_json(out_json, &snap) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_settings_update_json(
    engine: *mut RemotersEngine,
    patch_json: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let raw = unsafe { read_required_str(patch_json, "patch_json")? };
        let patch: EngineSettingsPatch = serde_json::from_str(raw)
            .map_err(|e| err_arg(format!("Invalid settings JSON: {e}")))?;
        eng.settings().apply_patch(patch).map_err(map_anyhow)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_i18n_get_locale(
    engine: *mut RemotersEngine,
    out_locale_code: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        unsafe { write_out_string(out_locale_code, eng.settings().locale().as_code()) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_i18n_set_locale(
    engine: *mut RemotersEngine,
    locale_code: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let code = unsafe { read_required_str(locale_code, "locale_code")? };
        eng.settings().set_locale(code).map_err(map_anyhow)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_i18n_list_locales_json(
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let locales = list_locales();
        unsafe { write_out_json(out_json, &locales) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_theme_get(
    engine: *mut RemotersEngine,
    out_theme: *mut RemotersThemePreference,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_theme.is_null() {
            return Err(err_null("out_theme"));
        }
        let eng = unsafe { engine_ref(engine)? };
        unsafe { *out_theme = eng.settings().theme().to_u32() };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_theme_set(
    engine: *mut RemotersEngine,
    theme: RemotersThemePreference,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let Some(pref) = ThemePreference::from_u32(theme) else {
            return Err(err_arg(format!("Invalid theme enum value: {theme}")));
        };
        eng.settings().set_theme(pref).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_network_local_addresses_json(
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let addrs = discovery::local_addresses();
        unsafe { write_out_json(out_json, &addrs) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_display_list_local_json(
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let displays = discovery::list_local_displays();
        unsafe { write_out_json(out_json, &displays) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_discovery_refresh(engine: *mut RemotersEngine) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.discovery().refresh();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_discovery_get_hosts_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let hosts = eng.discovery().hosts();
        unsafe { write_out_json(out_json, &hosts) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_update_check(
    engine: *mut RemotersEngine,
    manual: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.check_for_updates(manual).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_update_download_and_install(
    engine: *mut RemotersEngine,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.download_and_install_update().map_err(map_anyhow)
    })
}

// ============================================================================
// Account, Devices, Groups, WoL, TOTP & Heartbeat
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_get_state_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let dto = eng.account().state_dto();
        unsafe { write_out_json(out_json, &dto) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_sign_in(
    engine: *mut RemotersEngine,
    server_url: *const c_char,
    username: *const c_char,
    password: *const c_char,
    totp_code_nullable: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let url = unsafe { read_required_str(server_url, "server_url")? }.to_owned();
        let user = unsafe { read_required_str(username, "username")? }.to_owned();
        let pass = unsafe { read_required_str(password, "password")? }.to_owned();
        let totp =
            unsafe { read_optional_str(totp_code_nullable, "totp_code")? }.map(ToOwned::to_owned);
        eng.account()
            .sign_in(url, user, pass, totp)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_register(
    engine: *mut RemotersEngine,
    server_url: *const c_char,
    username: *const c_char,
    password: *const c_char,
    display_name_nullable: *const c_char,
    invite_code_nullable: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let url = unsafe { read_required_str(server_url, "server_url")? }.to_owned();
        let user = unsafe { read_required_str(username, "username")? }.to_owned();
        let pass = unsafe { read_required_str(password, "password")? }.to_owned();
        let display = unsafe { read_optional_str(display_name_nullable, "display_name")? }
            .map(ToOwned::to_owned);
        let invite = unsafe { read_optional_str(invite_code_nullable, "invite_code")? }
            .map(ToOwned::to_owned);
        eng.account()
            .register(url, user, pass, display, invite)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_sign_out(engine: *mut RemotersEngine) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.account().sign_out();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_refresh_devices(
    engine: *mut RemotersEngine,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.account().refresh_devices().map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_delete_device(
    engine: *mut RemotersEngine,
    device_id: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(device_id, "device_id")? }.to_owned();
        eng.account().delete_device(id).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_wake_device(
    engine: *mut RemotersEngine,
    device_id: *const c_char,
    out_request_id: *mut u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(device_id, "device_id")? }.to_owned();
        let req_id = eng.account().wake_device(id).map_err(map_anyhow)?;
        if !out_request_id.is_null() {
            unsafe { *out_request_id = req_id };
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_send_device_command(
    engine: *mut RemotersEngine,
    device_id: *const c_char,
    command_type: *const c_char,
    payload_json_nullable: *const c_char,
    out_request_id: *mut u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(device_id, "device_id")? }.to_owned();
        let cmd = unsafe { read_required_str(command_type, "command_type")? };
        let payload = unsafe { read_optional_str(payload_json_nullable, "payload_json")? };
        let req_id = eng
            .account()
            .send_device_command(id, cmd, payload)
            .map_err(map_anyhow)?;
        if !out_request_id.is_null() {
            unsafe { *out_request_id = req_id };
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_trigger_heartbeat(
    engine: *mut RemotersEngine,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.account().trigger_heartbeat().map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_totp_setup(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let resp = eng.account().totp_setup().map_err(map_anyhow)?;
        unsafe { write_out_json(out_json, &resp) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_totp_enable(
    engine: *mut RemotersEngine,
    code: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let code_str = unsafe { read_required_str(code, "code")? };
        eng.account().totp_enable(code_str).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_account_totp_disable(
    engine: *mut RemotersEngine,
    code: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let code_str = unsafe { read_required_str(code, "code")? };
        eng.account().totp_disable(code_str).map_err(map_anyhow)
    })
}

// ============================================================================
// Host Sharing & Background Daemon / Service IPC
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_start(
    engine: *mut RemotersEngine,
    config_json: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let cfg = match unsafe { read_optional_str(config_json, "config_json")? } {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str::<HostStartConfig>(raw)
                .map_err(|e| err_arg(format!("Invalid host config JSON: {e}")))?,
            _ => HostStartConfig::default(),
        };
        eng.host().start_host(cfg).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_stop(engine: *mut RemotersEngine) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.host().stop_host();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_get_state_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let dto = eng.host().state_dto();
        unsafe { write_out_json(out_json, &dto) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_rotate_pairing_code(
    engine: *mut RemotersEngine,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.host().rotate_pairing_code().map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_set_control_mode(
    engine: *mut RemotersEngine,
    control_mode: RemotersControlMode,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.host()
            .set_control_mode(HostControlMode::from_u32(control_mode));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_set_privacy_screen(
    engine: *mut RemotersEngine,
    enabled: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.host().set_privacy_screen(enabled);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_disconnect_peer(
    engine: *mut RemotersEngine,
    peer_addr_nullable: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let peer = unsafe { read_optional_str(peer_addr_nullable, "peer_addr")? };
        eng.host().disconnect_peer(peer);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_host_respond_approval(
    engine: *mut RemotersEngine,
    request_id: *const c_char,
    approved: bool,
    view_only: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let req_id = unsafe { read_required_str(request_id, "request_id")? };
        eng.host()
            .respond_approval(req_id, approved, view_only)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_service_poll_status(
    engine: *mut RemotersEngine,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.host().poll_service_status();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_service_get_snapshot_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let snap = eng.host().service_snapshot();
        unsafe { write_out_json(out_json, &snap) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_service_install(
    engine: *mut RemotersEngine,
    config_json_nullable: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let cfg = match unsafe { read_optional_str(config_json_nullable, "config_json")? } {
            Some(raw) if !raw.trim().is_empty() => Some(
                serde_json::from_str::<ServiceConfig>(raw)
                    .map_err(|e| err_arg(format!("Invalid service config JSON: {e}")))?,
            ),
            _ => None,
        };
        eng.host().install_service(cfg);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_service_uninstall(engine: *mut RemotersEngine) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.host().uninstall_service();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_service_send_command_json(
    engine: *mut RemotersEngine,
    service_request_json: *const c_char,
    out_response_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let raw = unsafe { read_required_str(service_request_json, "service_request_json")? };
        let req: ServiceRequest = serde_json::from_str(raw)
            .map_err(|e| err_arg(format!("Invalid service request JSON: {e}")))?;
        let resp = eng.host().send_service_command(&req).map_err(map_anyhow)?;
        unsafe { write_out_json(out_response_json, &resp) }
    })
}

// ============================================================================
// Viewer Session Lifecycle & Zero-Copy Frame Acquisition
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_open(
    engine: *mut RemotersEngine,
    connect_params_json: *const c_char,
    out_session_id: *mut u64,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_session_id.is_null() {
            return Err(err_null("out_session_id"));
        }
        unsafe { *out_session_id = 0 };
        let eng = unsafe { engine_ref(engine)? };
        let raw = unsafe { read_required_str(connect_params_json, "connect_params_json")? };
        let mut params: ConnectParams = serde_json::from_str(raw)
            .map_err(|e| err_arg(format!("Invalid connect_params JSON: {e}")))?;
        if let Some(dev_id) = params
            .remote_control_device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some((relay, pairing_code)) = eng.account().connection_hints_for_device(dev_id)
        {
            if params.relay_fallback.is_none() {
                params.relay_fallback = Some(relay);
            }
            if params.pairing_code.trim().is_empty()
                && let Some(code) = pairing_code
            {
                params.pairing_code = code;
            }
        }
        let id = eng.sessions().open(params).map_err(map_anyhow)?;
        unsafe { *out_session_id = id };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_close(
    engine: *mut RemotersEngine,
    session_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.sessions().close(session_id).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_reconnect(
    engine: *mut RemotersEngine,
    session_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.sessions().reconnect(session_id).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_list_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let list = eng.sessions().list();
        unsafe { write_out_json(out_json, &list) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_get_telemetry_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let telemetry = slot.telemetry_dto();
        unsafe { write_out_json(out_json, &telemetry) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_acquire_video_frame(
    engine: *mut RemotersEngine,
    session_id: u64,
    last_seen_seq: u64,
    out_frame: *mut RemotersVideoFrame,
    out_has_new_frame: *mut bool,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_frame.is_null() {
            return Err(err_null("out_frame"));
        }
        if out_has_new_frame.is_null() {
            return Err(err_null("out_has_new_frame"));
        }
        unsafe {
            *out_frame = RemotersVideoFrame::default();
            *out_has_new_frame = false;
        }
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        if let Some(frame) = slot.acquire_video_frame(last_seen_seq) {
            fill_video_frame(frame, unsafe { &mut *out_frame });
            unsafe { *out_has_new_frame = true };
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_acquire_static_overlay(
    engine: *mut RemotersEngine,
    session_id: u64,
    last_seen_generation: u64,
    out_overlay: *mut RemotersStaticOverlayFrame,
    out_active: *mut bool,
    out_changed: *mut bool,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_overlay.is_null() {
            return Err(err_null("out_overlay"));
        }
        if out_active.is_null() {
            return Err(err_null("out_active"));
        }
        if out_changed.is_null() {
            return Err(err_null("out_changed"));
        }
        unsafe {
            *out_overlay = RemotersStaticOverlayFrame::default();
            *out_active = false;
            *out_changed = false;
        }
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let (active, changed, snap) = slot.acquire_static_overlay(last_seen_generation);
        unsafe {
            *out_active = active;
            *out_changed = changed;
        }
        if let Some(overlay) = snap {
            fill_static_overlay(overlay, unsafe { &mut *out_overlay });
        }
        Ok(())
    })
}

// ============================================================================
// Session Input, Cursor & Control Center Toggles
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_pointer_move(
    engine: *mut RemotersEngine,
    session_id: u64,
    x: u16,
    y: u16,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.send_input(Input::Move(make_point(x, y)))
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_pointer_button(
    engine: *mut RemotersEngine,
    session_id: u64,
    x: u16,
    y: u16,
    button: RemotersMouseButton,
    down: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let btn = button_from_u8(button).map_err(map_anyhow)?;
        slot.send_input(Input::Button {
            at: make_point(x, y),
            button: btn,
            down,
        })
        .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_key(
    engine: *mut RemotersEngine,
    session_id: u64,
    vk_code: u16,
    down: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.send_input(Input::Key {
            code: vk_code,
            down,
        })
        .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_text_input(
    engine: *mut RemotersEngine,
    session_id: u64,
    utf8_text: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let text = unsafe { read_required_str(utf8_text, "utf8_text")? };
        slot.send_text_input(text).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_scroll(
    engine: *mut RemotersEngine,
    session_id: u64,
    x: u16,
    y: u16,
    vertical: i16,
    horizontal: i16,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.send_input(Input::Scroll {
            at: make_point(x, y),
            vertical,
            horizontal,
        })
        .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_release_all(
    engine: *mut RemotersEngine,
    session_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.send_input(Input::Release).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_gamepad(
    engine: *mut RemotersEngine,
    session_id: u64,
    gamepad: *const RemotersGamepadInput,
) -> RemotersStatus {
    ffi_guard(|| {
        if gamepad.is_null() {
            return Err(err_null("gamepad"));
        }
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let g = unsafe { *gamepad };
        slot.send_input(Input::Gamepad(make_gamepad(
            g.slot,
            g.connected,
            g.buttons,
            g.left_trigger,
            g.right_trigger,
            g.left_x,
            g.left_y,
            g.right_x,
            g.right_y,
        )))
        .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_host_cursor_embedded(
    engine: *mut RemotersEngine,
    session_id: u64,
    embedded: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.set_host_cursor_embedded(embedded);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_get_cursor_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let cursor = slot.cursor_dto();
        unsafe { write_out_json(out_json, &cursor) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_audio_muted(
    engine: *mut RemotersEngine,
    session_id: u64,
    muted: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.set_audio_muted(muted);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_mic_enabled(
    engine: *mut RemotersEngine,
    session_id: u64,
    enabled: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.set_mic_enabled(enabled);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_remote_privacy(
    engine: *mut RemotersEngine,
    session_id: u64,
    enabled: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.set_remote_privacy(enabled);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_bitrate(
    engine: *mut RemotersEngine,
    session_id: u64,
    bitrate_mbps: u16,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.set_bitrate(bitrate_mbps);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_frame_pacing(
    engine: *mut RemotersEngine,
    session_id: u64,
    pacing: RemotersFramePacing,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.set_frame_pacing(FramePacingMode::from_u8(pacing));
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_stream_quality_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    quality_json: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let raw = unsafe { read_required_str(quality_json, "quality_json")? };
        let patch: StreamQualityPatch =
            serde_json::from_str(raw).map_err(|e| err_arg(format!("Invalid quality_json: {e}")))?;
        slot.apply_quality_patch(patch);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_switch_display(
    engine: *mut RemotersEngine,
    session_id: u64,
    display_id: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let id = unsafe { read_required_str(display_id, "display_id")? };
        slot.switch_display(id).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_static_rgb_enabled(
    engine: *mut RemotersEngine,
    session_id: u64,
    enabled: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.set_static_rgb_enabled(enabled);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_clipboard_text(
    engine: *mut RemotersEngine,
    session_id: u64,
    utf8_text: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let text = unsafe { read_required_str(utf8_text, "utf8_text")? };
        slot.send_clipboard_text(text).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_clipboard_image(
    engine: *mut RemotersEngine,
    session_id: u64,
    format: RemotersClipboardImageFormat,
    bytes: *const u8,
    len: usize,
) -> RemotersStatus {
    ffi_guard(|| {
        if bytes.is_null() {
            return Err(err_null("bytes"));
        }
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let fmt = clipboard_image_format_from_u8(format).map_err(map_anyhow)?;
        let slice = unsafe { std::slice::from_raw_parts(bytes, len) };
        slot.send_clipboard_image(fmt, slice).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_send_files(
    engine: *mut RemotersEngine,
    session_id: u64,
    paths_json: *const c_char,
    coherence_window_id: u64,
    has_drop_point: bool,
    drop_x: f32,
    drop_y: f32,
    is_clipboard: bool,
    out_transfer_id: *mut u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let raw = unsafe { read_required_str(paths_json, "paths_json")? };
        let paths: Vec<String> = serde_json::from_str(raw)
            .map_err(|e| err_arg(format!("Invalid paths_json array: {e}")))?;
        let drop_pt = has_drop_point.then_some((drop_x, drop_y));
        let transfer_id = slot
            .send_files(&paths, coherence_window_id, drop_pt, is_clipboard)
            .map_err(map_anyhow)?;
        if !out_transfer_id.is_null() {
            unsafe { *out_transfer_id = transfer_id };
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_cancel_transfer(
    engine: *mut RemotersEngine,
    session_id: u64,
    transfer_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.cancel_transfer(transfer_id).map_err(map_anyhow)
    })
}

// ============================================================================
// Instant Replay & In-Session Rewind (DVR)
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_set_replay_preset(
    engine: *mut RemotersEngine,
    session_id: u64,
    preset_secs: u32,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let _ = slot.set_replay_preset(preset_secs);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_get_replay_status_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let status = slot.replay_status();
        unsafe { write_out_json(out_json, &status) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_save_replay_clip(
    engine: *mut RemotersEngine,
    session_id: u64,
    output_dir_nullable: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let handle = eng.runtime_handle().map_err(map_anyhow)?;
        let dir =
            unsafe { read_optional_str(output_dir_nullable, "output_dir")? }.map(PathBuf::from);
        slot.save_replay_clip_async(dir, &handle);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_rewind_enter(
    engine: *mut RemotersEngine,
    session_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.rewind_enter().map_err(map_anyhow)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_rewind_exit(
    engine: *mut RemotersEngine,
    session_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let _ = slot.rewind_exit();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_rewind_seek(
    engine: *mut RemotersEngine,
    session_id: u64,
    position_us: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.rewind_seek(position_us).map_err(map_anyhow)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_rewind_set_playing(
    engine: *mut RemotersEngine,
    session_id: u64,
    playing: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.rewind_set_playing(playing).map_err(map_anyhow)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_acquire_rewind_frame(
    engine: *mut RemotersEngine,
    session_id: u64,
    last_seen_seq: u64,
    out_frame: *mut RemotersVideoFrame,
    out_has_new_frame: *mut bool,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_frame.is_null() {
            return Err(err_null("out_frame"));
        }
        if out_has_new_frame.is_null() {
            return Err(err_null("out_has_new_frame"));
        }
        unsafe {
            *out_frame = RemotersVideoFrame::default();
            *out_has_new_frame = false;
        }
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        if let Some(frame) = slot.acquire_rewind_frame(last_seen_seq) {
            fill_video_frame(frame, unsafe { &mut *out_frame });
            unsafe { *out_has_new_frame = true };
        }
        Ok(())
    })
}

// ============================================================================
// Coherence Mode
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_coherence_set_enabled(
    engine: *mut RemotersEngine,
    session_id: u64,
    enabled: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let _ = slot.coherence_set_enabled(enabled);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_coherence_get_snapshot_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let snap = slot.coherence_snapshot();
        unsafe { write_out_json(out_json, &snap) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_coherence_list_apps(
    engine: *mut RemotersEngine,
    session_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        slot.coherence_list_apps();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_coherence_send_command_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    command_json: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let raw = unsafe { read_required_str(command_json, "command_json")? };
        let cmd: CoherenceViewerCommand = serde_json::from_str(raw)
            .map_err(|e| err_arg(format!("Invalid coherence command JSON: {e}")))?;
        slot.coherence_send_command(cmd).map_err(map_anyhow)
    })
}

// ============================================================================
// Soft KVM & Sidecar
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_kvm_get_topology_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let topo = eng.kvm().topology();
        unsafe { write_out_json(out_json, &topo) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_kvm_save_topology_json(
    engine: *mut RemotersEngine,
    topology_json: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let raw = unsafe { read_required_str(topology_json, "topology_json")? };
        let topo = serde_json::from_str(raw)
            .map_err(|e| err_arg(format!("Invalid KVM topology JSON: {e}")))?;
        eng.kvm().save_topology(topo).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_kvm_set_enabled(
    engine: *mut RemotersEngine,
    enabled: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.kvm().set_enabled(enabled);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_kvm_get_state_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let dto = eng.kvm().state_dto();
        unsafe { write_out_json(out_json, &dto) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_sidecar_request_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    spec_json: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let raw = unsafe { read_required_str(spec_json, "spec_json")? };
        let spec: SidecarDisplaySpec = serde_json::from_str(raw)
            .map_err(|e| err_arg(format!("Invalid sidecar spec JSON: {e}")))?;
        slot.sidecar_request(spec).map_err(map_anyhow)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_sidecar_stop(
    engine: *mut RemotersEngine,
    session_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let _ = slot.sidecar_stop();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_session_sidecar_get_state_json(
    engine: *mut RemotersEngine,
    session_id: u64,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let slot = eng.sessions().get(session_id).map_err(map_anyhow)?;
        let state = slot.sidecar_state();
        unsafe { write_out_json(out_json, &state) }
    })
}

// ============================================================================
// herdr-core Multi-Machine Coding Agent Console (Additive v1 Extension)
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_engine_set_agent_output_callback(
    engine: *mut RemotersEngine,
    callback: Option<RemotersAgentOutputCallback>,
    user_data: *mut c_void,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.agents().set_output_callback(callback, user_data);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_list_machines_json(
    engine: *mut RemotersEngine,
    out_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let machines = eng.agents().list_machines_snapshot();
        unsafe { write_out_json(out_json, &machines) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_connect_machine(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
    display_name: *const c_char,
    address: *const c_char,
    pairing_code: *const c_char,
    relay_fallback_json_nullable: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? }.to_owned();
        let display = unsafe { read_optional_str(display_name, "display_name")? }
            .unwrap_or("")
            .to_owned();
        let addr = unsafe { read_optional_str(address, "address")? }
            .unwrap_or("")
            .to_owned();
        let mut code = unsafe { read_optional_str(pairing_code, "pairing_code")? }
            .unwrap_or("")
            .to_owned();
        let mut relay =
            unsafe { read_optional_str(relay_fallback_json_nullable, "relay_fallback_json")? }
                .map(ToOwned::to_owned);
        if id != "local"
            && let Some((hint_relay, hint_code)) = eng.account().connection_hints_for_device(&id)
        {
            if code.trim().is_empty()
                && let Some(hc) = hint_code
            {
                code = hc;
            }
            let needs_relay_enrichment = match relay.as_deref().map(str::trim) {
                None | Some("") => true,
                Some(raw) => serde_json::from_str::<
                    remoters_desktop_engine::viewer::RelayFallbackParams,
                >(raw)
                .map(|p| p.token.trim().is_empty())
                .unwrap_or(false),
            };
            if needs_relay_enrichment {
                let mut merged = hint_relay;
                if let Some(raw) = relay.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && let Ok(parsed) = serde_json::from_str::<
                        remoters_desktop_engine::viewer::RelayFallbackParams,
                    >(raw)
                {
                    if !parsed.server_url.trim().is_empty() {
                        merged.server_url = parsed.server_url;
                    }
                    if !parsed.token.trim().is_empty() {
                        merged.token = parsed.token;
                    }
                    if !parsed.device_id.trim().is_empty() {
                        merged.device_id = parsed.device_id;
                    }
                    if parsed.iroh_endpoint_id.is_some() {
                        merged.iroh_endpoint_id = parsed.iroh_endpoint_id;
                    }
                    if parsed.iroh_relay_url.is_some() {
                        merged.iroh_relay_url = parsed.iroh_relay_url;
                    }
                    if !parsed.iroh_direct_addrs.is_empty() {
                        merged.iroh_direct_addrs = parsed.iroh_direct_addrs;
                    }
                }
                if let Ok(serialized) = serde_json::to_string(&merged) {
                    relay = Some(serialized);
                }
            }
        }
        eng.agents()
            .connect_machine(id, display, addr, code, relay)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_disconnect_machine(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? };
        eng.agents().disconnect_machine(id).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_run_terminal(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
    params_json: *const c_char,
    out_terminal_json: *mut *mut c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_terminal_json.is_null() {
            return Err(err_null("out_terminal_json"));
        }
        unsafe { *out_terminal_json = std::ptr::null_mut() };
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? };
        let params = unsafe { read_optional_str(params_json, "params_json")? }.unwrap_or("{}");
        let terminal = eng.agents().run_terminal(id, params).map_err(map_anyhow)?;
        unsafe { write_out_json(out_terminal_json, &terminal) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_attach_terminal(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
    terminal_address: *const c_char,
    cols: u16,
    rows: u16,
    out_attach_id: *mut u64,
) -> RemotersStatus {
    ffi_guard(|| {
        if out_attach_id.is_null() {
            return Err(err_null("out_attach_id"));
        }
        unsafe { *out_attach_id = 0 };
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? };
        let addr = unsafe { read_required_str(terminal_address, "terminal_address")? };
        let attach_id = eng
            .agents()
            .attach_terminal(id, addr, cols, rows)
            .map_err(map_anyhow)?;
        unsafe { *out_attach_id = attach_id };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_detach_terminal(
    engine: *mut RemotersEngine,
    attach_id: u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.agents().detach_terminal(attach_id).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_send_bytes(
    engine: *mut RemotersEngine,
    attach_id: u64,
    data: *const u8,
    len: usize,
    automatic_input: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        if len > 0 && data.is_null() {
            return Err(err_null("data"));
        }
        let bytes = if len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(data, len) }
        };
        eng.agents()
            .send_bytes(attach_id, bytes, automatic_input)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_resize_terminal(
    engine: *mut RemotersEngine,
    attach_id: u64,
    cols: u16,
    rows: u16,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.agents()
            .resize_terminal(attach_id, cols, rows)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_set_focus(
    engine: *mut RemotersEngine,
    attach_id: u64,
    focused: bool,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        eng.agents()
            .set_focus(attach_id, focused)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_interrupt_terminal(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
    terminal_address: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? };
        let addr = unsafe { read_required_str(terminal_address, "terminal_address")? };
        eng.agents()
            .interrupt_terminal(id, addr)
            .map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_kill_terminal(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
    terminal_address: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? };
        let addr = unsafe { read_required_str(terminal_address, "terminal_address")? };
        eng.agents().kill_terminal(id, addr).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_remove_terminal(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
    terminal_address: *const c_char,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? };
        let addr = unsafe { read_required_str(terminal_address, "terminal_address")? };
        eng.agents().remove_terminal(id, addr).map_err(map_anyhow)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remoters_agent_put_file(
    engine: *mut RemotersEngine,
    machine_id: *const c_char,
    terminal_address: *const c_char,
    local_file_path: *const c_char,
    out_request_id: *mut u64,
) -> RemotersStatus {
    ffi_guard(|| {
        let eng = unsafe { engine_ref(engine)? };
        let id = unsafe { read_required_str(machine_id, "machine_id")? };
        let addr = unsafe { read_required_str(terminal_address, "terminal_address")? };
        let path = unsafe { read_required_str(local_file_path, "local_file_path")? };
        let req_id = eng.agents().put_file(id, addr, path).map_err(map_anyhow)?;
        if !out_request_id.is_null() {
            unsafe { *out_request_id = req_id };
        }
        Ok(())
    })
}

// Keep unused import check happy across targets.
#[allow(dead_code)]
fn _version_ref() -> &'static str {
    ENGINE_VERSION
}
