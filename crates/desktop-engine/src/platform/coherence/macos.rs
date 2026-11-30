//! macOS native Coherence Mode host backend using CoreGraphics (`CGWindowListCopyWindowInfo`),
//! Accessibility (`AXUIElement`), and whitelisted `/Applications/*.app` launching.

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    sync::Mutex,
};

use anyhow::{Result, bail, ensure};
use core_foundation::{
    array::CFArray,
    base::{CFRelease, CFRetain, CFTypeRef, TCFType},
    boolean::CFBoolean,
    dictionary::CFDictionaryRef,
    number::CFNumber,
    string::CFString,
};
use core_graphics::{
    display::CGMainDisplayID,
    geometry::{CGPoint, CGRect, CGSize},
};
use remoters_core::{
    CoherenceAppEntry, CoherenceWindowDescriptor, CoherenceWindowRect, CoherenceWindowState,
    MAX_COHERENCE_APPS, MAX_COHERENCE_WINDOWS,
};

use super::{
    CoherenceBackend, CoherencePlatformSnapshot, assign_popup_owners, canonical_path_within_roots,
    monitor_relative_to_virtual_rect, normalize_window_rect_to_monitor, resolve_whitelisted_app,
};

type AXError = i32;
type AXUIElementRef = *const c_void;
type AXValueRef = *const c_void;
type CGWindowListOption = u32;
type CGWindowID = u32;

const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: CGWindowListOption = 1 << 0;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: CGWindowListOption = 1 << 4;
const K_CG_NULL_WINDOW_ID: CGWindowID = 0;

const K_AX_ERROR_SUCCESS: AXError = 0;
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: CGWindowListOption, relative_to: CGWindowID)
    -> CFTypeRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect) -> bool;
    fn CGDisplayBounds(display: u32) -> CGRect;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: *const c_void,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: *const c_void,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: *const c_void) -> AXError;
    fn AXValueCreate(value_type: u32, value_ptr: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, value_type: u32, value_ptr: *mut c_void) -> bool;
    fn AXValueGetTypeID() -> usize;
}

struct OwnedCf(CFTypeRef);

impl OwnedCf {
    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for OwnedCf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

#[derive(Clone, Debug)]
struct CachedMacWindow {
    pid: u32,
    title: String,
    virtual_bounds: (i32, i32, u32, u32),
}

pub struct MacosCoherenceBackend {
    cache: Mutex<HashMap<u64, CachedMacWindow>>,
}

impl MacosCoherenceBackend {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn find_ax_window(&self, window_id: u64) -> Result<(OwnedCf, OwnedCf)> {
        ensure!(
            unsafe { AXIsProcessTrusted() },
            "macOS Accessibility permission is required to control Coherence windows."
        );
        let cached = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&window_id)
            .cloned();
        let Some(info) = cached else {
            bail!("Window {window_id} is not in the current macOS window snapshot.");
        };
        let app_ptr = unsafe { AXUIElementCreateApplication(info.pid as i32) };
        ensure!(
            !app_ptr.is_null(),
            "Failed to open AXUIElement for pid {}.",
            info.pid
        );
        let app = OwnedCf(app_ptr);
        let windows = copy_ax_children(app.as_ptr(), "AXWindows");
        ensure!(
            !windows.is_empty(),
            "Application pid {} has no accessible AXWindows.",
            info.pid
        );

        let mut best_idx = 0usize;
        let mut best_score = i64::MAX;
        for (idx, win) in windows.iter().enumerate() {
            let mut score = 0i64;
            if let Some((x, y, w, h)) = copy_ax_rect(win.as_ptr()) {
                score += (x.round() as i64 - i64::from(info.virtual_bounds.0)).abs()
                    + (y.round() as i64 - i64::from(info.virtual_bounds.1)).abs()
                    + (w.round() as i64 - i64::from(info.virtual_bounds.2)).abs()
                    + (h.round() as i64 - i64::from(info.virtual_bounds.3)).abs();
            } else {
                score += 10_000;
            }
            if !info.title.is_empty()
                && copy_ax_string(win.as_ptr(), "AXTitle").as_deref() != Some(info.title.as_str())
            {
                score += 5_000;
            }
            if score < best_score {
                best_score = score;
                best_idx = idx;
            }
        }
        let chosen = windows.into_iter().nth(best_idx).unwrap();
        Ok((app, chosen))
    }
}

