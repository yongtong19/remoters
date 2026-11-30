//! Native borderless Coherence Mode projected GPUI window (`CoherenceWindowView`)
//! plus the main-window Coherence Workspace, compact floating Coherence Bar, and
//! Remote App Launcher popover.

use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Instant,
};

use gpui::{
    AnyElement, Bounds, Context, CursorStyle, FocusHandle, FontWeight, MouseButton, Pixels,
    ResizeEdge, ScrollDelta, WeakEntity, Window, canvas, div, point, prelude::*, px, rgb, rgba,
    size,
};
use gpui_component::{Icon, IconName};
use remoters_core::{
    Button, CoherenceWindowDescriptor, CoherenceWindowRect, CoherenceWindowState, Input, Point,
};

use crate::{
    Desktop, SessionTab, Viewer,
    coherence::{
        COHERENCE_WINDOW_CHROME_H, CoherenceClientState, CoherenceSharedViewState,
        LOCAL_DRAG_SUPPRESS_WINDOW, MOVE_RESIZE_THROTTLE, compute_surface_crop_placement,
        map_window_local_to_host_normalized,
    },
    i18n,
};

use super::theme::{Palette, SESSION_ACCENT, SessionHudPalette, refresh_icon};

/// Independent native borderless GPUI window projecting a single remote top-level
/// application window or child/popup/context-menu/dialog from the shared session video frame.
pub(crate) struct CoherenceWindowView {
    tab_id: u64,
    window_id: u64,
    desktop: WeakEntity<Desktop>,
    shared: Arc<Mutex<CoherenceSharedViewState>>,
    focus_handle: FocusHandle,
    canvas_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    last_local_size: Option<(u32, u32)>,
    last_resize_sent_at: Option<Instant>,
}

impl CoherenceWindowView {
    pub(crate) fn new(
        tab_id: u64,
        window_id: u64,
        desktop: WeakEntity<Desktop>,
        shared: Arc<Mutex<CoherenceSharedViewState>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            tab_id,
            window_id,
            desktop,
            shared,
            focus_handle: cx.focus_handle(),
            canvas_bounds: Rc::new(Cell::new(None)),
            last_local_size: None,
            last_resize_sent_at: None,
        }
    }

    fn current_descriptor(&self) -> Option<(CoherenceWindowDescriptor, u32, u32, bool)> {
        let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let desc = guard.windows.get(&self.window_id)?.clone();
        Some((
            desc,
            guard.screen_width,
            guard.screen_height,
            guard.can_control,
        ))
    }

    fn host_point_for_local(&self, pos: gpui::Point<Pixels>, clamp: bool) -> Option<(f32, f32)> {
        let area = self.canvas_bounds.get()?;
        let (desc, screen_w, screen_h, _) = self.current_descriptor()?;
        let local_x = f32::from(pos.x - area.origin.x);
        let local_y = f32::from(pos.y - area.origin.y);
        map_window_local_to_host_normalized(
            desc.bounds,
            screen_w,
            screen_h,
            local_x,
            local_y,
            f32::from(area.size.width),
            f32::from(area.size.height),
            clamp,
        )
    }

    fn sync_local_bounds_to_host(&mut self, window: &Window, cx: &mut Context<Self>) {
        let wb = window.bounds();
        let local_x = f32::from(wb.origin.x);
        let local_y = f32::from(wb.origin.y);
        let current_w = (f32::from(wb.size.width).round() as i32).max(120) as u32;
        let current_h = (f32::from(wb.size.height).round() as i32)
            .saturating_sub(COHERENCE_WINDOW_CHROME_H as i32)
            .max(80) as u32;

        let (desc, can_control, scale) = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .local_origins
                .insert(self.window_id, (local_x, local_y));
            let Some(desc) = guard.windows.get(&self.window_id).cloned() else {
                return;
            };
            let scale = guard
                .projection_scales
                .get(&self.window_id)
                .copied()
                .unwrap_or(1.0)
                .max(0.25);
            (desc, guard.can_control, scale)
        };
        if !can_control || desc.is_popup {
            return;
        }
        let Some((prev_w, prev_h)) = self.last_local_size else {
            self.last_local_size = Some((current_w, current_h));
            return;
        };
        if prev_w.abs_diff(current_w) <= 1 && prev_h.abs_diff(current_h) <= 1 {
            return;
        }
        let now = Instant::now();
        if self
            .last_resize_sent_at
            .is_some_and(|t| now.saturating_duration_since(t) < MOVE_RESIZE_THROTTLE)
        {
            return;
        }
        self.last_local_size = Some((current_w, current_h));
        self.last_resize_sent_at = Some(now);
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .suppress_host_bounds_until
                .insert(self.window_id, now + LOCAL_DRAG_SUPPRESS_WINDOW);
        }
        // Decouple local window position from host window coordinates: pure dragging moves only the
        // local GPUI window without mutating host bounds or distorting video crop geometry. Only local
        // resizes are synced back to the host while preserving host `(x, y)`.
        let target_host_rect = CoherenceWindowRect {
            x: desc.bounds.x,
            y: desc.bounds.y,
            width: ((current_w as f32 / scale).round() as u32).max(120),
            height: ((current_h as f32 / scale).round() as u32).max(80),
        };
        let tab_id = self.tab_id;
        let window_id = self.window_id;
        let _ = self.desktop.update(cx, |desktop, _| {
            desktop.coherence_move_resize_window(tab_id, window_id, target_host_rect);
        });
    }

    fn ensure_remote_focus(&self, cx: &mut Context<Self>) {
        let needs_focus = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.can_control || guard.focused_window_id == Some(self.window_id) {
                false
            } else {
                guard.focused_window_id = Some(self.window_id);
                true
            }
        };
        if needs_focus {
            let tab_id = self.tab_id;
            let window_id = self.window_id;
            let _ = self.desktop.update(cx, |desktop, _| {
                desktop.coherence_focus_window(tab_id, window_id);
            });
        }
    }
}

