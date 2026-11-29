//! Windows UI Automation (`IUIAutomation`) native UI tree collector.

use std::{collections::VecDeque, time::Instant};

use remoters_core::{UiNode, UiTreeRequest, UiTreeScope, UiTreeSnapshot};
use windows::Win32::{
    Foundation::{CloseHandle, S_FALSE, S_OK},
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
    UI::{
        Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
            IUIAutomationValuePattern, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID,
            UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_DataItemControlTypeId,
            UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_GroupControlTypeId,
            UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_ListItemControlTypeId,
            UIA_MenuItemControlTypeId, UIA_PaneControlTypeId, UIA_RadioButtonControlTypeId,
            UIA_SliderControlTypeId, UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId,
            UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TreeItemControlTypeId,
            UIA_ValuePatternId, UIA_WindowControlTypeId,
        },
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
};
use windows_core::PWSTR;

use super::{COLLECT_TIME_BUDGET, is_interactive_role, normalize_bounds_to_monitor};

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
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
    std::path::Path::new(&full)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&full)
        .to_owned()
}

#[allow(non_upper_case_globals)]
fn map_uia_control_type(ct: UIA_CONTROLTYPE_ID) -> &'static str {
    match ct {
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => "button",
        UIA_EditControlTypeId => "text_field",
        UIA_CheckBoxControlTypeId => "checkbox",
        UIA_RadioButtonControlTypeId => "radio",
        UIA_ComboBoxControlTypeId => "combobox",
        UIA_HyperlinkControlTypeId => "link",
        UIA_MenuItemControlTypeId => "menu_item",
        UIA_TabItemControlTypeId => "tab",
        UIA_ListItemControlTypeId | UIA_DataItemControlTypeId => "list_item",
        UIA_TreeItemControlTypeId => "tree_item",
        UIA_SliderControlTypeId => "slider",
        UIA_SpinnerControlTypeId => "spin_button",
        UIA_TextControlTypeId => "text",
        UIA_ImageControlTypeId => "image",
        UIA_DocumentControlTypeId => "document",
        UIA_WindowControlTypeId => "window",
        UIA_GroupControlTypeId | UIA_PaneControlTypeId => "group",
        _ => "element",
    }
}

fn extract_value(elem: &IUIAutomationElement) -> Option<String> {
    let pattern: IUIAutomationValuePattern =
        unsafe { elem.GetCurrentPatternAs(UIA_ValuePatternId) }.ok()?;
    let bstr = unsafe { pattern.CurrentValue() }.ok()?;
    let text = bstr.to_string();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) fn collect(
    req: UiTreeRequest,
    active_bounds: Option<(i32, i32, u32, u32)>,
) -> UiTreeSnapshot {
    let (_, _, screen_width, screen_height) = active_bounds.unwrap_or((0, 0, 0, 0));
    let _com = ComGuard::init();

    let automation: IUIAutomation =
        match unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) } {
            Ok(uia) => uia,
            Err(err) => {
                return UiTreeSnapshot::unsupported(
                    format!("Windows UI Automation unavailable: {err}"),
                    screen_width,
                    screen_height,
                );
            }
        };

    let walker: IUIAutomationTreeWalker = match unsafe { automation.ControlViewWalker() } {
        Ok(w) => w,
        Err(err) => {
            return UiTreeSnapshot::unsupported(
                format!("Windows UIA ControlViewWalker failed: {err}"),
                screen_width,
                screen_height,
            );
        }
    };

    let fg_hwnd = unsafe { GetForegroundWindow() };
    let mut fg_pid = 0u32;
    if !fg_hwnd.0.is_null() {
        unsafe {
            let _ = GetWindowThreadProcessId(fg_hwnd, Some(&mut fg_pid));
        }
    }
    let process_name = process_name_for_pid(fg_pid);

    let root = match req.scope {
        UiTreeScope::FocusedWindow => {
            let from_hwnd = if !fg_hwnd.0.is_null() {
                unsafe { automation.ElementFromHandle(fg_hwnd) }.ok()
            } else {
                None
            };
            match from_hwnd.or_else(|| unsafe { automation.GetFocusedElement() }.ok()) {
                Some(el) => el,
                None => {
                    return UiTreeSnapshot {
                        window_title: String::new(),
                        process_name,
                        screen_width,
                        screen_height,
                        supported: true,
                        error: None,
                        nodes: Vec::new(),
                    };
                }
            }
        }
        UiTreeScope::Screen => match unsafe { automation.GetRootElement() } {
            Ok(el) => el,
            Err(err) => {
                return UiTreeSnapshot::unsupported(
                    format!("Windows UIA GetRootElement failed: {err}"),
                    screen_width,
                    screen_height,
                );
            }
        },
    };

    let window_title = unsafe { root.CurrentName() }
        .map(|s| s.to_string())
        .unwrap_or_default();

    let start = Instant::now();
    let max_nodes = usize::from(req.max_nodes);
    let max_visited = max_nodes.saturating_mul(10).max(256);
    let mut visited = 0usize;
    let mut nodes = Vec::with_capacity(max_nodes.min(256));
    let mut next_id = 1u32;
    let mut queue: VecDeque<(IUIAutomationElement, u8)> = VecDeque::new();
    queue.push_back((root, 0));

    while let Some((elem, depth)) = queue.pop_front() {
        if nodes.len() >= max_nodes
            || visited >= max_visited
            || start.elapsed() >= COLLECT_TIME_BUDGET
        {
            break;
        }
        visited += 1;

        let control_type = unsafe { elem.CurrentControlType() }.unwrap_or(UIA_CONTROLTYPE_ID(0));
        let role = map_uia_control_type(control_type);
        let interactive = is_interactive_role(role);
        let name = unsafe { elem.CurrentName() }
            .map(|s| s.to_string().trim().to_owned())
            .unwrap_or_default();
        let enabled = unsafe { elem.CurrentIsEnabled() }
            .map(|b| b.as_bool())
            .unwrap_or(true);
        let focused = unsafe { elem.CurrentHasKeyboardFocus() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let value = if matches!(role, "text_field" | "combobox" | "slider" | "spin_button") {
            extract_value(&elem)
        } else {
            None
        };

        let include = if req.interactive_only {
            interactive
        } else {
            interactive || !name.is_empty() || value.is_some()
        };

        if include && let Ok(rect) = unsafe { elem.CurrentBoundingRectangle() } {
            let w = (rect.right - rect.left) as f32;
            let h = (rect.bottom - rect.top) as f32;
            if let Some(bounds) =
                normalize_bounds_to_monitor(rect.left as f32, rect.top as f32, w, h, active_bounds)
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
        }

        if depth < req.max_depth && nodes.len() < max_nodes {
            let mut child = unsafe { walker.GetFirstChildElement(&elem) }.ok();
            let mut siblings = 0usize;
            while let Some(current) = child {
                if siblings >= 256 || start.elapsed() >= COLLECT_TIME_BUDGET {
                    break;
                }
                siblings += 1;
                let next = unsafe { walker.GetNextSiblingElement(&current) }.ok();
                queue.push_back((current, depth + 1));
                child = next;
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