fn dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    let cf_key = CFString::new(key);
    let raw = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) != CFStringGetTypeID() {
            return None;
        }
        Some(CFString::wrap_under_get_rule(raw.cast()).to_string())
    }
}

fn dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let cf_key = CFString::new(key);
    let raw = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) != CFNumberGetTypeID() {
            return None;
        }
        CFNumber::wrap_under_get_rule(raw.cast()).to_i64()
    }
}

fn dict_f64(dict: CFDictionaryRef, key: &str) -> Option<f64> {
    let cf_key = CFString::new(key);
    let raw = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) != CFNumberGetTypeID() {
            return None;
        }
        CFNumber::wrap_under_get_rule(raw.cast()).to_f64()
    }
}

fn dict_rect(dict: CFDictionaryRef, key: &str) -> Option<CGRect> {
    let cf_key = CFString::new(key);
    let raw = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) != CFDictionaryGetTypeID() {
            return None;
        }
        let mut rect = CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(0.0, 0.0));
        if CGRectMakeWithDictionaryRepresentation(raw.cast(), &mut rect) {
            Some(rect)
        } else {
            None
        }
    }
}

fn copy_ax_attr(element: AXUIElementRef, attr: &str) -> Option<OwnedCf> {
    if element.is_null() {
        return None;
    }
    let key = CFString::new(attr);
    let mut out: CFTypeRef = null_mut();
    let err = unsafe {
        AXUIElementCopyAttributeValue(element, key.as_concrete_TypeRef().cast(), &mut out)
    };
    if err != K_AX_ERROR_SUCCESS || out.is_null() {
        return None;
    }
    Some(OwnedCf(out))
}

fn copy_ax_string(element: AXUIElementRef, attr: &str) -> Option<String> {
    let raw = copy_ax_attr(element, attr)?;
    unsafe {
        if CFGetTypeID(raw.as_ptr()) != CFStringGetTypeID() {
            return None;
        }
        let text = CFString::wrap_under_get_rule(raw.as_ptr().cast()).to_string();
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }
}

fn copy_ax_rect(element: AXUIElementRef) -> Option<(f32, f32, f32, f32)> {
    let pos_val = copy_ax_attr(element, "AXPosition")?;
    let size_val = copy_ax_attr(element, "AXSize")?;
    let ax_value_type_id = unsafe { AXValueGetTypeID() };
    if unsafe { CFGetTypeID(pos_val.as_ptr()) } != ax_value_type_id
        || unsafe { CFGetTypeID(size_val.as_ptr()) } != ax_value_type_id
    {
        return None;
    }
    let mut point = CGPoint::new(0.0, 0.0);
    let mut size = CGSize::new(0.0, 0.0);
    let got_pos = unsafe {
        AXValueGetValue(
            pos_val.as_ptr(),
            K_AX_VALUE_CGPOINT_TYPE,
            (&mut point as *mut CGPoint).cast(),
        )
    };
    let got_size = unsafe {
        AXValueGetValue(
            size_val.as_ptr(),
            K_AX_VALUE_CGSIZE_TYPE,
            (&mut size as *mut CGSize).cast(),
        )
    };
    if !got_pos || !got_size {
        return None;
    }
    Some((
        point.x as f32,
        point.y as f32,
        size.width as f32,
        size.height as f32,
    ))
}

fn copy_ax_children(element: AXUIElementRef, attr: &str) -> Vec<OwnedCf> {
    let Some(raw) = copy_ax_attr(element, attr) else {
        return Vec::new();
    };
    unsafe {
        if CFGetTypeID(raw.as_ptr()) != CFArrayGetTypeID() {
            return Vec::new();
        }
        let array: CFArray<*const c_void> = CFArray::wrap_under_get_rule(raw.as_ptr().cast());
        let mut out = Vec::with_capacity((array.len().max(0) as usize).min(64));
        for item in array.iter().take(64) {
            let ptr: CFTypeRef = *item;
            if !ptr.is_null() {
                CFRetain(ptr);
                out.push(OwnedCf(ptr));
            }
        }
        out
    }
}