impl Render for CoherenceWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_local_bounds_to_host(window, cx);
        let p = super::theme::palette(window);

        let (
            desc,
            screen_w,
            screen_h,
            atlas_dims,
            can_control,
            host_os,
            session_title,
            frame_surface,
        ) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let Some(desc) = guard.windows.get(&self.window_id).cloned() else {
                return div().size_full().into_any_element();
            };
            let frame_surface = guard
                .frame
                .as_ref()
                .map(|f| (f.surface.clone(), f.width, f.height));
            (
                desc,
                guard.screen_width,
                guard.screen_height,
                guard.atlas_width.zip(guard.atlas_height),
                guard.can_control,
                guard.host_os,
                guard.session_title.clone(),
                frame_surface,
            )
        };

        let is_popup = desc.is_popup;
        let is_focused = desc.is_focused;
        let (crop_rect, crop_space_w, crop_space_h) = match (atlas_dims, desc.atlas_rect) {
            (Some((aw, ah)), Some(ar)) if aw > 0 && ah > 0 && ar.width > 0 && ar.height > 0 => {
                (ar, aw, ah)
            }
            _ => (desc.bounds, screen_w, screen_h),
        };
        let capture_bounds = self.canvas_bounds.clone();
        let tab_id = self.tab_id;
        let window_id = self.window_id;

        let video_canvas = div()
            .id(("coherence-canvas", window_id))
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x0E1117))
            .track_focus(&self.focus_handle)
            .key_context(crate::app::REMOTE_SCREEN_KEY_CONTEXT)
            .drag_over::<gpui::ExternalPaths>(|style, _, _, _| {
                style.border_2().border_color(rgb(SESSION_ACCENT))
            })
            .on_drop(
                cx.listener(move |view, paths: &gpui::ExternalPaths, window, cx| {
                    if !can_control {
                        return;
                    }
                    let drop_point = view.host_point_for_local(window.mouse_position(), true);
                    view.ensure_remote_focus(cx);
                    let _ = view.desktop.update(cx, |desktop, cx| {
                        desktop.coherence_drop_files(tab_id, window_id, paths, drop_point, cx);
                    });
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| capture_bounds.set(Some(bounds)),
                    move |bounds, _, window, _| {
                        let Some((surface, frame_w, frame_h)) = frame_surface else {
                            return;
                        };
                        let Some(placement) = compute_surface_crop_placement(
                            crop_rect,
                            crop_space_w,
                            crop_space_h,
                            frame_w,
                            frame_h,
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        ) else {
                            return;
                        };
                        let draw_bounds = Bounds::new(
                            bounds.origin + point(px(placement.offset_x), px(placement.offset_y)),
                            size(px(placement.draw_w), px(placement.draw_h)),
                        );
                        #[cfg(target_os = "windows")]
                        window.paint_surface(draw_bounds, surface);
                        #[cfg(target_os = "macos")]
                        {
                            use core_foundation::base::TCFType;
                            // SAFETY: Retained IOSurface-backed CVPixelBuffer shared across GPUI windows.
                            let buffer = unsafe {
                                core_video::pixel_buffer::CVPixelBuffer::wrap_under_get_rule(
                                    surface.as_ptr().cast(),
                                )
                            };
                            window.paint_surface(draw_bounds, buffer);
                        }
                        #[cfg(target_os = "linux")]
                        {
                            match surface {
                                crate::platform::linux_video_layer::LinuxVideoSurface::Gpu(
                                    gpu_surface,
                                ) => {
                                    window.paint_surface(draw_bounds, gpu_surface);
                                }
                                crate::platform::linux_video_layer::LinuxVideoSurface::Software(
                                    image,
                                ) => {
                                    let _ = window.paint_image(
                                        draw_bounds,
                                        gpui::Corners::default(),
                                        image,
                                        0,
                                        false,
                                    );
                                }
                            }
                        }
                    },
                )
                .size_full(),
            )
            .on_mouse_move(
                cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                    if !can_control {
                        return;
                    }
                    if let Some((nx, ny)) = view.host_point_for_local(event.position, false) {
                        let pt = Point {
                            x: (nx * 65535.0).round() as u16,
                            y: (ny * 65535.0).round() as u16,
                        };
                        let _ = view.desktop.update(cx, |desktop, _| {
                            desktop.coherence_send_input(tab_id, Input::Move(pt));
                        });
                    }
                }),
            )
            .on_scroll_wheel(
                cx.listener(move |view, event: &gpui::ScrollWheelEvent, _, cx| {
                    if !can_control {
                        return;
                    }
                    view.ensure_remote_focus(cx);
                    if let Some((nx, ny)) = view.host_point_for_local(event.position, false) {
                        let pt = Point {
                            x: (nx * 65535.0).round() as u16,
                            y: (ny * 65535.0).round() as u16,
                        };
                        let units = match event.delta {
                            ScrollDelta::Pixels(delta) => delta.map(|v| f32::from(v) * 4.0),
                            ScrollDelta::Lines(delta) => delta.map(|v| v * 120.0),
                        };
                        let _ = view.desktop.update(cx, |desktop, _| {
                            desktop.coherence_send_input(
                                tab_id,
                                Input::Scroll {
                                    at: pt,
                                    vertical: crate::app::scroll_units(units.y),
                                    horizontal: crate::app::scroll_units(-units.x),
                                },
                            );
                        });
                    }
                }),
            )
            .on_key_down(
                cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                    if crate::app::is_coherence_hotkey(&event.keystroke) {
                        let _ = view.desktop.update(cx, |desktop, cx| {
                            desktop.exit_coherence_mode_for_tab(tab_id, cx);
                        });
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    if !can_control {
                        return;
                    }
                    view.ensure_remote_focus(cx);
                    let _ = view.desktop.update(cx, |desktop, _| {
                        desktop.coherence_forward_key(tab_id, &event.keystroke, true, host_os);
                    });
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_key_up(
                cx.listener(move |view, event: &gpui::KeyUpEvent, window, cx| {
                    if !can_control {
                        return;
                    }
                    let _ = view.desktop.update(cx, |desktop, _| {
                        desktop.coherence_forward_key(tab_id, &event.keystroke, false, host_os);
                    });
                    window.prevent_default();
                    cx.stop_propagation();
                }),
            )
            .on_modifiers_changed(cx.listener(
                move |view, event: &gpui::ModifiersChangedEvent, _, cx| {
                    if !can_control {
                        return;
                    }
                    let _ = view.desktop.update(cx, |desktop, _| {
                        desktop.coherence_forward_modifiers(tab_id, event.modifiers, host_os);
                    });
                },
            ));

        let mut video_canvas = video_canvas;
        for (local, remote) in [
            (MouseButton::Left, Button::Left),
            (MouseButton::Right, Button::Right),
            (MouseButton::Middle, Button::Middle),
        ] {
            video_canvas = video_canvas
                .on_mouse_down(
                    local,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        if !can_control {
                            return;
                        }
                        window.focus(&view.focus_handle);
                        view.ensure_remote_focus(cx);
                        if let Some((nx, ny)) = view.host_point_for_local(event.position, false) {
                            let pt = Point {
                                x: (nx * 65535.0).round() as u16,
                                y: (ny * 65535.0).round() as u16,
                            };
                            let _ = view.desktop.update(cx, |desktop, _| {
                                desktop.coherence_forward_mouse_button(
                                    tab_id,
                                    remote,
                                    true,
                                    pt,
                                    event.modifiers,
                                    host_os,
                                );
                            });
                        }
                    }),
                )
                .on_mouse_up(
                    local,
                    cx.listener(move |view, event: &gpui::MouseUpEvent, _, cx| {
                        if !can_control {
                            return;
                        }
                        if let Some((nx, ny)) = view.host_point_for_local(event.position, true) {
                            let pt = Point {
                                x: (nx * 65535.0).round() as u16,
                                y: (ny * 65535.0).round() as u16,
                            };
                            let _ = view.desktop.update(cx, |desktop, _| {
                                desktop.coherence_forward_mouse_button(
                                    tab_id,
                                    remote,
                                    false,
                                    pt,
                                    event.modifiers,
                                    host_os,
                                );
                            });
                        }
                    }),
                );
        }

        if is_popup {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .border_1()
                .border_color(rgba(0x3B82F644))
                .shadow_lg()
                .child(video_canvas)
                .into_any_element();
        }

        let header_bg = if is_focused { p.surface } else { p.sidebar };
        let title_text = if desc.title.is_empty() {
            desc.app_name.clone()
        } else {
            desc.title.clone()
        };
        let is_maximized = desc.state == CoherenceWindowState::Maximized;
        let header = div()
            .h(px(COHERENCE_WINDOW_CHROME_H as f32))
            .w_full()
            .px(px(10.))
            .bg(rgb(header_bg))
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| {
                    view.ensure_remote_focus(cx);
                    window.start_window_move();
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .flex_1()
                    .child(div().size(px(7.)).rounded_full().bg(rgb(if is_focused {
                        p.online
                    } else {
                        p.subtle
                    })))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.ink))
                            .truncate()
                            .child(title_text),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(p.subtle))
                            .truncate()
                            .child(format!("· {session_title}")),
                    ),
            )
            .when(can_control, |hdr| {
                hdr.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            div()
                                .id(("coherence-win-min", window_id))
                                .size(px(20.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(p.surface_hover)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let _ = view.desktop.update(cx, |desktop, _| {
                                        desktop.coherence_set_window_state(
                                            tab_id,
                                            window_id,
                                            CoherenceWindowState::Minimized,
                                        );
                                    });
                                }))
                                .child(
                                    Icon::new(IconName::Minus)
                                        .size(px(11.))
                                        .text_color(rgb(p.muted)),
                                ),
                        )
                        .child(
                            div()
                                .id(("coherence-win-max", window_id))
                                .size(px(20.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(p.surface_hover)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let next_state = if is_maximized {
                                        CoherenceWindowState::Normal
                                    } else {
                                        CoherenceWindowState::Maximized
                                    };
                                    let _ = view.desktop.update(cx, |desktop, _| {
                                        desktop.coherence_set_window_state(
                                            tab_id, window_id, next_state,
                                        );
                                    });
                                }))
                                .child(
                                    Icon::new(IconName::Maximize)
                                        .size(px(10.))
                                        .text_color(rgb(p.muted)),
                                ),
                        )
                        .child(
                            div()
                                .id(("coherence-win-close", window_id))
                                .size(px(20.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(p.danger)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let _ = view.desktop.update(cx, |desktop, _| {
                                        desktop.coherence_close_window(tab_id, window_id);
                                    });
                                }))
                                .child(
                                    Icon::new(IconName::Close)
                                        .size(px(11.))
                                        .text_color(rgb(p.muted)),
                                ),
                        ),
                )
            });

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .overflow_hidden()
            .border_1()
            .border_color(if is_focused {
                rgb(SESSION_ACCENT)
            } else {
                rgb(p.border)
            })
            .shadow_lg()
            .child(header)
            .child(video_canvas)
            .when(can_control, |root| {
                root.child(
                    div()
                        .id(("coherence-resize-grip", window_id))
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .size(px(14.))
                        .cursor(CursorStyle::ResizeUpLeftDownRight)
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            cx.stop_propagation();
                            window.start_window_resize(ResizeEdge::BottomRight);
                        }),
                )
            })
            .into_any_element()
    }
}

