//! Cross-platform native accessibility / UI tree providers for host-side `AUX_UI_TREE` queries.

use std::sync::Arc;

use remoters_core::{UiRect, UiTreeHandler, UiTreeRequest, UiTreeSnapshot};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// Hard wall-clock budget for a single native accessibility tree traversal so complex
/// browser or Electron DOMs never stall the host.
#[allow(dead_code)]
pub(super) const COLLECT_TIME_BUDGET: std::time::Duration = std::time::Duration::from_millis(1200);

/// Creates a host-side [`UiTreeHandler`] that runs native accessibility collection on a
/// bounded blocking thread pool so it never blocks video capture, encoding, or input loops.
pub fn host_ui_tree_handler(
    monitor_bounds: Arc<dyn Fn() -> Option<(i32, i32, u32, u32)> + Send + Sync>,
) -> UiTreeHandler {
    Arc::new(move |req: UiTreeRequest| {
        let bounds_fn = Arc::clone(&monitor_bounds);
        Box::pin(async move {
            let active_bounds = bounds_fn();
            let req = req.clamped();
            tokio::task::spawn_blocking(move || collect_ui_tree(req, active_bounds))
                .await
                .map_err(|err| anyhow::anyhow!("UI tree collector task failed: {err}"))
        })
    })
}

/// Synchronously collects a bounded accessibility tree snapshot on the current platform.
pub fn collect_ui_tree(
    req: UiTreeRequest,
    active_bounds: Option<(i32, i32, u32, u32)>,
) -> UiTreeSnapshot {
    let req = req.clamped();
    #[cfg(target_os = "macos")]
    {
        macos::collect(req, active_bounds)
    }
    #[cfg(target_os = "windows")]
    {
        windows::collect(req, active_bounds)
    }
    #[cfg(target_os = "linux")]
    {
        linux::collect(req, active_bounds)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let (_, _, w, h) = active_bounds.unwrap_or((0, 0, 0, 0));
        UiTreeSnapshot::unsupported("UI tree inspection is unsupported on this OS.", w, h)
    }
}

/// Returns `true` for canonical accessibility roles that represent clickable/editable controls.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
pub fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "text_field"
            | "text_area"
            | "search_field"
            | "checkbox"
            | "radio"
            | "combobox"
            | "dropdown"
            | "link"
            | "menu_item"
            | "menu_button"
            | "tab"
            | "list_item"
            | "tree_item"
            | "slider"
            | "switch"
            | "spin_button"
            | "toolbar_button"
            | "cell"
            | "row"
    )
}

/// Converts a desktop-space bounding rectangle into coordinates local to the active captured
/// monitor (returning `None` if the element is invalid or lies completely outside the monitor).
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", test)),
    allow(dead_code)
)]
pub fn normalize_bounds_to_monitor(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    active_bounds: Option<(i32, i32, u32, u32)>,
) -> Option<UiRect> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width < 1.0 || height < 1.0 {
        return None;
    }
    let Some((origin_x, origin_y, mon_w, mon_h)) = active_bounds else {
        return Some(UiRect {
            x,
            y,
            width,
            height,
        });
    };
    if mon_w == 0 || mon_h == 0 {
        return Some(UiRect {
            x,
            y,
            width,
            height,
        });
    }
    let lx = x - origin_x as f32;
    let ly = y - origin_y as f32;
    let max_w = mon_w as f32;
    let max_h = mon_h as f32;
    let x0 = lx.clamp(0.0, max_w);
    let y0 = ly.clamp(0.0, max_h);
    let x1 = (lx + width).clamp(0.0, max_w);
    let y1 = (ly + height).clamp(0.0, max_h);
    let clipped_w = x1 - x0;
    let clipped_h = y1 - y0;
    if clipped_w < 1.0 || clipped_h < 1.0 {
        return None;
    }
    Some(UiRect {
        x: x0,
        y: y0,
        width: clipped_w,
        height: clipped_h,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_role_classification_and_monitor_bounds_clipping() {
        assert!(is_interactive_role("button"));
        assert!(is_interactive_role("text_field"));
        assert!(is_interactive_role("menu_item"));
        assert!(!is_interactive_role("group"));
        assert!(!is_interactive_role("window"));
        assert!(!is_interactive_role("text"));

        // Secondary monitor offset at (1920, 0) with size 1920x1080.
        let bounds = Some((1920, 0, 1920, 1080));
        let local = normalize_bounds_to_monitor(2020.0, 100.0, 80.0, 30.0, bounds)
            .expect("inside secondary monitor");
        assert_eq!(
            local,
            UiRect {
                x: 100.0,
                y: 100.0,
                width: 80.0,
                height: 30.0,
            }
        );

        // Element completely on primary monitor is filtered out when capturing secondary.
        assert!(normalize_bounds_to_monitor(100.0, 100.0, 80.0, 30.0, bounds).is_none());

        // Partially overlapping element is clipped to monitor bounds.
        let clipped = normalize_bounds_to_monitor(1900.0, 1060.0, 60.0, 50.0, bounds)
            .expect("partially visible");
        assert_eq!(
            clipped,
            UiRect {
                x: 0.0,
                y: 1060.0,
                width: 40.0,
                height: 20.0,
            }
        );

        // Zero-sized or NaN rects rejected.
        assert!(normalize_bounds_to_monitor(0.0, 0.0, 0.0, 10.0, bounds).is_none());
        assert!(normalize_bounds_to_monitor(f32::NAN, 0.0, 10.0, 10.0, bounds).is_none());
    }
}