fn query_focused_pid_and_title() -> Option<(u32, Option<String>)> {
    if !unsafe { AXIsProcessTrusted() } {
        return None;
    }
    let sys_ptr = unsafe { AXUIElementCreateSystemWide() };
    if sys_ptr.is_null() {
        return None;
    }
    let sys = OwnedCf(sys_ptr);
    let focused_app = copy_ax_attr(sys.as_ptr(), "AXFocusedApplication")?;
    let focused_win = copy_ax_attr(focused_app.as_ptr(), "AXFocusedWindow");
    let title = focused_win
        .as_ref()
        .and_then(|win| copy_ax_string(win.as_ptr(), "AXTitle"));
    // Match frontmost pid via CGWindowList order if AXUIElementGetPid isn't needed;
    // return 0 sentinel + title to help identify focused window.
    Some((0, title))
}

fn should_skip_macos_owner(owner: &str) -> bool {
    matches!(
        owner,
        "Window Server"
            | "Dock"
            | "Control Center"
            | "Notification Center"
            | "SystemUIServer"
            | "Wallpaper"
            | "Spotlight"
            | "loginwindow"
    )
}

fn application_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for path in ["/Applications", "/System/Applications"] {
        let pb = PathBuf::from(path);
        if pb.is_dir() {
            roots.push(pb);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let user_apps = PathBuf::from(home).join("Applications");
        if user_apps.is_dir() {
            roots.push(user_apps);
        }
    }
    roots
}

fn collect_app_bundles(
    dir: &Path,
    depth: u8,
    seen: &mut HashSet<String>,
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
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        let is_app = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        if is_app {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let name = stem.trim();
            if name.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
                continue;
            }
            let Ok(canon) = std::fs::canonicalize(&path) else {
                continue;
            };
            let mut app = CoherenceAppEntry {
                id: canon.to_string_lossy().into_owned(),
                name: name.to_owned(),
                exec_hint: path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(name)
                    .to_owned(),
            };
            app.sanitize();
            out.push(app);
        } else if depth > 1 {
            collect_app_bundles(&path, depth - 1, seen, out);
        }
    }
}