// ============================================================================
// Main-Window Coherence Workspace, Floating Bar & Remote App Launcher Popover
// ============================================================================

impl Desktop {
    pub(super) fn coherence_workspace(
        &self,
        tab: &SessionTab,
        viewer: &Viewer,
        coherence: &CoherenceClientState,
        hud: SessionHudPalette,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = i18n::tr();
        let tab_id = tab.id;
        let visible_count = coherence.visible_window_count();
        let shortcut = if cfg!(target_os = "macos") {
            "⌘⇧C"
        } else {
            "Ctrl+Alt+C"
        };
        let top_windows = coherence.top_level_windows();

        let top_banner = div()
            .w_full()
            .pl(px(20.))
            .pr(px(108.))
            .py(px(12.))
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(3.))
                            .rounded_full()
                            .bg(rgba(0x10B9811F))
                            .border_1()
                            .border_color(rgba(0x10B98144))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().size(px(6.)).rounded_full().bg(rgb(p.online)))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.online))
                                    .child(t.coherence_mode),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.ink))
                            .child(tab.title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.subtle))
                            .child(i18n::fmt_coherence_windows_active(visible_count)),
                    ),
            )
            .child(
                div()
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .bg(rgb(p.surface))
                    .border_1()
                    .border_color(rgb(p.border))
                    .text_size(px(11.))
                    .font_family("monospace")
                    .text_color(rgb(p.muted))
                    .child(shortcut),
            );

        let stage = if coherence.fixture_mode {
            coherence_fixture_multi_window_stage(coherence, p)
        } else {
            coherence_live_window_cards(tab_id, &top_windows, viewer.can_control, p, cx)
        };

        let launcher_popover = coherence
            .launcher_open
            .then(|| coherence_app_launcher_popover(tab_id, coherence, viewer.can_control, p, cx));

        let floating_bar = coherence_floating_bar(
            tab_id,
            &tab.title,
            coherence,
            &top_windows,
            viewer.can_control,
            hud,
            p,
            cx,
        );

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.canvas))
            .text_color(rgb(p.ink))
            .child(top_banner)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .child(stage),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(16.))
                    .left_0()
                    .right_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .children(launcher_popover)
                    .child(floating_bar),
            )
            .into_any_element()
    }
}

