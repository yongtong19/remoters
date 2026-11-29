//! macOS Accessibility (`AXUIElement`) native UI tree collector.

use std::{collections::VecDeque, ffi::c_void, ptr::null_mut, time::Instant};

use core_foundation::{
    array::CFArray,
    base::{CFRelease, CFRetain, CFTypeRef, TCFType},
    boolean::CFBoolean,
    number::CFNumber,
    string::CFString,
};
use core_graphics::geometry::{CGPoint, CGSize};
use remoters_core::{UiNode, UiTreeRequest, UiTreeScope, UiTreeSnapshot};

use super::{COLLECT_TIME_BUDGET, is_interactive_role, normalize_bounds_to_monitor};

type AXError = i32;
type AXUIElementRef = *const c_void;
type AXValueRef = *const c_void;

const K_AX_ERROR_SUCCESS: AXError = 0;
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: *const c_void,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXValueGetValue(value: AXValueRef, value_type: u32, value_ptr: *mut c_void) -> bool;
    fn AXValueGetTypeID() -> usize;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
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
        let s = CFString::wrap_under_get_rule(raw.as_ptr().cast());
        let text = s.to_string();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }
}

fn copy_ax_value_string(element: AXUIElementRef) -> Option<String> {
    let raw = copy_ax_attr(element, "AXValue")?;
    unsafe {
        let tid = CFGetTypeID(raw.as_ptr());
        if tid == CFStringGetTypeID() {
            let s = CFString::wrap_under_get_rule(raw.as_ptr().cast()).to_string();
            let trimmed = s.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if tid == CFBooleanGetTypeID() {
            let b = CFBoolean::wrap_under_get_rule(raw.as_ptr().cast());
            return Some(if b == CFBoolean::true_value() {
                "true".to_owned()
            } else {
                "false".to_owned()
            });
        }
        if tid == CFNumberGetTypeID() {
            let n = CFNumber::wrap_under_get_rule(raw.as_ptr().cast());
            if let Some(i) = n.to_i64() {
                return Some(i.to_string());
            }
            if let Some(f) = n.to_f64() {
                return Some(format!("{f:.2}"));
            }
        }
    }
    None
}

fn copy_ax_bool(element: AXUIElementRef, attr: &str) -> Option<bool> {
    let raw = copy_ax_attr(element, attr)?;
    unsafe {
        if CFGetTypeID(raw.as_ptr()) != CFBooleanGetTypeID() {
            return None;
        }
        let b = CFBoolean::wrap_under_get_rule(raw.as_ptr().cast());
        Some(b == CFBoolean::true_value())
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

const MAX_CHILDREN_PER_PARENT: usize = 256;

fn copy_ax_children(element: AXUIElementRef, attr: &str) -> Vec<OwnedCf> {
    let Some(raw) = copy_ax_attr(element, attr) else {
        return Vec::new();
    };
    unsafe {
        if CFGetTypeID(raw.as_ptr()) != CFArrayGetTypeID() {
            return Vec::new();
        }
        let array: CFArray<*const c_void> = CFArray::wrap_under_get_rule(raw.as_ptr().cast());
        let cap = (array.len().max(0) as usize).min(MAX_CHILDREN_PER_PARENT);
        let mut children = Vec::with_capacity(cap);
        for item in array.iter().take(MAX_CHILDREN_PER_PARENT) {
            let ptr: CFTypeRef = *item;
            if !ptr.is_null() {
                CFRetain(ptr);
                children.push(OwnedCf(ptr));
            }
        }
        children
    }
}

fn map_ax_role(raw_role: &str) -> &'static str {
    match raw_role {
        "AXButton" | "AXIncrementor" => "button",
        "AXTextField" => "text_field",
        "AXTextArea" => "text_area",
        "AXSearchField" => "search_field",
        "AXCheckBox" => "checkbox",
        "AXRadioButton" => "radio",
        "AXPopUpButton" | "AXComboBox" => "combobox",
        "AXLink" => "link",
        "AXMenuItem" | "AXMenuBarItem" => "menu_item",
        "AXMenuButton" => "menu_button",
        "AXTab" => "tab",
        "AXRow" => "row",
        "AXCell" => "cell",
        "AXSlider" => "slider",
        "AXSwitch" => "switch",
        "AXStaticText" => "text",
        "AXImage" => "image",
        "AXWindow" => "window",
        "AXWebArea" => "document",
        "AXGroup" | "AXScrollArea" | "AXSplitGroup" | "AXToolbar" => "group",
        _ => "element",
    }
}

pub(super) fn collect(
    req: UiTreeRequest,
    active_bounds: Option<(i32, i32, u32, u32)>,
) -> UiTreeSnapshot {
    let (_, _, screen_width, screen_height) = active_bounds.unwrap_or((0, 0, 0, 0));
    if !unsafe { AXIsProcessTrusted() } {
        return UiTreeSnapshot::unsupported(
            "macOS Accessibility permission is not granted for Remote.rs.",
            screen_width,
            screen_height,
        );
    }

    let system_wide_ptr = unsafe { AXUIElementCreateSystemWide() };
    if system_wide_ptr.is_null() {
        return UiTreeSnapshot::unsupported(
            "Failed to create macOS AXUIElement system-wide handle.",
            screen_width,
            screen_height,
        );
    }
    let system_wide = OwnedCf(system_wide_ptr);

    let Some(focused_app) = copy_ax_attr(system_wide.as_ptr(), "AXFocusedApplication") else {
        return UiTreeSnapshot {
            window_title: String::new(),
            process_name: String::new(),
            screen_width,
            screen_height,
            supported: true,
            error: None,
            nodes: Vec::new(),
        };
    };

    let process_name = copy_ax_string(focused_app.as_ptr(), "AXTitle").unwrap_or_default();
    let focused_window = copy_ax_attr(focused_app.as_ptr(), "AXFocusedWindow");
    let window_title = focused_window
        .as_ref()
        .and_then(|win| copy_ax_string(win.as_ptr(), "AXTitle"))
        .unwrap_or_default();

    let mut queue: VecDeque<(OwnedCf, u8)> = VecDeque::new();
    match req.scope {
        UiTreeScope::FocusedWindow => {
            if let Some(win) = focused_window {
                queue.push_back((win, 0));
            } else {
                queue.push_back((focused_app, 0));
            }
        }
        UiTreeScope::Screen => {
            let windows = copy_ax_children(focused_app.as_ptr(), "AXWindows");
            if windows.is_empty() {
                if let Some(win) = focused_window {
                    queue.push_back((win, 0));
                }
            } else {
                for win in windows.into_iter().take(8) {
                    queue.push_back((win, 0));
                }
            }
        }
    }

    let start = Instant::now();
    let max_nodes = usize::from(req.max_nodes);
    let max_visited = max_nodes.saturating_mul(10).max(256);
    let mut visited = 0usize;
    let mut nodes = Vec::with_capacity(max_nodes.min(256));
    let mut next_id = 1u32;

    while let Some((elem, depth)) = queue.pop_front() {
        if nodes.len() >= max_nodes
            || visited >= max_visited
            || start.elapsed() >= COLLECT_TIME_BUDGET
        {
            break;
        }
        visited += 1;

        let raw_role = copy_ax_string(elem.as_ptr(), "AXRole").unwrap_or_default();
        let role = map_ax_role(&raw_role);
        let interactive = is_interactive_role(role)
            || copy_ax_string(elem.as_ptr(), "AXSubrole")
                .as_deref()
                .is_some_and(|sub| {
                    matches!(
                        sub,
                        "AXSearchField"
                            | "AXSecureTextField"
                            | "AXCloseButton"
                            | "AXMinimizeButton"
                            | "AXFullScreenButton"
                    )
                });

        let name = copy_ax_string(elem.as_ptr(), "AXTitle")
            .or_else(|| copy_ax_string(elem.as_ptr(), "AXDescription"))
            .or_else(|| copy_ax_string(elem.as_ptr(), "AXHelp"))
            .unwrap_or_default();
        let value = copy_ax_value_string(elem.as_ptr());
        let enabled = copy_ax_bool(elem.as_ptr(), "AXEnabled").unwrap_or(true);
        let focused = copy_ax_bool(elem.as_ptr(), "AXFocused").unwrap_or(false);

        let include = if req.interactive_only {
            interactive
        } else {
            interactive || !name.is_empty() || value.is_some()
        };

        if include
            && let Some((x, y, w, h)) = copy_ax_rect(elem.as_ptr())
            && let Some(bounds) = normalize_bounds_to_monitor(x, y, w, h, active_bounds)
        {
            nodes.push(UiNode {
                id: next_id,
                role: role.to_owned(),
                name,
                value,
                bounds,
                enabled,
                focused,
                interactive,
            });
            next_id += 1;
        }

        if depth < req.max_depth && nodes.len() < max_nodes {
            for child in copy_ax_children(elem.as_ptr(), "AXChildren") {
                queue.push_back((child, depth + 1));
            }
        }
    }

    let mut snapshot = UiTreeSnapshot {
        window_title,
        process_name,
        screen_width,
        screen_height,
        supported: true,
        error: None,
        nodes,
    };
    snapshot.sanitize(req.max_nodes);
    snapshot
}