impl CoherenceBackend for MacosCoherenceBackend {
    fn snapshot_windows(
        &self,
        monitor_bounds: Option<(i32, i32, u32, u32)>,
    ) -> Result<CoherencePlatformSnapshot> {
        let (screen_width, screen_height) = match monitor_bounds {
            Some((_, _, w, h)) if w > 0 && h > 0 => (w, h),
            _ => {
                let rect = unsafe { CGDisplayBounds(CGMainDisplayID()) };
                (
                    rect.size.width.max(1.0).round() as u32,
                    rect.size.height.max(1.0).round() as u32,
                )
            }
        };

        let raw_list = unsafe {
            CGWindowListCopyWindowInfo(
                K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
                K_CG_NULL_WINDOW_ID,
            )
        };
        if raw_list.is_null() {
            return Ok(CoherencePlatformSnapshot {
                screen_width,
                screen_height,
                atlas_width: None,
                atlas_height: None,
                windows: Vec::new(),
            });
        }
        let owned_list = OwnedCf(raw_list);
        let self_pid = std::process::id();
        let focused_hint = query_focused_pid_and_title().and_then(|(_, t)| t);

        let mut windows = Vec::with_capacity(32);
        let mut next_cache = HashMap::new();
        let mut found_focused = false;

        unsafe {
            if CFGetTypeID(owned_list.as_ptr()) == CFArrayGetTypeID() {
                let array: CFArray<*const c_void> =
                    CFArray::wrap_under_get_rule(owned_list.as_ptr().cast());
                for dict_ref in array.iter() {
                    if windows.len() >= MAX_COHERENCE_WINDOWS {
                        break;
                    }
                    let dict: CFDictionaryRef = (*dict_ref).cast();
                    if dict.is_null() {
                        continue;
                    }
                    let Some(window_id) = dict_i64(dict, "kCGWindowNumber")
                        .and_then(|v| u64::try_from(v).ok())
                        .filter(|&id| id != 0)
                    else {
                        continue;
                    };
                    let pid = dict_i64(dict, "kCGWindowOwnerPID")
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(0);
                    if pid == 0 || pid == self_pid {
                        continue;
                    }
                    let alpha = dict_f64(dict, "kCGWindowAlpha").unwrap_or(1.0);
                    if alpha <= 0.05 {
                        continue;
                    }
                    let layer = dict_i64(dict, "kCGWindowLayer").unwrap_or(0);
                    if layer < 0 || layer > 120 {
                        continue;
                    }
                    let app_name = dict_string(dict, "kCGWindowOwnerName").unwrap_or_default();
                    if app_name.is_empty() || should_skip_macos_owner(&app_name) {
                        continue;
                    }
                    let Some(rect) = dict_rect(dict, "kCGWindowBounds") else {
                        continue;
                    };
                    let raw_x = rect.origin.x.round() as i32;
                    let raw_y = rect.origin.y.round() as i32;
                    let raw_w = rect.size.width.max(0.0).round() as u32;
                    let raw_h = rect.size.height.max(0.0).round() as u32;
                    let is_popup = layer > 0;
                    let min_dim = if is_popup { 8 } else { 24 };
                    if raw_w < min_dim || raw_h < min_dim {
                        continue;
                    }
                    let bounds = normalize_window_rect_to_monitor(
                        raw_x,
                        raw_y,
                        raw_w,
                        raw_h,
                        monitor_bounds,
                    );
                    if !bounds.intersects_screen(screen_width, screen_height) {
                        continue;
                    }
                    let raw_title = dict_string(dict, "kCGWindowName").unwrap_or_default();
                    let title = if raw_title.is_empty() {
                        app_name.clone()
                    } else {
                        raw_title
                    };
                    let is_focused = if !found_focused && !is_popup {
                        let matches_hint = focused_hint
                            .as_deref()
                            .is_none_or(|hint| hint.is_empty() || hint == title);
                        if matches_hint {
                            found_focused = true;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let z_order = windows.len() as u32;
                    next_cache.insert(
                        window_id,
                        CachedMacWindow {
                            pid,
                            title: title.clone(),
                            virtual_bounds: (raw_x, raw_y, raw_w, raw_h),
                        },
                    );
                    windows.push(CoherenceWindowDescriptor {
                        window_id,
                        owner_id: None,
                        pid,
                        title,
                        app_name,
                        bounds,
                        atlas_rect: None,
                        z_order,
                        state: CoherenceWindowState::Normal,
                        is_popup,
                        is_focused,
                    });
                }
            }
        }

        if !found_focused && let Some(first_normal) = windows.iter_mut().find(|w| !w.is_popup) {
            first_normal.is_focused = true;
        }
        assign_popup_owners(&mut windows);
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = next_cache;

        Ok(CoherencePlatformSnapshot {
            screen_width,
            screen_height,
            atlas_width: None,
            atlas_height: None,
            windows,
        })
    }

    fn focus_window(&self, window_id: u64) -> Result<()> {
        let (app, win) = self.find_ax_window(window_id)?;
        let frontmost = CFString::new("AXFrontmost");
        let main_attr = CFString::new("AXMain");
        let raise = CFString::new("AXRaise");
        unsafe {
            let _ = AXUIElementSetAttributeValue(
                app.as_ptr(),
                frontmost.as_concrete_TypeRef().cast(),
                CFBoolean::true_value().as_CFTypeRef(),
            );
            let _ = AXUIElementSetAttributeValue(
                win.as_ptr(),
                main_attr.as_concrete_TypeRef().cast(),
                CFBoolean::true_value().as_CFTypeRef(),
            );
            let _ = AXUIElementPerformAction(win.as_ptr(), raise.as_concrete_TypeRef().cast());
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
        let (_app, win) = self.find_ax_window(window_id)?;
        let (vx, vy, vw, vh) = monitor_relative_to_virtual_rect(bounds, monitor_bounds);
        let cur_rect = copy_ax_rect(win.as_ptr());
        let move_needed = cur_rect.is_none_or(|(cx, cy, _, _)| {
            (cx - vx as f32).abs() >= 1.0 || (cy - vy as f32).abs() >= 1.0
        });
        let resize_needed = cur_rect.is_none_or(|(_, _, cw, ch)| {
            (cw - vw as f32).abs() >= 1.0 || (ch - vh as f32).abs() >= 1.0
        });
        if !move_needed && !resize_needed {
            return Ok(());
        }
        if move_needed {
            let point = CGPoint::new(f64::from(vx), f64::from(vy));
            let pos_val = OwnedCf(unsafe {
                AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&point as *const CGPoint).cast())
            });
            ensure!(
                !pos_val.as_ptr().is_null(),
                "AXValueCreate failed for window {window_id}."
            );
            let pos_key = CFString::new("AXPosition");
            unsafe {
                let _ = AXUIElementSetAttributeValue(
                    win.as_ptr(),
                    pos_key.as_concrete_TypeRef().cast(),
                    pos_val.as_ptr(),
                );
            }
        }
        if resize_needed {
            let size = CGSize::new(f64::from(vw), f64::from(vh));
            let size_val = OwnedCf(unsafe {
                AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&size as *const CGSize).cast())
            });
            ensure!(
                !size_val.as_ptr().is_null(),
                "AXValueCreate failed for window {window_id}."
            );
            let size_key = CFString::new("AXSize");
            unsafe {
                let _ = AXUIElementSetAttributeValue(
                    win.as_ptr(),
                    size_key.as_concrete_TypeRef().cast(),
                    size_val.as_ptr(),
                );
            }
        }
        if let Some(entry) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&window_id)
        {
            entry.virtual_bounds = (
                vx,
                vy,
                u32::try_from(vw).unwrap_or(bounds.width),
                u32::try_from(vh).unwrap_or(bounds.height),
            );
        }
        Ok(())
    }

    fn set_window_state(&self, window_id: u64, state: CoherenceWindowState) -> Result<()> {
        let (_app, win) = self.find_ax_window(window_id)?;
        match state {
            CoherenceWindowState::Minimized => {
                let key = CFString::new("AXMinimized");
                unsafe {
                    let _ = AXUIElementSetAttributeValue(
                        win.as_ptr(),
                        key.as_concrete_TypeRef().cast(),
                        CFBoolean::true_value().as_CFTypeRef(),
                    );
                }
            }
            CoherenceWindowState::Normal => {
                let key = CFString::new("AXMinimized");
                let raise = CFString::new("AXRaise");
                unsafe {
                    let _ = AXUIElementSetAttributeValue(
                        win.as_ptr(),
                        key.as_concrete_TypeRef().cast(),
                        CFBoolean::false_value().as_CFTypeRef(),
                    );
                    let _ =
                        AXUIElementPerformAction(win.as_ptr(), raise.as_concrete_TypeRef().cast());
                }
            }
            CoherenceWindowState::Maximized => {
                if let Some(zoom_btn) = copy_ax_attr(win.as_ptr(), "AXZoomButton") {
                    let press = CFString::new("AXPress");
                    unsafe {
                        let _ = AXUIElementPerformAction(
                            zoom_btn.as_ptr(),
                            press.as_concrete_TypeRef().cast(),
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn close_window(&self, window_id: u64) -> Result<()> {
        let (_app, win) = self.find_ax_window(window_id)?;
        let Some(close_btn) = copy_ax_attr(win.as_ptr(), "AXCloseButton") else {
            bail!("Window {window_id} does not expose AXCloseButton.");
        };
        let press = CFString::new("AXPress");
        let err = unsafe {
            AXUIElementPerformAction(close_btn.as_ptr(), press.as_concrete_TypeRef().cast())
        };
        ensure!(
            err == K_AX_ERROR_SUCCESS,
            "AXCloseButton AXPress failed (err {err})."
        );
        Ok(())
    }

    fn list_apps(&self) -> Result<Vec<CoherenceAppEntry>> {
        let roots = application_roots();
        let mut seen = HashSet::new();
        let mut apps = Vec::with_capacity(64);
        for root in &roots {
            collect_app_bundles(root, 2, &mut seen, &mut apps);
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
            bail!("App ID is not in the host-approved macOS Applications whitelist.");
        };
        let roots = application_roots();
        let canonical = canonical_path_within_roots(Path::new(&entry.id), &roots)?;
        let is_bundle = canonical
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            && canonical.is_dir();
        ensure!(is_bundle, "Only .app bundles can be launched on macOS.");
        Command::new("/usr/bin/open")
            .arg("-a")
            .arg(&canonical)
            .spawn()
            .map_err(|err| anyhow::anyhow!("Failed to launch {}: {err}", entry.name))?;
        Ok(())
    }
}