fn coherence_live_window_cards(
    tab_id: u64,
    windows: &[&CoherenceWindowDescriptor],
    can_control: bool,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> AnyElement {
    let t = i18n::tr();
    if windows.is_empty() {
        return div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .px(px(32.))
            .child(
                Icon::new(IconName::LayoutDashboard)
                    .size(px(28.))
                    .text_color(rgb(p.subtle)),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.ink))
                    .child(t.coherence_no_windows),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_xs()
                    .text_center()
                    .text_color(rgb(p.muted))
                    .child(t.coherence_no_windows_hint),
            )
            .into_any_element();
    }

    let mut list = div().w_full().max_w(px(760.)).flex().flex_col().gap(px(8.));

    for win in windows {
        let wid = win.window_id;
        let is_min = win.state == CoherenceWindowState::Minimized;
        let title = if win.title.is_empty() {
            win.app_name.clone()
        } else {
            win.title.clone()
        };
        let meta = format!(
            "{} · {} × {}",
            win.app_name, win.bounds.width, win.bounds.height
        );
        list = list.child(
            div()
                .id(("coherence-card", wid))
                .px(px(14.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(rgb(p.surface))
                .border_1()
                .border_color(if win.is_focused {
                    rgb(SESSION_ACCENT)
                } else {
                    rgb(p.border)
                })
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .min_w_0()
                        .flex_1()
                        .child(div().size(px(8.)).rounded_full().bg(rgb(if win.is_focused {
                            p.online
                        } else if is_min {
                            p.subtle
                        } else {
                            p.muted
                        })))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(p.ink))
                                        .truncate()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(p.subtle))
                                        .truncate()
                                        .child(meta),
                                ),
                        ),
                )
                .when(can_control, |row| {
                    row.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(("coherence-card-focus", wid))
                                    .cursor_pointer()
                                    .px(px(9.))
                                    .py(px(4.))
                                    .rounded(px(6.))
                                    .bg(rgb(p.surface_hover))
                                    .hover(|s| s.bg(rgb(p.surface_active)))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.ink))
                                    .on_click(cx.listener(move |desktop, _, _, _| {
                                        if is_min {
                                            desktop.coherence_set_window_state(
                                                tab_id,
                                                wid,
                                                CoherenceWindowState::Normal,
                                            );
                                        }
                                        desktop.coherence_focus_window(tab_id, wid);
                                    }))
                                    .child(if is_min {
                                        t.coherence_restore
                                    } else {
                                        t.coherence_focus
                                    }),
                            )
                            .child(
                                div()
                                    .id(("coherence-card-close", wid))
                                    .cursor_pointer()
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .hover(|s| s.bg(rgb(p.danger_light)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(move |desktop, _, _, _| {
                                        desktop.coherence_close_window(tab_id, wid);
                                    }))
                                    .child(
                                        Icon::new(IconName::Close)
                                            .size(px(12.))
                                            .text_color(rgb(p.muted)),
                                    ),
                            ),
                    )
                }),
        );
    }

    div()
        .id("coherence-live-cards")
        .size_full()
        .overflow_y_scroll()
        .p(px(24.))
        .pb(px(96.))
        .flex()
        .flex_col()
        .items_center()
        .child(list)
        .into_any_element()
}

