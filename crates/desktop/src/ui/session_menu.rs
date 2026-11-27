use std::time::Instant;

use gpui::{Context, CursorStyle, Div, FontWeight, MouseButton, div, prelude::*, px, rgb, rgba};
use gpui_component::{Icon, IconName};

use crate::{ActiveTab, Desktop, SessionTabStatus, Viewer, i18n, metrics::format_latency};

use super::{
    session::ControlLayout,
    session_overlays::{quality_inset, stats_inset},
    theme::{
        CONTROL_MARGIN, PILL_H, PILL_W, SESSION_ACCENT, SESSION_DANGER, SESSION_INK,
        SESSION_ONLINE, SESSION_SUBTLE,
    },
    widgets::quality_summary_label,
};

const CONNECTING_AMBER: u32 = 0xD97706;

impl Desktop {
    pub(super) fn session_menu(
        &self,
        viewer: &Viewer,
        fullscreen: bool,
        layout: ControlLayout,
        panel_w: f32,
        panel_h: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = i18n::tr();
        let ready = viewer.frame.is_some();

        if viewer.control_bar_hidden {
            let hovered = viewer.pill_hovered;
            return div()
                .absolute()
                .top(px(CONTROL_MARGIN))
                .right(px(0.))
                .cursor(CursorStyle::Arrow)
                .occlude()
                .child(
                    div()
                        .id("control-bar-restore-trigger")
                        .cursor_pointer()
                        .rounded_l_full()
                        .border_1()
                        .border_r_0()
                        .border_color(rgba(if hovered { 0xFFFFFF38 } else { 0xFFFFFF22 }))
                        .bg(rgba(if hovered { 0x141922F2 } else { 0x141922A6 }))
                        .shadow_md()
                        .pl(px(if hovered { 10. } else { 7. }))
                        .pr(px(if hovered { 10. } else { 6. }))
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .when(!hovered, |el| el.opacity(0.45))
                        .on_hover(cx.listener(|desktop, is_hovered, _, cx| {
                            if let Some(viewer) = desktop.active_viewer_mut() {
                                viewer.pill_hovered = *is_hovered;
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|desktop, _, window, cx| {
                            let mut refocus = false;
                            if let Some(viewer) = desktop.active_viewer_mut() {
                                viewer.control_bar_hidden = false;
                                viewer.pill_hovered = false;
                                viewer.pill_active_at = Instant::now();
                                viewer.pill_dimmed = false;
                                refocus = viewer.controlling;
                            }
                            if refocus {
                                window.focus(&desktop.remote_focus);
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(
                            Icon::new(IconName::Settings2)
                                .size(px(12.))
                                .text_color(rgb(SESSION_INK)),
                        )
                        .when(hovered, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(SESSION_INK))
                                    .child(t.show_control_bar),
                            )
                        }),
                );
        }

        let mode = if viewer.controlling {
            t.session_controlling
        } else if !ready {
            t.session_connecting
        } else if viewer.can_control {
            t.session_viewing
        } else {
            t.view_only
        };
        let open = viewer.session_menu_open;
        let dot_color = if viewer.controlling {
            SESSION_ONLINE
        } else if !ready {
            CONNECTING_AMBER
        } else {
            SESSION_SUBTLE
        };
        let dimmed = !open
            && !viewer.pill_hovered
            && viewer.menu_drag.is_none()
            && (viewer.pill_dimmed
                || viewer.pill_active_at.elapsed() >= std::time::Duration::from_millis(2500));

        let toggle = div()
            .id("session-menu-toggle")
            .occlude()
            .cursor_pointer()
            .w(px(PILL_W))
            .h(px(PILL_H))
            .rounded_full()
            .px(px(8.))
            .bg(rgba(0x141922E0))
            .hover(|style| style.bg(rgba(0x1E2532F2)))
            .border_1()
            .border_color(rgba(0xFFFFFF22))
            .shadow_md()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .when(dimmed, |el| el.opacity(0.28))
            .on_hover(cx.listener(|desktop, is_hovered, _, cx| {
                if let Some(viewer) = desktop.active_viewer_mut() {
                    viewer.pill_hovered = *is_hovered;
                    viewer.pill_active_at = Instant::now();
                    viewer.pill_dimmed = false;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |desktop, event: &gpui::MouseDownEvent, _, cx| {
                    if let Some(viewer) = desktop.active_viewer_mut() {
                        viewer.pill_active_at = Instant::now();
                        viewer.pill_dimmed = false;
                        viewer.menu_drag = Some(crate::MenuDrag {
                            pointer_start: (
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                            ),
                            origin_start: (layout.pill_x, layout.pill_y),
                            moved: false,
                        });
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                Icon::new(IconName::Settings2)
                    .size(px(13.))
                    .text_color(rgb(SESSION_INK)),
            )
            .child(div().size(px(6.)).rounded_full().bg(rgb(dot_color)))
            .child(
                Icon::new(if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size(px(11.))
                .text_color(rgba(0xFFFFFF99)),
            );

        let container = div()
            .absolute()
            .cursor(CursorStyle::Arrow)
            .gap(px(6.))
            .when(layout.align_right, |el| {
                el.right(px((panel_w - layout.pill_x - PILL_W).max(CONTROL_MARGIN)))
                    .items_end()
            })
            .when(!layout.align_right, |el| {
                el.left(px(layout.pill_x)).items_start()
            })
            .when(layout.open_above, |el| {
                el.bottom(px((panel_h - layout.pill_y - PILL_H).max(CONTROL_MARGIN)))
                    .flex()
                    .flex_col_reverse()
            })
            .when(!layout.open_above, |el| {
                el.top(px(layout.pill_y)).flex().flex_col()
            });

        if !open {
            return container.child(toggle);
        }

        let shortcut = if cfg!(target_os = "macos") {
            "⌃⌥⎋"
        } else {
            "Ctrl+Alt+Esc"
        };
        let hide_bar_shortcut = if cfg!(target_os = "macos") {
            "⌃⌥H"
        } else {
            "Ctrl+Alt+H"
        };
        let show_session_switcher = self.sessions.len() > 1 || fullscreen;
        let summary_latency = if viewer.telemetry.e2e_ms > 0.0 {
            viewer.telemetry.e2e_ms
        } else {
            viewer.telemetry.rtt_ms
        };
        let stats_summary = format!(
            "{:.0} fps · {}",
            viewer.telemetry.fps,
            format_latency(summary_latency)
        );
        let quality_summary = quality_summary_label(
            viewer.telemetry.codec,
            viewer.telemetry.hdr,
            viewer.active_bitrate_mbps,
        );
        let connected_gamepads = viewer.connection.connected_gamepads();
        let max_menu_h = if layout.open_above {
            (layout.pill_y - 6.0 - CONTROL_MARGIN).max(220.0)
        } else {
            (panel_h - layout.pill_y - PILL_H - 6.0 - CONTROL_MARGIN).max(220.0)
        };

        let menu = div()
            .id("session-control-menu")
            .occlude()
            .w(px(296.))
            .max_h(px(max_menu_h))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(6.))
            .rounded(px(10.))
            .shadow_lg()
            .bg(rgba(0x141922ED))
            .border_1()
            .border_color(rgba(0xFFFFFF22))
            .child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().size(px(7.)).rounded_full().bg(rgb(
                                        if viewer.controlling {
                                            SESSION_ONLINE
                                        } else {
                                            SESSION_SUBTLE
                                        },
                                    )))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(SESSION_INK))
                                            .child(mode),
                                    ),
                            )
                            .children(viewer.frame.as_ref().map(|frame| {
                                div()
                                    .flex_none()
                                    .font_family("monospace")
                                    .text_color(rgba(0xFFFFFF88))
                                    .child(format!("{}×{}", frame.width, frame.height))
                            })),
                    )
                    .child(
                        div()
                            .pl(px(15.))
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(rgba(0xFFFFFF99))
                            .truncate()
                            .child(viewer.address.to_string()),
                    ),
            )
            .child(menu_divider())
            .when(ready && viewer.can_control, |menu| {
                menu.child(
                    menu_row(
                        "take-control",
                        IconName::SquareTerminal,
                        if viewer.controlling {
                            t.release_input
                        } else {
                            t.take_control
                        },
                        false,
                        div()
                            .text_xs()
                            .font_family("monospace")
                            .text_color(rgba(0xFFFFFF73))
                            .child(shortcut),
                    )
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        let was_controlling = desktop.is_controlling();
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.session_menu_open = false;
                            viewer.pill_active_at = Instant::now();
                            viewer.pill_dimmed = false;
                        }
                        if was_controlling {
                            desktop.release(window, cx);
                        } else {
                            if let Some(viewer) = desktop.active_viewer_mut() {
                                viewer.controlling = true;
                                viewer.paused_by_user = false;
                                viewer.blur_suspended = false;
                                viewer.auto_control_armed = false;
                            }
                            window.focus(&desktop.remote_focus);
                            cx.notify();
                        }
                    })),
                )
            })
            .when(show_session_switcher, |menu| {
                let current_session_title = match self.active_tab {
                    ActiveTab::Session(active_id) => self
                        .sessions
                        .iter()
                        .find(|tab| tab.id == active_id)
                        .map(|tab| tab.title.clone())
                        .unwrap_or_default(),
                    ActiveTab::Home => t.home_tab.to_owned(),
                };
                menu.child(
                    menu_row(
                        "session-switcher-toggle",
                        IconName::LayoutDashboard,
                        t.switch_session,
                        false,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(rgba(0xFFFFFF88))
                            .child(
                                div()
                                    .max_w(px(126.))
                                    .truncate()
                                    .child(current_session_title),
                            )
                            .child(
                                Icon::new(if viewer.sessions_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(12.))
                                .text_color(rgba(0xFFFFFF88)),
                            ),
                    )
                    .on_click(cx.listener(|desktop, _, _, cx| {
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.sessions_expanded = !viewer.sessions_expanded;
                        }
                        cx.notify();
                    })),
                )
            })
            .when(show_session_switcher && viewer.sessions_expanded, |menu| {
                let mut rows = Vec::with_capacity(self.sessions.len() + 1);
                rows.push(
                    div()
                        .id("switch-session-home")
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(0xFFFFFF14)))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .on_click(cx.listener(|desktop, _, window, cx| {
                            if let Some(viewer) = desktop.active_viewer_mut() {
                                viewer.session_menu_open = false;
                                viewer.sessions_expanded = false;
                            }
                            desktop.activate_tab(ActiveTab::Home, window, cx);
                        }))
                        .child(
                            Icon::new(IconName::LayoutDashboard)
                                .size(px(14.))
                                .text_color(rgb(SESSION_INK)),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(SESSION_INK))
                                .child(t.home_tab),
                        )
                        .into_any_element(),
                );
                for (index, tab) in self.sessions.iter().enumerate() {
                    let tab_id = tab.id;
                    let is_current = self.active_tab == ActiveTab::Session(tab_id);
                    let status_color = match tab.status() {
                        SessionTabStatus::Connecting => CONNECTING_AMBER,
                        SessionTabStatus::Live => SESSION_ONLINE,
                        SessionTabStatus::Closed => SESSION_DANGER,
                    };
                    rows.push(
                        div()
                            .id(("switch-session-item", index))
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(0xFFFFFF14)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(cx.listener(move |desktop, _, window, cx| {
                                if let Some(viewer) = desktop.active_viewer_mut() {
                                    viewer.session_menu_open = false;
                                    viewer.sessions_expanded = false;
                                }
                                desktop.activate_tab(ActiveTab::Session(tab_id), window, cx);
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .size(px(7.))
                                            .mx(px(4.))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(rgb(status_color)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .text_size(px(13.))
                                            .font_weight(if is_current {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(rgb(SESSION_INK))
                                            .truncate()
                                            .child(tab.title.clone()),
                                    ),
                            )
                            .when(is_current, |row| {
                                row.child(
                                    div()
                                        .size(px(18.))
                                        .rounded(px(4.))
                                        .bg(rgb(SESSION_ACCENT))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(IconName::Check)
                                                .size(px(11.))
                                                .text_color(rgb(SESSION_INK)),
                                        ),
                                )
                            })
                            .into_any_element(),
                    );
                }
                menu.child(
                    div()
                        .mx(px(6.))
                        .my(px(3.))
                        .p(px(4.))
                        .rounded(px(6.))
                        .bg(rgba(0xFFFFFF0A))
                        .border_1()
                        .border_color(rgba(0xFFFFFF18))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(rows),
                )
            })
            .when(ready, |menu| {
                menu.child(
                    menu_row(
                        "session-stats-toggle",
                        IconName::ChartPie,
                        t.stats,
                        false,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(rgba(0xFFFFFF88))
                            .child(stats_summary)
                            .child(
                                Icon::new(if viewer.stats_section_open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(12.))
                                .text_color(rgba(0xFFFFFF88)),
                            ),
                    )
                    .on_click(cx.listener(|desktop, _, _, cx| {
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.stats_section_open = !viewer.stats_section_open;
                            if viewer.stats_section_open {
                                viewer.telemetry = viewer.connection.telemetry();
                            }
                        }
                        cx.notify();
                    })),
                )
            })
            .when(ready && viewer.stats_section_open, |menu| {
                menu.child(stats_inset(&viewer.telemetry))
            })
            .when(ready, |menu| {
                menu.child(
                    menu_row(
                        "session-quality-toggle",
                        IconName::Settings2,
                        t.quality,
                        false,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(rgba(0xFFFFFF88))
                            .child(quality_summary)
                            .child(
                                Icon::new(if viewer.quality_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(12.))
                                .text_color(rgba(0xFFFFFF88)),
                            ),
                    )
                    .on_click(cx.listener(|desktop, _, _, cx| {
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.quality_expanded = !viewer.quality_expanded;
                            if viewer.quality_expanded {
                                viewer.telemetry = viewer.connection.telemetry();
                            }
                        }
                        cx.notify();
                    })),
                )
            })
            .when(ready && viewer.quality_expanded, |menu| {
                menu.child(quality_inset(viewer, cx))
            })
            .when(ready, |menu| {
                let host_native = viewer.host_cursor_mode;
                menu.child(
                    menu_row(
                        "session-cursor-mode",
                        IconName::Eye,
                        t.cursor_mode,
                        false,
                        div()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(if host_native {
                                rgba(0x3B82F633)
                            } else {
                                rgba(0xFFFFFF12)
                            })
                            .text_xs()
                            .text_color(if host_native {
                                rgb(SESSION_INK)
                            } else {
                                rgba(0xFFFFFFAA)
                            })
                            .child(if host_native {
                                t.cursor_mode_host
                            } else {
                                t.cursor_mode_local
                            }),
                    )
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        let mut refocus = false;
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.host_cursor_mode = !viewer.host_cursor_mode;
                            viewer
                                .connection
                                .set_host_cursor_embedded(viewer.host_cursor_mode);
                            refocus = viewer.controlling;
                        }
                        if refocus {
                            window.focus(&desktop.remote_focus);
                        }
                        cx.notify();
                    })),
                )
            })
            .when(ready, |menu| {
                menu.child(
                    menu_row(
                        "session-stats-hud",
                        IconName::Inspector,
                        if viewer.stats_hud_open {
                            t.hide_stats_overlay
                        } else {
                            t.pin_stats_overlay
                        },
                        false,
                        div().when(viewer.stats_hud_open, |slot| {
                            slot.child(
                                div()
                                    .size(px(18.))
                                    .rounded(px(4.))
                                    .bg(rgb(SESSION_ACCENT))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(IconName::Check)
                                            .size(px(11.))
                                            .text_color(rgb(SESSION_INK)),
                                    ),
                            )
                        }),
                    )
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        let mut refocus = false;
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.stats_hud_open = !viewer.stats_hud_open;
                            if viewer.stats_hud_open {
                                viewer.telemetry = viewer.connection.telemetry();
                            }
                            refocus = viewer.controlling;
                        }
                        if refocus {
                            window.focus(&desktop.remote_focus);
                        }
                        cx.notify();
                    })),
                )
            })
            .when(ready && connected_gamepads > 0, |menu| {
                menu.child(gamepad_status_row(connected_gamepads))
            })
            .when(ready, |menu| {
                menu.child(
                    menu_row(
                        "session-audio-mute",
                        IconName::Bell,
                        if viewer.audio_muted {
                            t.unmute_audio
                        } else {
                            t.mute_audio
                        },
                        false,
                        div().when(viewer.audio_muted, |slot| {
                            slot.child(div().text_xs().text_color(rgba(0xFFFFFF88)).child(t.muted))
                        }),
                    )
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        let mut refocus = false;
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.audio_muted = !viewer.audio_muted;
                            refocus = viewer.controlling;
                        }
                        desktop.sync_session_audio_mute();
                        if refocus {
                            window.focus(&desktop.remote_focus);
                        }
                        cx.notify();
                    })),
                )
            })
            .when(ready, |menu| {
                menu.child(menu_divider()).child(
                    menu_row(
                        "session-fullscreen",
                        if fullscreen {
                            IconName::Minimize
                        } else {
                            IconName::Maximize
                        },
                        if fullscreen {
                            t.exit_fullscreen
                        } else {
                            t.fullscreen
                        },
                        false,
                        div(),
                    )
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        let mut refocus = false;
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.session_menu_open = false;
                            viewer.pill_active_at = Instant::now();
                            viewer.pill_dimmed = false;
                            refocus = viewer.controlling;
                        }
                        desktop.fullscreen_bar_revealed = false;
                        desktop.screen_bounds.set(None);
                        window.toggle_fullscreen();
                        if refocus {
                            window.focus(&desktop.remote_focus);
                        }
                        cx.notify();
                    })),
                )
            })
            .child(menu_divider())
            .child(
                menu_row(
                    "session-hide-control-bar",
                    IconName::EyeOff,
                    t.hide_control_bar,
                    false,
                    div()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(rgba(0xFFFFFF73))
                        .child(hide_bar_shortcut),
                )
                .on_click(cx.listener(|desktop, _, window, cx| {
                    let mut refocus = false;
                    if let Some(viewer) = desktop.active_viewer_mut() {
                        viewer.control_bar_hidden = true;
                        viewer.session_menu_open = false;
                        viewer.menu_drag = None;
                        viewer.pill_hovered = false;
                        refocus = viewer.controlling;
                    }
                    if refocus {
                        window.focus(&desktop.remote_focus);
                    }
                    cx.notify();
                })),
            )
            .child(menu_divider())
            .child(
                menu_row(
                    "disconnect",
                    IconName::ExternalLink,
                    if ready { t.disconnect } else { t.cancel },
                    true,
                    div(),
                )
                .on_click(cx.listener(|desktop, _, window, cx| {
                    desktop.close_active_session_tab(window, cx);
                })),
            );

        container
            .occlude()
            .on_mouse_down_out(cx.listener(|desktop, _, window, cx| {
                let mut refocus = false;
                if let Some(viewer) = desktop.active_viewer_mut() {
                    viewer.session_menu_open = false;
                    viewer.pill_active_at = Instant::now();
                    viewer.pill_dimmed = false;
                    refocus = viewer.controlling;
                }
                if refocus {
                    window.focus(&desktop.remote_focus);
                }
                cx.notify();
            }))
            .child(toggle)
            .child(menu)
    }
}

fn menu_divider() -> Div {
    div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(rgba(0xFFFFFF1A))
}

fn gamepad_status_row(count: u8) -> Div {
    div()
        .h(px(30.))
        .px(px(10.))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .size(px(7.))
                        .mx(px(4.))
                        .rounded_full()
                        .bg(rgb(SESSION_ONLINE)),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(SESSION_INK))
                        .child(i18n::tr().gamepad),
                ),
        )
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(rgba(0xFFFFFF99))
                .child(i18n::fmt_gamepads_connected(count)),
        )
}

fn menu_row(
    id: &'static str,
    icon: IconName,
    label: &str,
    destructive: bool,
    trailing: impl IntoElement,
) -> gpui::Stateful<Div> {
    let tint = if destructive { 0xF87171 } else { SESSION_INK };
    div()
        .id(id)
        .h(px(34.))
        .px(px(10.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(rgba(if destructive { 0xC92A2A24 } else { 0xFFFFFF14 })))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(Icon::new(icon).size(px(15.)).text_color(rgb(tint)))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(tint))
                        .child(label.to_string()),
                ),
        )
        .child(trailing)
}
