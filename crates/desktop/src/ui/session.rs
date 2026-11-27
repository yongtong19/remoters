use gpui::{
    AnyElement, Bounds, Context, CursorStyle, Div, FontWeight, MouseButton, Window, canvas, div,
    point, prelude::*, px, rgb, rgba, size,
};
use gpui_component::{
    Icon, IconName,
    button::{Button, ButtonCustomVariant, ButtonVariants},
};
use remoters_core::session::CursorShape;

use crate::{ActiveTab, CustomCursorRender, Desktop, SessionTab, i18n};

use super::{
    session_overlays::stats_hud,
    theme::{
        CONTROL_MARGIN, FULLSCREEN_BAR_H, PILL_H, PILL_W, Palette, SESSION_ACCENT,
        SESSION_BACKGROUND, SESSION_DANGER, SESSION_INK, SESSION_SUBTLE, SessionHudPalette,
        TITLEBAR_H,
    },
    widgets::monitor_mark,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ControlLayout {
    pub(super) pill_x: f32,
    pub(super) pill_y: f32,
    pub(super) align_right: bool,
    pub(super) open_above: bool,
}

impl Desktop {
    pub(super) fn session_panel(
        &self,
        tab: &SessionTab,
        window: &Window,
        fullscreen: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let hud = SessionHudPalette::from_palette(p);
        let viewer = &tab.viewer;
        let viewport = window.viewport_size();
        let panel_w = f32::from(viewport.width).max(320.0);
        let panel_h =
            (f32::from(viewport.height) - if fullscreen { 0.0 } else { TITLEBAR_H }).max(240.0);
        let layout = layout_control_pill(
            viewer.menu_dock,
            viewer
                .menu_drag
                .filter(|drag| drag.moved)
                .map(|drag| drag.current_pos),
            panel_w,
            panel_h,
            viewer.sessions_expanded,
            viewer.stats_section_open,
            viewer.quality_expanded,
        );
        let hud_on_right = layout.pill_x < 260.0 && layout.pill_y < 190.0;

        let tab_id = tab.id;
        let native_video = self.is_native_video_visible();
        div()
            .id(("session-panel", tab_id))
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .flex()
            .when(!native_video, |el| el.bg(rgb(SESSION_BACKGROUND)))
            .text_color(rgb(SESSION_INK))
            .drag_over::<gpui::ExternalPaths>(|style, _, _, _| {
                style.border_2().border_color(rgb(SESSION_ACCENT))
            })
            .on_drop(cx.listener(|desktop, paths: &gpui::ExternalPaths, _, cx| {
                desktop.drop_files(paths, cx)
            }))
            .on_mouse_move(
                cx.listener(move |desktop, event: &gpui::MouseMoveEvent, _, cx| {
                    if let Some(viewer) = desktop.active_viewer_mut()
                        && let Some(mut drag) = viewer.menu_drag
                    {
                        let dx = f32::from(event.position.x) - drag.pointer_start.0;
                        let dy = f32::from(event.position.y) - drag.pointer_start.1;
                        if !drag.moved && (dx * dx + dy * dy) >= 16.0 {
                            drag.moved = true;
                            viewer.session_menu_open = false;
                        }
                        if drag.moved {
                            drag.current_pos = clamp_control_pos(
                                drag.origin_start.0 + dx,
                                drag.origin_start.1 + dy,
                                panel_w,
                                panel_h,
                            );
                        }
                        viewer.pill_active_at = std::time::Instant::now();
                        viewer.pill_dimmed = false;
                        viewer.menu_drag = Some(drag);
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if !fullscreen {
                        if desktop.fullscreen_bar_revealed {
                            desktop.fullscreen_bar_revealed = false;
                            cx.notify();
                        }
                        return;
                    }
                    let y = f32::from(event.position.y);
                    if !desktop.fullscreen_bar_revealed && y <= 8.0 {
                        desktop.fullscreen_bar_revealed = true;
                        cx.notify();
                    } else if desktop.fullscreen_bar_revealed && y > 52.0 {
                        desktop.fullscreen_bar_revealed = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|desktop, _, window, cx| {
                    desktop.finish_control_drag(window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|desktop, _, window, cx| {
                    desktop.finish_control_drag(window, cx);
                }),
            )
            .child(if let Some((message, is_error)) = &tab.closed_notice {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .px_6()
                    .child(monitor_mark(
                        28.,
                        18.,
                        if *is_error {
                            SESSION_DANGER
                        } else {
                            SESSION_SUBTLE
                        },
                    ))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(tab.title.clone()),
                    )
                    .child(
                        div()
                            .max_w(px(440.))
                            .text_xs()
                            .text_center()
                            .text_color(rgb(if *is_error {
                                SESSION_DANGER
                            } else {
                                SESSION_SUBTLE
                            }))
                            .child(message.clone()),
                    )
                    .child(
                        Button::new(("close-closed-tab", tab_id))
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(rgb(SESSION_INK).into())
                                    .foreground(rgb(SESSION_BACKGROUND).into())
                                    .hover(rgb(0xE4E4E7).into())
                                    .active(rgb(0xD4D4D8).into()),
                            )
                            .icon(IconName::Close)
                            .label(i18n::tr().close_tab)
                            .on_click(cx.listener(move |desktop, _, window, cx| {
                                desktop.close_session_tab(tab_id, window, cx);
                            })),
                    )
                    .into_any_element()
            } else if let Some(frame) = &viewer.frame {
                self.video(frame, viewer, cx)
            } else {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .text_color(rgb(SESSION_SUBTLE))
                    .child(monitor_mark(22., 14., SESSION_SUBTLE))
                    .child(i18n::tr().waiting_for_remote_display)
                    .into_any_element()
            })
            .when(
                tab.closed_notice.is_none() && viewer.stats_hud_open && viewer.frame.is_some(),
                |panel| {
                    panel.child(
                        div()
                            .absolute()
                            .top(px(10.))
                            .when(hud_on_right, |el| el.right(px(14.)))
                            .when(!hud_on_right, |el| el.left(px(14.)))
                            .child(stats_hud(&viewer.telemetry, hud)),
                    )
                },
            )
            .when(tab.closed_notice.is_none(), |panel| {
                panel.child(self.session_menu(viewer, fullscreen, layout, panel_h, hud, cx))
            })
            .when(fullscreen, |panel| {
                panel.child(self.fullscreen_top_bar(hud, cx))
            })
            .when_some(
                viewer.transfer_notice.as_ref(),
                |panel, (message, error, _, _)| {
                    panel.child(
                        div()
                            .absolute()
                            .bottom(px(16.))
                            .left_0()
                            .right_0()
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .rounded_full()
                                    .px_4()
                                    .py_2()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .shadow_md()
                                    .border_1()
                                    .border_color(rgba(if *error {
                                        hud.toast_err_border
                                    } else {
                                        hud.border
                                    }))
                                    .bg(rgba(if *error {
                                        hud.toast_err_bg
                                    } else {
                                        hud.pill_bg
                                    }))
                                    .text_color(rgb(if *error {
                                        hud.toast_err_ink
                                    } else {
                                        hud.ink
                                    }))
                                    .child(message.clone()),
                            ),
                    )
                },
            )
    }

    fn fullscreen_top_bar(&self, hud: SessionHudPalette, cx: &mut Context<Self>) -> AnyElement {
        if !self.fullscreen_bar_revealed {
            return div()
                .id("fullscreen-top-edge-strip")
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(8.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .mt(px(3.))
                        .w(px(56.))
                        .h(px(3.))
                        .rounded_full()
                        .bg(rgba(hud.fs_strip)),
                )
                .into_any_element();
        }
        let t = i18n::tr();
        let home_active = self.active_tab == ActiveTab::Home;
        let session_tabs: Vec<AnyElement> = self
            .sessions
            .iter()
            .map(|tab| self.session_tab_pill_hud(tab, hud, cx))
            .collect();

        div()
            .id("fullscreen-tab-bar")
            .occlude()
            .cursor(CursorStyle::Arrow)
            .absolute()
            .top(px(8.))
            .left(px(14.))
            .right(px(14.))
            .h(px(FULLSCREEN_BAR_H))
            .px(px(10.))
            .rounded(px(8.))
            .bg(rgba(hud.pill_bg))
            .border_1()
            .border_color(rgba(hud.border))
            .shadow_lg()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .overflow_hidden()
                    .child(
                        div()
                            .id("fs-tab-home")
                            .h(px(26.))
                            .flex_none()
                            .cursor_pointer()
                            .rounded(px(6.))
                            .px(px(9.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .font_weight(if home_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(rgb(if home_active { hud.accent_ink } else { hud.ink }))
                            .when(home_active, |el| {
                                el.bg(rgb(hud.accent))
                                    .hover(move |style| style.bg(rgb(hud.accent)))
                            })
                            .when(!home_active, |el| {
                                el.bg(rgba(hud.fs_btn_bg))
                                    .hover(move |style| style.bg(rgba(hud.fs_btn_hover)))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|desktop, _, window, cx| {
                                desktop.activate_tab(ActiveTab::Home, window, cx);
                            }))
                            .child(
                                Icon::new(IconName::LayoutDashboard)
                                    .size(px(13.))
                                    .text_color(rgb(if home_active {
                                        hud.accent_ink
                                    } else {
                                        hud.ink
                                    })),
                            )
                            .child(t.home_tab),
                    )
                    .children(session_tabs)
                    .child(
                        div()
                            .id("fs-tab-new")
                            .size(px(26.))
                            .flex_none()
                            .cursor_pointer()
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgba(hud.muted))
                            .hover(move |style| {
                                style.bg(rgba(hud.fs_btn_hover)).text_color(rgb(hud.ink))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|desktop, _, window, cx| {
                                desktop.open_new_session_tab(window, cx);
                            }))
                            .child(Icon::new(IconName::Plus).size(px(13.))),
                    ),
            )
            .child(
                div()
                    .id("fs-exit-fullscreen")
                    .h(px(26.))
                    .flex_none()
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(9.))
                    .bg(rgba(hud.fs_btn_bg))
                    .hover(move |style| style.bg(rgba(hud.fs_btn_hover)))
                    .border_1()
                    .border_color(rgba(hud.border))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(hud.ink))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        desktop.fullscreen_bar_revealed = false;
                        desktop.screen_bounds.set(None);
                        if window.is_fullscreen() {
                            window.toggle_fullscreen();
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(IconName::Minimize)
                            .size(px(12.))
                            .text_color(rgb(hud.ink)),
                    )
                    .child(t.exit_fullscreen),
            )
            .into_any_element()
    }

    fn finish_control_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(viewer) = self.active_viewer_mut() else {
            return;
        };
        let Some(drag) = viewer.menu_drag.take() else {
            return;
        };
        viewer.pill_active_at = std::time::Instant::now();
        viewer.pill_dimmed = false;
        if drag.moved {
            let viewport = window.viewport_size();
            let fullscreen = window.is_fullscreen();
            let panel_w = f32::from(viewport.width).max(320.0);
            let panel_h =
                (f32::from(viewport.height) - if fullscreen { 0.0 } else { TITLEBAR_H }).max(240.0);
            viewer.menu_dock = Some(snap_control_dock(
                drag.current_pos.0,
                drag.current_pos.1,
                panel_w,
                panel_h,
            ));
        } else {
            viewer.session_menu_open = !viewer.session_menu_open;
            if viewer.session_menu_open {
                viewer.telemetry = viewer.connection.telemetry();
            }
        }
        let controlling = viewer.controlling;
        if controlling {
            window.focus(&self.remote_focus);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn video(
        &self,
        frame: &crate::platform::VideoFrame,
        viewer: &crate::Viewer,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let native_video = self.is_native_video_visible();
        let surface = (!native_video).then(|| frame.surface.clone());
        let dimensions = (frame.width as f32, frame.height as f32);
        let capture_bounds = self.screen_bounds.clone();
        let show_fallback_custom_cursor = viewer.controlling
            && viewer.menu_drag.is_none()
            && !viewer.host_cursor_mode
            && viewer
                .remote_cursor_image
                .as_ref()
                .is_some_and(CustomCursorRender::is_fallback)
            && viewer.local_cursor_pos.is_some();
        let native_custom_cursor_id = viewer
            .remote_cursor_image
            .as_ref()
            .and_then(CustomCursorRender::native_id);
        let cursor_style = effective_cursor_style(
            viewer.controlling,
            viewer.menu_drag.is_some(),
            viewer.host_cursor_mode,
            native_custom_cursor_id,
            show_fallback_custom_cursor,
            viewer.remote_cursor,
        );
        let fallback_custom_cursor = if show_fallback_custom_cursor {
            match (&viewer.remote_cursor_image, viewer.local_cursor_pos) {
                (
                    Some(CustomCursorRender::Fallback {
                        image,
                        width,
                        height,
                        hotspot_x,
                        hotspot_y,
                    }),
                    Some(pos),
                ) => Some((image.clone(), *width, *height, *hotspot_x, *hotspot_y, pos)),
                _ => None,
            }
        } else {
            None
        };
        let mut surface = div()
            .id("remote-screen")
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .when(!native_video, |el| el.bg(rgb(SESSION_BACKGROUND)))
            .overflow_hidden()
            .cursor(cursor_style)
            .track_focus(&self.remote_focus)
            .child(
                canvas(
                    move |bounds, _, _| capture_bounds.set(Some(bounds)),
                    move |bounds, _, window, _| {
                        let scale = (f32::from(bounds.size.width) / dimensions.0)
                            .min(f32::from(bounds.size.height) / dimensions.1);
                        if scale > 0.0 {
                            let fitted = size(px(dimensions.0 * scale), px(dimensions.1 * scale));
                            let origin = bounds.origin
                                + point(
                                    (bounds.size.width - fitted.width) / 2.0,
                                    (bounds.size.height - fitted.height) / 2.0,
                                );
                            if let Some(surface) = surface {
                                #[cfg(target_os = "windows")]
                                window.paint_surface(Bounds::new(origin, fitted), surface);
                                #[cfg(target_os = "macos")]
                                {
                                    use core_foundation::base::TCFType;
                                    // SAFETY: The capture wrapper owns this CVPixelBuffer.
                                    // GPUI needs a retained reference to the same IOSurface.
                                    let buffer = unsafe {
                                        core_video::pixel_buffer::CVPixelBuffer::wrap_under_get_rule(
                                            surface.as_ptr().cast(),
                                        )
                                    };
                                    window.paint_surface(Bounds::new(origin, fitted), buffer);
                                }
                                #[cfg(target_os = "linux")]
                                {
                                    let _ = window.paint_image(
                                        Bounds::new(origin, fitted),
                                        gpui::Corners::default(),
                                        surface,
                                        0,
                                        false,
                                    );
                                }
                            }
                            if let Some((image, width, height, hotspot_x, hotspot_y, pos)) =
                                fallback_custom_cursor
                            {
                                let draw_scale = scale.clamp(0.5, 2.0);
                                let cw = f32::from(width) * draw_scale;
                                let ch = f32::from(height) * draw_scale;
                                let hx = f32::from(hotspot_x) * draw_scale;
                                let hy = f32::from(hotspot_y) * draw_scale;
                                let cursor_bounds = Bounds::new(
                                    point(pos.x - px(hx), pos.y - px(hy)),
                                    size(px(cw), px(ch)),
                                );
                                let _ = window.paint_image(
                                    cursor_bounds,
                                    gpui::Corners::default(),
                                    image,
                                    0,
                                    false,
                                );
                            }
                        }
                    },
                )
                .size_full(),
            )
            .on_key_down(
                cx.listener(|desktop, event: &gpui::KeyDownEvent, window, cx| {
                    desktop.key(&event.keystroke, true, window, cx)
                }),
            )
            .on_key_up(
                cx.listener(|desktop, event: &gpui::KeyUpEvent, window, cx| {
                    desktop.key(&event.keystroke, false, window, cx)
                }),
            )
            .on_modifiers_changed(cx.listener(
                |desktop, event: &gpui::ModifiersChangedEvent, window, cx| {
                    desktop.change_modifiers(event.modifiers, window, cx)
                },
            ))
            .on_hover(cx.listener(|desktop, hovered: &bool, _, cx| {
                if !*hovered
                    && let Some(viewer) = desktop.active_viewer_mut()
                    && viewer.local_cursor_pos.take().is_some()
                    && !viewer.host_cursor_mode
                    && viewer
                        .remote_cursor_image
                        .as_ref()
                        .is_some_and(CustomCursorRender::is_fallback)
                {
                    cx.notify();
                }
            }))
            .on_mouse_move(
                cx.listener(|desktop, event: &gpui::MouseMoveEvent, window, cx| {
                    let mut redraw_cursor = false;
                    let mut send_at = None;
                    if let Some(viewer) = desktop.active_viewer_mut()
                        && viewer.controlling
                        && viewer.menu_drag.is_none()
                    {
                        if !viewer.host_cursor_mode
                            && viewer
                                .remote_cursor_image
                                .as_ref()
                                .is_some_and(CustomCursorRender::is_fallback)
                        {
                            let moved = viewer.local_cursor_pos != Some(event.position);
                            viewer.local_cursor_pos = Some(event.position);
                            if moved {
                                redraw_cursor = true;
                            }
                        } else {
                            viewer.local_cursor_pos = None;
                        }
                        send_at = desktop
                            .coordinates(event.position, !desktop.pressed_buttons.is_empty());
                    }
                    if let Some(at) = send_at {
                        desktop.send(remoters_core::Input::Move(at), window, cx);
                    }
                    if redraw_cursor {
                        cx.notify();
                    }
                }),
            )
            .on_scroll_wheel(
                cx.listener(|desktop, event, window, cx| desktop.scroll(event, window, cx)),
            );

        for (local, remote) in [
            (MouseButton::Left, crate::Button::Left),
            (MouseButton::Right, crate::Button::Right),
            (MouseButton::Middle, crate::Button::Middle),
        ] {
            surface = surface
                .on_mouse_down(
                    local,
                    cx.listener(move |desktop, event: &gpui::MouseDownEvent, window, cx| {
                        desktop.mouse_button(remote, true, event.position, window, cx);
                    }),
                )
                .on_mouse_up(
                    local,
                    cx.listener(move |desktop, event: &gpui::MouseUpEvent, window, cx| {
                        desktop.mouse_button(remote, false, event.position, window, cx);
                    }),
                )
                .on_mouse_up_out(
                    local,
                    cx.listener(move |desktop, event: &gpui::MouseUpEvent, window, cx| {
                        desktop.mouse_button(remote, false, event.position, window, cx);
                    }),
                );
        }
        surface.into_any_element()
    }
}

fn clamp_control_pos(x: f32, y: f32, panel_w: f32, panel_h: f32) -> (f32, f32) {
    let max_x = (panel_w - PILL_W - CONTROL_MARGIN).max(CONTROL_MARGIN);
    let max_y = (panel_h - PILL_H - CONTROL_MARGIN).max(CONTROL_MARGIN);
    (
        x.clamp(CONTROL_MARGIN, max_x),
        y.clamp(CONTROL_MARGIN, max_y),
    )
}

fn snap_control_dock(x: f32, y: f32, panel_w: f32, panel_h: f32) -> crate::ControlDock {
    let (cx, cy) = clamp_control_pos(x, y, panel_w, panel_h);
    crate::ControlDock {
        right: cx + PILL_W / 2.0 >= panel_w / 2.0,
        y: cy,
    }
}

fn layout_control_pill(
    dock: Option<crate::ControlDock>,
    drag_pos: Option<(f32, f32)>,
    panel_w: f32,
    panel_h: f32,
    sessions_open: bool,
    stats_open: bool,
    quality_open: bool,
) -> ControlLayout {
    let (pill_x, pill_y, align_right) = if let Some((x, y)) = drag_pos {
        let (cx, cy) = clamp_control_pos(x, y, panel_w, panel_h);
        (cx, cy, cx + PILL_W / 2.0 >= panel_w / 2.0)
    } else {
        let dock = dock.unwrap_or(crate::ControlDock {
            right: true,
            y: CONTROL_MARGIN,
        });
        let max_y = (panel_h - PILL_H - CONTROL_MARGIN).max(CONTROL_MARGIN);
        let pill_y = dock.y.clamp(CONTROL_MARGIN, max_y);
        let pill_x = if dock.right {
            (panel_w - PILL_W - CONTROL_MARGIN).max(CONTROL_MARGIN)
        } else {
            CONTROL_MARGIN
        };
        (pill_x, pill_y, dock.right)
    };
    let estimated_menu_h = 260.0
        + if sessions_open { 140.0 } else { 0.0 }
        + if stats_open { 160.0 } else { 0.0 }
        + if quality_open { 340.0 } else { 0.0 };
    let open_above = pill_y + PILL_H + 6.0 + estimated_menu_h > panel_h - CONTROL_MARGIN
        && pill_y > panel_h / 2.0;
    ControlLayout {
        pill_x,
        pill_y,
        align_right,
        open_above,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn sync_linux_video_atlas(viewer: Option<&crate::Viewer>, window: &mut Window) {
    use std::{cell::RefCell, sync::Arc};

    thread_local! {
        static ACTIVE_IMAGE: RefCell<Option<Arc<gpui::RenderImage>>> = const { RefCell::new(None) };
    }

    let current = viewer
        .and_then(|v| v.frame.as_ref())
        .map(|frame| frame.surface.clone());

    ACTIVE_IMAGE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let changed = match (&*slot, &current) {
            (Some(prev), Some(next)) => prev.id != next.id,
            (Some(_), None) | (None, Some(_)) => true,
            (None, None) => false,
        };
        if changed {
            if let Some(prev) = slot.take() {
                let _ = window.drop_image(prev);
            }
            *slot = current;
        }
    });
}

pub(crate) fn effective_cursor_style(
    controlling: bool,
    menu_dragging: bool,
    host_cursor_mode: bool,
    native_custom_cursor_id: Option<u64>,
    show_fallback_custom_cursor: bool,
    shape: CursorShape,
) -> CursorStyle {
    if !controlling || menu_dragging {
        CursorStyle::Arrow
    } else if host_cursor_mode || show_fallback_custom_cursor {
        CursorStyle::None
    } else if let Some(id) = native_custom_cursor_id {
        CursorStyle::Custom(id)
    } else {
        cursor_style_for(shape)
    }
}

pub(crate) fn cursor_style_for(shape: CursorShape) -> CursorStyle {
    match shape {
        CursorShape::Arrow => CursorStyle::Arrow,
        CursorShape::IBeam => CursorStyle::IBeam,
        CursorShape::Crosshair => CursorStyle::Crosshair,
        CursorShape::ClosedHand => CursorStyle::ClosedHand,
        CursorShape::OpenHand => CursorStyle::OpenHand,
        CursorShape::PointingHand => CursorStyle::PointingHand,
        CursorShape::ResizeLeft => CursorStyle::ResizeLeft,
        CursorShape::ResizeRight => CursorStyle::ResizeRight,
        CursorShape::ResizeLeftRight => CursorStyle::ResizeLeftRight,
        CursorShape::ResizeUp => CursorStyle::ResizeUp,
        CursorShape::ResizeDown => CursorStyle::ResizeDown,
        CursorShape::ResizeUpDown => CursorStyle::ResizeUpDown,
        CursorShape::ResizeUpLeftDownRight => CursorStyle::ResizeUpLeftDownRight,
        CursorShape::ResizeUpRightDownLeft => CursorStyle::ResizeUpRightDownLeft,
        CursorShape::ResizeColumn => CursorStyle::ResizeColumn,
        CursorShape::ResizeRow => CursorStyle::ResizeRow,
        CursorShape::IBeamVertical => CursorStyle::IBeamCursorForVerticalLayout,
        CursorShape::OperationNotAllowed => CursorStyle::OperationNotAllowed,
        CursorShape::DragLink => CursorStyle::DragLink,
        CursorShape::DragCopy => CursorStyle::DragCopy,
        CursorShape::ContextualMenu => CursorStyle::ContextualMenu,
        CursorShape::Hidden => CursorStyle::None,
    }
}

#[cfg(test)]
mod tests {
    use gpui::CursorStyle;
    use remoters_core::session::CursorShape;

    use super::{
        CONTROL_MARGIN, PILL_H, PILL_W, clamp_control_pos, cursor_style_for,
        effective_cursor_style, layout_control_pill, snap_control_dock,
    };

    #[test]
    fn effective_cursor_style_respects_host_native_and_custom_bitmap_modes() {
        assert_eq!(
            effective_cursor_style(false, false, true, Some(7), true, CursorShape::IBeam),
            CursorStyle::Arrow
        );
        assert_eq!(
            effective_cursor_style(true, true, false, Some(7), false, CursorShape::IBeam),
            CursorStyle::Arrow
        );
        assert_eq!(
            effective_cursor_style(true, false, true, Some(7), false, CursorShape::Arrow),
            CursorStyle::None
        );
        assert_eq!(
            effective_cursor_style(true, false, false, None, true, CursorShape::Arrow),
            CursorStyle::None
        );
        assert_eq!(
            effective_cursor_style(true, false, false, Some(42), false, CursorShape::Arrow),
            CursorStyle::Custom(42)
        );
        assert_eq!(
            effective_cursor_style(true, false, false, None, false, CursorShape::Crosshair),
            CursorStyle::Crosshair
        );
    }

    #[test]
    fn maps_every_cursor_shape_to_gpui_cursor_style() {
        let cases = [
            (CursorShape::Arrow, CursorStyle::Arrow),
            (CursorShape::IBeam, CursorStyle::IBeam),
            (CursorShape::Crosshair, CursorStyle::Crosshair),
            (CursorShape::ClosedHand, CursorStyle::ClosedHand),
            (CursorShape::OpenHand, CursorStyle::OpenHand),
            (CursorShape::PointingHand, CursorStyle::PointingHand),
            (CursorShape::ResizeLeft, CursorStyle::ResizeLeft),
            (CursorShape::ResizeRight, CursorStyle::ResizeRight),
            (CursorShape::ResizeLeftRight, CursorStyle::ResizeLeftRight),
            (CursorShape::ResizeUp, CursorStyle::ResizeUp),
            (CursorShape::ResizeDown, CursorStyle::ResizeDown),
            (CursorShape::ResizeUpDown, CursorStyle::ResizeUpDown),
            (
                CursorShape::ResizeUpLeftDownRight,
                CursorStyle::ResizeUpLeftDownRight,
            ),
            (
                CursorShape::ResizeUpRightDownLeft,
                CursorStyle::ResizeUpRightDownLeft,
            ),
            (CursorShape::ResizeColumn, CursorStyle::ResizeColumn),
            (CursorShape::ResizeRow, CursorStyle::ResizeRow),
            (
                CursorShape::IBeamVertical,
                CursorStyle::IBeamCursorForVerticalLayout,
            ),
            (
                CursorShape::OperationNotAllowed,
                CursorStyle::OperationNotAllowed,
            ),
            (CursorShape::DragLink, CursorStyle::DragLink),
            (CursorShape::DragCopy, CursorStyle::DragCopy),
            (CursorShape::ContextualMenu, CursorStyle::ContextualMenu),
            (CursorShape::Hidden, CursorStyle::None),
        ];
        for (shape, expected) in cases {
            assert_eq!(cursor_style_for(shape), expected);
        }
    }

    #[test]
    fn control_pill_layout_defaults_clamps_and_flips_by_quadrant() {
        let def = layout_control_pill(None, None, 1110.0, 665.0, false, true, false);
        assert!((def.pill_x - (1110.0 - PILL_W - CONTROL_MARGIN)).abs() < 0.01);
        assert_eq!(def.pill_y, CONTROL_MARGIN);
        assert!(def.align_right);
        assert!(!def.open_above);

        let right_dock = crate::ControlDock {
            right: true,
            y: 120.0,
        };
        let resized =
            layout_control_pill(Some(right_dock), None, 1600.0, 900.0, false, false, false);
        assert!((resized.pill_x - (1600.0 - PILL_W - CONTROL_MARGIN)).abs() < 0.01);
        assert_eq!(resized.pill_y, 120.0);
        assert!(resized.align_right);

        assert_eq!(
            snap_control_dock(120.0, 2000.0, 1110.0, 665.0),
            crate::ControlDock {
                right: false,
                y: 665.0 - PILL_H - CONTROL_MARGIN,
            }
        );
        assert_eq!(
            snap_control_dock(900.0, -40.0, 1110.0, 665.0),
            crate::ControlDock {
                right: true,
                y: CONTROL_MARGIN,
            }
        );

        let clamped = clamp_control_pos(-50.0, 2000.0, 1110.0, 665.0);
        assert_eq!(clamped.0, CONTROL_MARGIN);
        assert!((clamped.1 - (665.0 - PILL_H - CONTROL_MARGIN)).abs() < 0.01);

        let left_bottom =
            layout_control_pill(None, Some((24.0, 600.0)), 1110.0, 665.0, true, true, true);
        assert!(!left_bottom.align_right);
        assert!(left_bottom.open_above);

        let expanded_sessions =
            layout_control_pill(None, Some((24.0, 445.0)), 1110.0, 760.0, true, false, false);
        let collapsed_sessions = layout_control_pill(
            None,
            Some((24.0, 445.0)),
            1110.0,
            760.0,
            false,
            false,
            false,
        );
        assert!(expanded_sessions.open_above);
        assert!(!collapsed_sessions.open_above);
    }
}