fn coherence_fixture_multi_window_stage(
    coherence: &CoherenceClientState,
    p: Palette,
) -> AnyElement {
    let dark = p.canvas == Palette::DARK.canvas;
    let backdrop_bg = if dark { 0x0C1018 } else { 0xEFF2F7 };
    let editor_bg = if dark { 0x151B27 } else { 0xFFFFFF };
    let editor_sidebar = if dark { 0x111621 } else { 0xF5F7FA };
    let term_bg = if dark { 0x10141C } else { 0x181C24 };
    let popup_bg = if dark { 0x1E2535 } else { 0xFFFFFF };
    let popup_hover = if dark { 0x293347 } else { 0xEEF4FF };

    let editor_win = coherence.windows.iter().find(|w| w.window_id == 1001);
    let popup_win = coherence.windows.iter().find(|w| w.window_id == 1002);
    let term_win = coherence.windows.iter().find(|w| w.window_id == 1003);

    div()
        .size_full()
        .relative()
        .bg(rgb(backdrop_bg))
        .p(px(20.))
        // Subtle local desktop backdrop hint so projected remote windows read clearly as fused native windows.
        .child(
            div()
                .absolute()
                .top(px(12.))
                .right(px(20.))
                .px(px(10.))
                .py(px(4.))
                .rounded_full()
                .bg(rgb(p.surface))
                .border_1()
                .border_color(rgb(p.border))
                .text_size(px(11.))
                .font_family("monospace")
                .text_color(rgb(p.subtle))
                .child("198.51.100.14:47821 · Multi-Window Projection"),
        )
        // Projected Remote Window #1: Visual Studio Code (focused)
        .when_some(editor_win, |stage, win| {
            stage.child(
                div()
                    .absolute()
                    .left(px(30.))
                    .top(px(26.))
                    .w(px(560.))
                    .h(px(350.))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .bg(rgb(editor_bg))
                    .border_1()
                    .border_color(rgb(SESSION_ACCENT))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(28.))
                            .px(px(10.))
                            .bg(rgb(p.surface))
                            .border_b_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().size(px(7.)).rounded_full().bg(rgb(p.online)))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.ink))
                                            .child(win.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(5.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(rgba(0x3B82F622))
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(SESSION_ACCENT))
                                            .child("Remote"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Icon::new(IconName::Minus)
                                            .size(px(10.))
                                            .text_color(rgb(p.muted)),
                                    )
                                    .child(
                                        Icon::new(IconName::Maximize)
                                            .size(px(9.))
                                            .text_color(rgb(p.muted)),
                                    )
                                    .child(
                                        Icon::new(IconName::Close)
                                            .size(px(10.))
                                            .text_color(rgb(p.muted)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .child(
                                div()
                                    .w(px(136.))
                                    .bg(rgb(editor_sidebar))
                                    .border_r_1()
                                    .border_color(rgb(p.border))
                                    .p(px(10.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.subtle))
                                            .child("EXPLORER"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.ink))
                                            .child("coherence.rs"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.muted))
                                            .child("aux_stream.rs"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(p.muted))
                                            .child("windows.rs"),
                                    )
                                    .child(
                                        div().text_xs().text_color(rgb(p.muted)).child("macos.rs"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .p(px(14.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .font_family("monospace")
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(rgb(SESSION_ACCENT))
                                            .child("pub enum CoherenceHostEvent {"),
                                    )
                                    .child(
                                        div()
                                            .pl(px(14.))
                                            .text_color(rgb(p.ink))
                                            .child("Snapshot { generation, windows },"),
                                    )
                                    .child(
                                        div()
                                            .pl(px(14.))
                                            .text_color(rgb(p.ink))
                                            .child("AppsList { apps },"),
                                    )
                                    .child(
                                        div()
                                            .pl(px(14.))
                                            .text_color(rgb(p.ink))
                                            .child("ModeChanged { enabled },"),
                                    )
                                    .child(div().text_color(rgb(SESSION_ACCENT)).child("}"))
                                    .child(
                                        div()
                                            .pt(px(8.))
                                            .text_size(px(11.))
                                            .text_color(rgb(p.subtle))
                                            .child(
                                                "// Zero-copy GPU crop from shared session frame",
                                            ),
                                    ),
                            ),
                    ),
            )
        })
        // Projected Remote Window #2: Windows Terminal (interleaved z-order)
        .when_some(term_win, |stage, win| {
            stage.child(
                div()
                    .absolute()
                    .right(px(34.))
                    .top(px(58.))
                    .w(px(430.))
                    .h(px(236.))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .bg(rgb(term_bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(28.))
                            .px(px(10.))
                            .bg(rgb(p.sidebar))
                            .border_b_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().size(px(7.)).rounded_full().bg(rgb(p.subtle)))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(p.ink))
                                            .child(win.title.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Icon::new(IconName::Minus)
                                            .size(px(10.))
                                            .text_color(rgb(p.muted)),
                                    )
                                    .child(
                                        Icon::new(IconName::Close)
                                            .size(px(10.))
                                            .text_color(rgb(p.muted)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .p(px(14.))
                            .font_family("monospace")
                            .text_xs()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_color(rgb(0x93C5FD))
                                    .child("PS C:\\dev\\remoters> cargo test -p remoters-core"),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0x34D399))
                                    .child("test coherence::tests::roundtrip ... ok"),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0x34D399))
                                    .child("test quic_aux_coherence_roundtrip ... ok"),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0xE2E8F0))
                                    .child("test result: ok. 144 passed; 0 failed"),
                            ),
                    ),
            )
        })
        // Projected Child Popup Overlay (context menu owned by Editor window #1001)
        .when_some(popup_win, |stage, _popup| {
            stage.child(
                div()
                    .absolute()
                    .left(px(332.))
                    .top(px(148.))
                    .w(px(214.))
                    .rounded(px(8.))
                    .p(px(5.))
                    .bg(rgb(popup_bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(5.))
                            .bg(rgb(popup_hover))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.ink))
                                    .child("Go to Definition"),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_family("monospace")
                                    .text_color(rgb(p.subtle))
                                    .child("F12"),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(5.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child("Format Document"),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_family("monospace")
                                    .text_color(rgb(p.subtle))
                                    .child("Alt+Shift+F"),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(5.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child("Rename Symbol"),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_family("monospace")
                                    .text_color(rgb(p.subtle))
                                    .child("F2"),
                            ),
                    ),
            )
        })
        .into_any_element()
}

fn coherence_app_launcher_popover(
    tab_id: u64,
    coherence: &CoherenceClientState,
    can_control: bool,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> AnyElement {
    let t = i18n::tr();
    let mut rows = div().flex().flex_col().gap(px(2.));
    if coherence.apps_loading {
        rows = rows.child(
            div()
                .px(px(10.))
                .py(px(16.))
                .text_xs()
                .text_center()
                .text_color(rgb(p.subtle))
                .child(t.coherence_loading_apps),
        );
    } else if coherence.apps.is_empty() {
        rows = rows.child(
            div()
                .px(px(10.))
                .py(px(16.))
                .text_xs()
                .text_center()
                .text_color(rgb(p.subtle))
                .child(t.coherence_no_apps),
        );
    } else {
        for (idx, app) in coherence.apps.iter().enumerate() {
            let app_id = app.id.clone();
            rows = rows.child(
                div()
                    .id(("coherence-launch-app", idx))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(can_control, |el| {
                        el.cursor_pointer().hover(|s| s.bg(rgb(p.surface_hover)))
                    })
                    .when(!can_control, |el| el.opacity(0.5))
                    .on_click(cx.listener(move |desktop, _, _, cx| {
                        if can_control {
                            desktop.coherence_launch_app(tab_id, app_id.clone(), cx);
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .size(px(22.))
                                    .rounded(px(5.))
                                    .bg(rgb(p.surface))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(IconName::SquareTerminal)
                                            .size(px(11.))
                                            .text_color(rgb(p.ink)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(p.ink))
                                            .truncate()
                                            .child(app.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(rgb(p.subtle))
                                            .truncate()
                                            .child(app.exec_hint.clone()),
                                    ),
                            ),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(px(11.))
                            .text_color(rgb(p.subtle)),
                    ),
            );
        }
    }

    div()
        .id("coherence-app-launcher-popover")
        .occlude()
        .w(px(312.))
        .max_h(px(236.))
        .rounded(px(12.))
        .bg(rgb(p.canvas))
        .border_1()
        .border_color(rgb(p.border))
        .shadow_lg()
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(12.))
                .py(px(9.))
                .border_b_1()
                .border_color(rgb(p.border))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.ink))
                                .child(t.coherence_remote_apps),
                        )
                        .child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(rgb(p.surface))
                                .text_size(px(10.))
                                .text_color(rgb(p.subtle))
                                .child(coherence.apps.len().to_string()),
                        ),
                )
                .child(
                    div()
                        .id("coherence-refresh-apps")
                        .cursor_pointer()
                        .size(px(22.))
                        .rounded(px(5.))
                        .hover(|s| s.bg(rgb(p.surface_hover)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(move |desktop, _, _, cx| {
                            desktop.coherence_refresh_apps(tab_id, cx);
                        }))
                        .child(refresh_icon().size(px(12.)).text_color(rgb(p.muted))),
                ),
        )
        .child(
            div()
                .id("coherence-apps-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(6.))
                .child(rows),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn coherence_floating_bar(
    tab_id: u64,
    host_title: &str,
    coherence: &CoherenceClientState,
    top_windows: &[&CoherenceWindowDescriptor],
    can_control: bool,
    hud: SessionHudPalette,
    p: Palette,
    cx: &mut Context<Desktop>,
) -> AnyElement {
    let t = i18n::tr();
    let mut window_chips = div().flex().items_center().gap(px(4.));
    for win in top_windows.iter().take(4) {
        let wid = win.window_id;
        let is_min = win.state == CoherenceWindowState::Minimized;
        let label = if win.app_name.is_empty() {
            win.title.clone()
        } else {
            win.app_name.clone()
        };
        window_chips = window_chips.child(
            div()
                .id(("coherence-bar-win", wid))
                .cursor_pointer()
                .px(px(8.))
                .py(px(4.))
                .rounded_full()
                .bg(if win.is_focused {
                    rgb(p.surface_active)
                } else {
                    rgb(p.surface)
                })
                .hover(|s| s.bg(rgb(p.surface_hover)))
                .border_1()
                .border_color(if win.is_focused {
                    rgb(SESSION_ACCENT)
                } else {
                    rgb(p.border)
                })
                .when(is_min, |el| el.opacity(0.6))
                .flex()
                .items_center()
                .gap(px(5.))
                .on_click(cx.listener(move |desktop, _, _, _| {
                    if can_control {
                        if is_min {
                            desktop.coherence_set_window_state(
                                tab_id,
                                wid,
                                CoherenceWindowState::Normal,
                            );
                        }
                        desktop.coherence_focus_window(tab_id, wid);
                    }
                }))
                .child(div().size(px(6.)).rounded_full().bg(rgb(if win.is_focused {
                    hud.online
                } else {
                    p.subtle
                })))
                .child(
                    div()
                        .max_w(px(110.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.ink))
                        .truncate()
                        .child(label),
                ),
        );
    }

    div()
        .id("coherence-floating-bar")
        .occlude()
        .px(px(10.))
        .py(px(6.))
        .rounded_full()
        .bg(rgb(p.canvas))
        .border_1()
        .border_color(rgb(p.border))
        .shadow_lg()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(4.))
                .child(div().size(px(7.)).rounded_full().bg(rgb(p.online)))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.ink))
                        .child(host_title.to_owned()),
                ),
        )
        .child(div().w(px(1.)).h(px(16.)).bg(rgb(p.border)))
        .child(window_chips)
        .child(div().w(px(1.)).h(px(16.)).bg(rgb(p.border)))
        .child(
            div()
                .id("coherence-bar-apps-toggle")
                .cursor_pointer()
                .px(px(10.))
                .py(px(4.))
                .rounded_full()
                .bg(if coherence.launcher_open {
                    rgb(SESSION_ACCENT)
                } else {
                    rgb(p.surface)
                })
                .hover(|s| {
                    s.bg(if coherence.launcher_open {
                        rgb(SESSION_ACCENT)
                    } else {
                        rgb(p.surface_hover)
                    })
                })
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if coherence.launcher_open {
                    rgb(0xFFFFFF)
                } else {
                    rgb(p.ink)
                })
                .on_click(cx.listener(move |desktop, _, _, cx| {
                    desktop.toggle_coherence_launcher(tab_id, cx);
                }))
                .child(
                    Icon::new(IconName::LayoutDashboard)
                        .size(px(12.))
                        .text_color(if coherence.launcher_open {
                            rgb(0xFFFFFF)
                        } else {
                            rgb(p.ink)
                        }),
                )
                .child(t.coherence_apps),
        )
        .child(
            div()
                .id("coherence-bar-full-desktop")
                .cursor_pointer()
                .px(px(10.))
                .py(px(4.))
                .rounded_full()
                .bg(rgb(p.cta_bg))
                .hover(|s| s.bg(rgb(p.cta_hover)))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.cta_text))
                .on_click(cx.listener(|desktop, _, window, cx| {
                    desktop.exit_coherence_mode(window, cx);
                }))
                .child(t.coherence_full_desktop),
        )
        .into_any_element()
}
