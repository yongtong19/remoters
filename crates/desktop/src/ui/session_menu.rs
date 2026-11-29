use std::time::Instant;

use gpui::{Context, CursorStyle, Div, FontWeight, MouseButton, div, prelude::*, px, rgb, rgba};
use gpui_component::{Icon, IconName, tooltip::Tooltip};

use crate::{Desktop, SessionTabStatus, Viewer, i18n, metrics::format_latency};

use super::{
    replay_overlay::replay_preset_options,
    session::ControlLayout,
    session_overlays::{quality_inset, stats_inset},
    theme::{
        CONTROL_MARGIN, PILL_DOCKED_W, PILL_H, PILL_W, SessionHudPalette, brand_dual_screen_icon,
        disconnect_icon, mic_icon, mic_off_icon, replay_clip_icon, replay_rewind_icon, volume_icon,
        volume_off_icon,
    },
    widgets::{quality_summary_label, segmented_control_themed},
};

const CONNECTING_AMBER: u32 = 0xD97706;

impl Desktop {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn session_menu(
        &self,
        viewer: &Viewer,
        can_toggle_privacy: bool,
        fullscreen: bool,
        layout: ControlLayout,
        panel_h: f32,
        hud: SessionHudPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = i18n::tr();
        let ready = viewer.frame.is_some() || viewer.synthetic_backdrop;

        if viewer.control_bar_hidden {
            let hovered = viewer.pill_hovered;
            return div()
                .absolute()
                .top(px(layout.pill_y))
                .when(layout.align_right, |el| el.right(px(0.)))
                .when(!layout.align_right, |el| el.left(px(0.)))
                .cursor(CursorStyle::Arrow)
                .occlude()
                .child(
                    div()
                        .id("control-bar-restore-trigger")
                        .cursor_pointer()
                        .when(layout.align_right, |el| {
                            el.rounded_l_full().border_1().border_r_0()
                        })
                        .when(!layout.align_right, |el| {
                            el.rounded_r_full().border_1().border_l_0()
                        })
                        .border_color(rgba(if hovered {
                            hud.border_hover
                        } else {
                            hud.border
                        }))
                        .bg(rgba(if hovered {
                            hud.restore_hover_bg
                        } else {
                            hud.restore_idle_bg
                        }))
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
                                .text_color(rgb(hud.ink)),
                        )
                        .when(hovered, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(hud.ink))
                                    .child(t.show_control_bar),
                            )
                        }),
                );
        }

        let open = viewer.session_menu_open;
        let dragging_moved = viewer.menu_drag.is_some_and(|drag| drag.moved);
        let tucked = !open
            && !viewer.pill_hovered
            && !viewer.mic_enabled
            && viewer.menu_drag.is_none()
            && (viewer.pill_dimmed
                || viewer.pill_active_at.elapsed() >= std::time::Duration::from_millis(2500));

        let pill_button = if tucked {
            div()
                .w(px(PILL_DOCKED_W))
                .h(px(PILL_H))
                .when(layout.align_right, |el| {
                    el.rounded_l_full().border_1().border_r_0()
                })
                .when(!layout.align_right, |el| {
                    el.rounded_r_full().border_1().border_l_0()
                })
                .bg(rgba(hud.pill_bg))
                .border_color(rgba(hud.border))
                .shadow_md()
                .opacity(0.55)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Settings2)
                        .size(px(12.))
                        .text_color(rgb(hud.ink)),
                )
        } else {
            div()
                .w(px(PILL_W))
                .h(px(PILL_H))
                .rounded_full()
                .bg(rgba(hud.pill_bg))
                .hover(move |style| style.bg(rgba(hud.pill_hover)))
                .border_1()
                .border_color(rgba(hud.border))
                .shadow_md()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Settings2)
                        .size(px(14.))
                        .text_color(rgb(hud.ink)),
                )
        };

        let show_pill_mic = ready && !tucked && !dragging_moved;
        let mic_active = viewer.mic_enabled;
        let mic_allowed = viewer.can_control;

        let pill_tip = t.session_controls;
        let toggle = div()
            .id("session-menu-toggle")
            .occlude()
            .cursor_pointer()
            .flex()
            .items_center()
            .tooltip(move |window, cx| Tooltip::new(pill_tip).build(window, cx))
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
                            current_pos: (layout.pill_x, layout.pill_y),
                            moved: false,
                        });
                    }
                    cx.stop_propagation();
                }),
            )
            .child(pill_button);

        let pill_bar = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .when(!tucked && !dragging_moved && layout.align_right, |el| {
                el.pr(px(CONTROL_MARGIN)).justify_end()
            })
            .when(!tucked && !dragging_moved && !layout.align_right, |el| {
                el.pl(px(CONTROL_MARGIN)).flex_row_reverse().justify_end()
            })
            .when(show_pill_mic, |bar| {
                let mic_tip = if !mic_allowed {
                    t.view_only
                } else if mic_active {
                    t.mic_mute
                } else {
                    t.mic_unmute
                };
                let mic_btn = div()
                    .id("session-pill-mic-toggle")
                    .occlude()
                    .relative()
                    .w(px(PILL_W))
                    .h(px(PILL_H))
                    .rounded_full()
                    .border_1()
                    .shadow_md()
                    .flex()
                    .items_center()
                    .justify_center()
                    .tooltip(move |window, cx| Tooltip::new(mic_tip).build(window, cx))
                    .when(mic_allowed, |el| el.cursor_pointer())
                    .when(!mic_allowed, |el| el.cursor_default().opacity(0.45))
                    .bg(rgba(if mic_active {
                        hud.pill_hover
                    } else {
                        hud.pill_bg
                    }))
                    .border_color(if mic_active {
                        rgb(hud.online).into()
                    } else {
                        rgba(hud.border)
                    })
                    .when(mic_allowed, |el| {
                        el.hover(move |style| style.bg(rgba(hud.pill_hover)))
                    })
                    .on_hover(cx.listener(|desktop, is_hovered, _, cx| {
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            viewer.pill_hovered = *is_hovered;
                            viewer.pill_active_at = Instant::now();
                            viewer.pill_dimmed = false;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        desktop.toggle_active_mic(window, cx);
                        cx.stop_propagation();
                    }))
                    .child(
                        (if mic_active {
                            mic_icon()
                        } else {
                            mic_off_icon()
                        })
                        .size(px(14.))
                        .text_color(if mic_active {
                            rgb(hud.online)
                        } else {
                            rgb(hud.ink)
                        }),
                    )
                    .when(mic_active, |el| {
                        el.child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(rgb(hud.online)),
                        )
                    });
                bar.child(mic_btn)
            })
            .child(toggle);

        let container = div()
            .absolute()
            .cursor(CursorStyle::Arrow)
            .gap(px(6.))
            .when(dragging_moved, |el| {
                el.left(px(layout.pill_x))
                    .top(px(layout.pill_y))
                    .flex()
                    .flex_col()
            })
            .when(!dragging_moved, |el| {
                el.when(layout.align_right, |el| el.right(px(0.)).items_end())
                    .when(!layout.align_right, |el| el.left(px(0.)).items_start())
                    .when(layout.open_above, |el| {
                        el.bottom(px((panel_h - layout.pill_y - PILL_H).max(CONTROL_MARGIN)))
                            .flex()
                            .flex_col_reverse()
                    })
                    .when(!layout.open_above, |el| {
                        el.top(px(layout.pill_y)).flex().flex_col()
                    })
            });

        if !open {
            return container.child(pill_bar);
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
        let save_replay_shortcut = if cfg!(target_os = "macos") {
            "⌘⇧S"
        } else {
            "Ctrl+Alt+S"
        };
        let rewind_shortcut = if cfg!(target_os = "macos") {
            "⌘⇧R"
        } else {
            "Ctrl+Alt+R"
        };
        let coherence_shortcut = if cfg!(target_os = "macos") {
            "⌘⇧C"
        } else {
            "Ctrl+Alt+C"
        };
        let show_session_switcher = self.sessions.len() > 1 || fullscreen;
        let show_display_switcher = viewer.host_displays.len() >= 2;
        let active_display_label = crate::app::active_host_display(
            &viewer.host_displays,
            viewer.active_display_id.as_deref(),
        )
        .map(|d| d.label.clone())
        .unwrap_or_default();
        let current_session_title = match self.active_tab {
            crate::ActiveTab::Session(active_id) => self
                .sessions
                .iter()
                .find(|tab| tab.id == active_id)
                .map(|tab| tab.title.clone())
                .unwrap_or_else(|| t.session_controls.to_owned()),
            crate::ActiveTab::Home => t.home_tab.to_owned(),
        };
        let active_status_color = match self.active_session().map(|tab| tab.status()) {
            Some(SessionTabStatus::Connecting | SessionTabStatus::Reconnecting) => CONNECTING_AMBER,
            Some(SessionTabStatus::Closed) => hud.danger,
            _ => hud.online,
        };
        let summary_latency = if viewer.telemetry.e2e_ms > 0.0 {
            viewer.telemetry.e2e_ms
        } else {
            viewer.telemetry.rtt_ms
        };
        let stats_summary = format!(
            "{:.0} fps · {} · {}",
            viewer.telemetry.fps,
            format_latency(summary_latency),
            viewer.telemetry.codec,
        );
        let quality_summary = quality_summary_label(
            viewer.telemetry.codec,
            viewer.telemetry.hdr,
            viewer.active_bitrate_mbps,
        );
        let connected_gamepads = viewer.connection.connected_gamepads();
        let available_menu_h = if layout.open_above {
            layout.pill_y - 6.0 - CONTROL_MARGIN
        } else {
            panel_h - layout.pill_y - PILL_H - 6.0 - CONTROL_MARGIN
        };
        let panel_cap_h = (panel_h - 2.0 * CONTROL_MARGIN).max(120.0);
        let max_menu_h = available_menu_h.clamp(120.0, panel_cap_h);
        let card_bg = if hud.is_dark {
            rgba(0xFFFFFF10)
        } else {
            rgb(hud.base.surface).into()
        };
        let header_title_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(
                        div()
                            .size(px(7.))
                            .flex_none()
                            .rounded_full()
                            .bg(rgb(active_status_color)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(hud.ink))
                            .truncate()
                            .child(current_session_title),
                    ),
            )
            .when(show_session_switcher, |row| {
                row.child(
                    div()
                        .id("session-switcher-toggle")
                        .flex_none()
                        .h(px(20.))
                        .px(px(6.))
                        .rounded(px(5.))
                        .bg(rgba(hud.badge_bg))
                        .hover(move |style| style.bg(rgba(hud.badge_active_bg)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .on_click(cx.listener(|desktop, _, _, cx| {
                            if let Some(viewer) = desktop.active_viewer_mut() {
                                let next = !viewer.sessions_expanded;
                                viewer.collapse_menu_insets();
                                viewer.sessions_expanded = next;
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgba(hud.muted))
                                .child(t.switch_session),
                        )
                        .child(
                            Icon::new(if viewer.sessions_expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(px(10.))
                            .text_color(rgba(hud.subtle)),
                        ),
                )
            });

        let pin_tip = if viewer.stats_hud_open {
            t.hide_stats_overlay
        } else {
            t.pin_stats_overlay
        };

        let header_card = div()
            .rounded(px(8.))
            .bg(card_bg)
            .border_1()
            .border_color(rgba(hud.divider))
            .px(px(9.))
            .py(px(7.))
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(header_title_row)
            .when(ready, |card| {
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("session-stats-toggle")
                                .min_w_0()
                                .flex_1()
                                .h(px(20.))
                                .px(px(4.))
                                .ml(px(-4.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .hover(move |style| style.bg(rgba(hud.row_hover)))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .on_click(cx.listener(|desktop, _, _, cx| {
                                    if let Some(viewer) = desktop.active_viewer_mut() {
                                        let next = !viewer.stats_section_open;
                                        viewer.collapse_menu_insets();
                                        viewer.stats_section_open = next;
                                        if next {
                                            viewer.telemetry = viewer.connection.telemetry();
                                        }
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(11.))
                                        .font_family("monospace")
                                        .text_color(rgba(hud.muted))
                                        .truncate()
                                        .child(stats_summary),
                                )
                                .child(
                                    Icon::new(if viewer.stats_section_open {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(px(10.))
                                    .flex_none()
                                    .text_color(rgba(hud.subtle)),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .when(connected_gamepads > 0, |slot| {
                                    slot.child(
                                        div()
                                            .h(px(20.))
                                            .px(px(5.))
                                            .rounded(px(5.))
                                            .bg(rgba(hud.badge_active_bg))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .size(px(5.))
                                                    .rounded_full()
                                                    .bg(rgb(hud.online)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.))
                                                    .font_family("monospace")
                                                    .text_color(rgb(hud.ink))
                                                    .child(i18n::fmt_gamepads_connected(
                                                        connected_gamepads,
                                                    )),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .id("session-stats-hud")
                                        .size(px(22.))
                                        .rounded(px(5.))
                                        .cursor_pointer()
                                        .bg(rgba(if viewer.stats_hud_open {
                                            hud.badge_active_bg
                                        } else {
                                            hud.badge_bg
                                        }))
                                        .hover(move |style| style.bg(rgba(hud.badge_active_bg)))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(pin_tip).build(window, cx)
                                        })
                                        .on_click(cx.listener(|desktop, _, window, cx| {
                                            let mut refocus = false;
                                            if let Some(viewer) = desktop.active_viewer_mut() {
                                                viewer.stats_hud_open = !viewer.stats_hud_open;
                                                if viewer.stats_hud_open {
                                                    viewer.telemetry =
                                                        viewer.connection.telemetry();
                                                }
                                                refocus = viewer.controlling;
                                            }
                                            if refocus {
                                                window.focus(&desktop.remote_focus);
                                            }
                                            cx.notify();
                                        }))
                                        .child(
                                            Icon::new(IconName::Inspector)
                                                .size(px(12.))
                                                .text_color(if viewer.stats_hud_open {
                                                    rgb(hud.online)
                                                } else {
                                                    rgb(hud.ink)
                                                }),
                                        ),
                                ),
                        ),
                )
            });

        let menu = div()
            .id("session-control-menu")
            .occlude()
            .w(px(300.))
            .max_h(px(max_menu_h))
            .overflow_y_scroll()
            .when(layout.align_right, |el| el.mr(px(CONTROL_MARGIN)))
            .when(!layout.align_right, |el| el.ml(px(CONTROL_MARGIN)))
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(6.))
            .rounded(px(10.))
            .shadow_lg()
            .bg(rgba(hud.menu_bg))
            .border_1()
            .border_color(rgba(hud.border))
            .child(header_card)
            .when(show_session_switcher && viewer.sessions_expanded, |menu| {
                let mut rows = Vec::with_capacity(self.sessions.len() + 1);
                rows.push(
                    div()
                        .id("switch-session-home")
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(move |style| style.bg(rgba(hud.row_hover)))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .on_click(cx.listener(|desktop, _, window, cx| {
                            if let Some(viewer) = desktop.active_viewer_mut() {
                                viewer.session_menu_open = false;
                                viewer.sessions_expanded = false;
                            }
                            desktop.activate_tab(crate::ActiveTab::Home, window, cx);
                        }))
                        .child(
                            Icon::new(IconName::LayoutDashboard)
                                .size(px(12.))
                                .text_color(rgba(hud.muted)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(rgb(hud.ink))
                                .child(t.home_tab),
                        )
                        .into_any_element(),
                );
                for (index, tab) in self.sessions.iter().enumerate() {
                    let tab_id = tab.id;
                    let is_current = self.active_tab == crate::ActiveTab::Session(tab_id);
                    let status_color = match tab.status() {
                        SessionTabStatus::Connecting | SessionTabStatus::Reconnecting => {
                            CONNECTING_AMBER
                        }
                        SessionTabStatus::Live => hud.online,
                        SessionTabStatus::Closed => hud.danger,
                    };
                    rows.push(
                        div()
                            .id(("switch-session-item", index))
                            .h(px(26.))
                            .px(px(8.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(move |style| style.bg(rgba(hud.row_hover)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(cx.listener(move |desktop, _, window, cx| {
                                if let Some(viewer) = desktop.active_viewer_mut() {
                                    viewer.session_menu_open = false;
                                    viewer.sessions_expanded = false;
                                }
                                desktop.activate_tab(crate::ActiveTab::Session(tab_id), window, cx);
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .mx(px(3.))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(rgb(status_color)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .text_size(px(12.))
                                            .font_weight(if is_current {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(hud.ink))
                                            .truncate()
                                            .child(tab.title.clone()),
                                    ),
                            )
                            .when(is_current, |row| {
                                row.child(
                                    Icon::new(IconName::Check)
                                        .size(px(12.))
                                        .text_color(rgb(hud.ink)),
                                )
                            })
                            .into_any_element(),
                    );
                }
                menu.child(inset_panel(card_bg, hud).children(rows))
            })
            .when(ready && viewer.stats_section_open, |menu| {
                menu.child(inset_panel(card_bg, hud).child(stats_inset(&viewer.telemetry, hud)))
            })
            .when(ready, |menu| {
                let sound_on = !viewer.audio_muted;
                let sound_tip = if sound_on {
                    t.mute_audio
                } else {
                    t.unmute_audio
                };
                let mic_tip = if !mic_allowed {
                    t.view_only
                } else if mic_active {
                    t.mic_mute
                } else {
                    t.mic_unmute
                };
                let show_privacy = viewer.can_control && can_toggle_privacy;
                let privacy_on = viewer.remote_privacy_screen;
                let privacy_busy = viewer.remote_privacy_busy;
                let privacy_tip = if privacy_on {
                    t.privacy_on
                } else {
                    t.privacy_off
                };
                let fullscreen_tip = if fullscreen {
                    t.exit_fullscreen
                } else {
                    t.fullscreen
                };

                menu.child(
                    div()
                        .pt(px(3.))
                        .pb(px(1.))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            quick_toggle_tile(
                                "session-audio-mute",
                                if sound_on {
                                    volume_icon()
                                } else {
                                    volume_off_icon()
                                },
                                t.menu_tile_audio,
                                sound_on,
                                false,
                                None,
                                hud,
                            )
                            .tooltip(move |window, cx| Tooltip::new(sound_tip).build(window, cx))
                            .on_click(cx.listener(
                                |desktop, _, window, cx| {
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
                                },
                            )),
                        )
                        .child(
                            quick_toggle_tile(
                                "session-mic-toggle",
                                if mic_active {
                                    mic_icon()
                                } else {
                                    mic_off_icon()
                                },
                                t.menu_tile_mic,
                                mic_active,
                                !mic_allowed,
                                if mic_active { Some(hud.online) } else { None },
                                hud,
                            )
                            .tooltip(move |window, cx| Tooltip::new(mic_tip).build(window, cx))
                            .on_click(cx.listener(
                                |desktop, _, window, cx| {
                                    desktop.toggle_active_mic(window, cx);
                                },
                            )),
                        )
                        .when(show_privacy, |row| {
                            row.child(
                                quick_toggle_tile(
                                    "session-remote-privacy-screen",
                                    Icon::new(if privacy_on {
                                        IconName::EyeOff
                                    } else {
                                        IconName::Eye
                                    }),
                                    t.menu_tile_privacy,
                                    privacy_on,
                                    privacy_busy,
                                    if privacy_on { Some(hud.online) } else { None },
                                    hud,
                                )
                                .tooltip(move |window, cx| {
                                    Tooltip::new(privacy_tip).build(window, cx)
                                })
                                .on_click(cx.listener(
                                    |desktop, _, window, cx| {
                                        desktop.toggle_remote_privacy_screen(window, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            quick_toggle_tile(
                                "session-fullscreen",
                                Icon::new(if fullscreen {
                                    IconName::Minimize
                                } else {
                                    IconName::Maximize
                                }),
                                t.menu_tile_fullscreen,
                                fullscreen,
                                false,
                                None,
                                hud,
                            )
                            .tooltip(move |window, cx| {
                                Tooltip::new(fullscreen_tip).build(window, cx)
                            })
                            .on_click(cx.listener(
                                |desktop, _, window, cx| {
                                    let mut refocus = false;
                                    if let Some(viewer) = desktop.active_viewer_mut() {
                                        viewer.session_menu_open = false;
                                        viewer.pill_active_at = Instant::now();
                                        viewer.pill_dimmed = false;
                                        refocus = viewer.controlling;
                                    }
                                    desktop.screen_bounds.set(None);
                                    window.toggle_fullscreen();
                                    if refocus {
                                        window.focus(&desktop.remote_focus);
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                )
            })
            .when(
                (ready && viewer.can_control) || show_display_switcher || ready,
                |menu| menu.child(section_label(t.menu_section_actions, hud)),
            )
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
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(rgba(hud.shortcut))
                            .child(shortcut),
                        hud,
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
            .when(show_display_switcher, |menu| {
                menu.child(
                    menu_row_with_icon(
                        "session-display-toggle",
                        brand_dual_screen_icon(),
                        t.switch_display,
                        hud.ink,
                        false,
                        false,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(11.))
                            .text_color(rgba(hud.subtle))
                            .child(div().max_w(px(110.)).truncate().child(active_display_label))
                            .child(
                                Icon::new(if viewer.displays_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(11.))
                                .text_color(rgba(hud.subtle)),
                            ),
                        hud,
                    )
                    .on_click(cx.listener(|desktop, _, _, cx| {
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            let next = !viewer.displays_expanded;
                            viewer.collapse_menu_insets();
                            viewer.displays_expanded = next;
                        }
                        cx.notify();
                    })),
                )
            })
            .when(show_display_switcher && viewer.displays_expanded, |menu| {
                let active_id = viewer.active_display_id.as_deref();
                let can_control = viewer.can_control;
                let rows: Vec<_> = viewer
                    .host_displays
                    .iter()
                    .enumerate()
                    .map(|(index, display)| {
                        let is_active = active_id == Some(display.id.as_str());
                        let target_id = display.id.clone();
                        let res_text = format!("{}×{}", display.width, display.height);
                        div()
                            .id(("switch-display-item", index))
                            .h(px(28.))
                            .px(px(8.))
                            .rounded(px(5.))
                            .when(is_active, |row| row.bg(rgba(hud.badge_bg)))
                            .when(can_control, |row| {
                                row.cursor_pointer()
                                    .hover(move |style| style.bg(rgba(hud.row_hover)))
                                    .on_click(cx.listener(move |desktop, _, window, cx| {
                                        desktop.switch_active_display(
                                            target_id.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                            })
                            .when(!can_control, |row| row.opacity(0.75))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .mx(px(2.))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(if is_active {
                                                rgb(hud.online).into()
                                            } else {
                                                rgba(hud.subtle)
                                            })
                                            .when(!is_active, |dot| dot.opacity(0.45)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .font_weight(if is_active {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(hud.ink))
                                            .truncate()
                                            .child(display.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(11.))
                                            .font_family("monospace")
                                            .text_color(rgba(hud.subtle))
                                            .child(format!("· {res_text}")),
                                    )
                                    .when(display.is_virtual, |row| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .px(px(4.))
                                                .py(px(1.))
                                                .rounded(px(3.))
                                                .bg(rgba(hud.badge_bg))
                                                .text_size(px(10.))
                                                .text_color(rgba(hud.muted))
                                                .child(t.display_virtual_badge),
                                        )
                                    }),
                            )
                            .when(is_active, |row| {
                                row.child(
                                    Icon::new(IconName::Check)
                                        .size(px(12.))
                                        .text_color(rgb(hud.ink)),
                                )
                            })
                            .into_any_element()
                    })
                    .collect();
                menu.child(inset_panel(card_bg, hud).children(rows))
            })
            .when(ready, |menu| {
                let coherence_on = viewer.coherence.is_some();
                let trailing = if coherence_on {
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(rgba(hud.badge_active_bg))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(hud.online)))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hud.online))
                                .child(t.coherence_on),
                        )
                } else {
                    div()
                        .text_size(px(11.))
                        .font_family("monospace")
                        .text_color(rgba(hud.shortcut))
                        .child(coherence_shortcut)
                };
                menu.child(
                    menu_row_with_icon(
                        "session-coherence-toggle",
                        Icon::new(IconName::LayoutDashboard),
                        if coherence_on {
                            t.coherence_full_desktop
                        } else {
                            t.coherence_mode
                        },
                        if coherence_on { hud.online } else { hud.ink },
                        false,
                        false,
                        trailing,
                        hud,
                    )
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        desktop.toggle_coherence_mode(window, cx);
                    })),
                )
            })
            .when(ready, |menu| {
                let replay_enabled = viewer.replay_preset.is_enabled();
                let rewound = viewer.rewind.is_some();
                let summary_badge = if rewound {
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(rgba(if hud.is_dark { 0xD9770633 } else { 0xF59E0B24 }))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if hud.is_dark { 0xFBBF24 } else { 0xB45309 }))
                        .child(t.replay_active)
                } else if replay_enabled {
                    div()
                        .text_size(px(11.))
                        .font_family("monospace")
                        .text_color(rgb(hud.ink))
                        .child(format!("{}s", viewer.replay_preset.as_secs()))
                } else {
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(hud.subtle))
                        .child(t.replay_off)
                };

                menu.child(
                    menu_row_with_icon(
                        "session-replay-toggle",
                        replay_rewind_icon(),
                        t.instant_replay,
                        if rewound {
                            if hud.is_dark { 0xFBBF24 } else { 0xB45309 }
                        } else {
                            hud.ink
                        },
                        false,
                        false,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(summary_badge)
                            .child(
                                Icon::new(if viewer.replay_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(11.))
                                .text_color(rgba(hud.subtle)),
                            ),
                        hud,
                    )
                    .on_click(cx.listener(|desktop, _, _, cx| {
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            let next = !viewer.replay_expanded;
                            viewer.collapse_menu_insets();
                            viewer.replay_expanded = next;
                        }
                        cx.notify();
                    })),
                )
            })
            .when(ready && viewer.replay_expanded, |menu| {
                let replay_enabled = viewer.replay_preset.is_enabled();
                let replay_secs = viewer.replay_preset.as_secs().max(60);
                let save_label = i18n::fmt_save_instant_replay(if replay_enabled {
                    viewer.replay_preset.as_secs()
                } else {
                    replay_secs
                });
                let save_disabled = (!replay_enabled && viewer.rewind.is_none())
                    || viewer.replay_save_job.is_some();
                let rewound = viewer.rewind.is_some();
                let rewind_disabled = !replay_enabled && !rewound;
                let replay_presets = replay_preset_options();

                let rewind_trailing = if rewound {
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(rgba(if hud.is_dark { 0xD9770633 } else { 0xF59E0B24 }))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(0xF59E0B)))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if hud.is_dark { 0xFBBF24 } else { 0xB45309 }))
                                .child(t.replay_active),
                        )
                } else {
                    div()
                        .text_size(px(11.))
                        .font_family("monospace")
                        .text_color(rgba(hud.shortcut))
                        .child(rewind_shortcut)
                };

                menu.child(
                    inset_panel(card_bg, hud)
                        .gap(px(3.))
                        .child(
                            div()
                                .px(px(6.))
                                .pt(px(2.))
                                .pb(px(3.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgba(hud.muted))
                                                .child(t.replay_buffer),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .font_family("monospace")
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(hud.ink))
                                                .child(if replay_enabled {
                                                    format!("{}s", viewer.replay_preset.as_secs())
                                                } else {
                                                    t.replay_off.to_owned()
                                                }),
                                        ),
                                )
                                .child(segmented_control_themed(
                                    "session-replay-buffer-preset",
                                    &replay_presets,
                                    viewer.replay_preset,
                                    true,
                                    hud.is_dark,
                                    |desktop, next, window, cx| {
                                        desktop.set_active_replay_preset(next, window, cx);
                                    },
                                    cx,
                                )),
                        )
                        .child(
                            menu_row_with_icon(
                                "session-save-instant-replay",
                                replay_clip_icon(),
                                &save_label,
                                hud.ink,
                                false,
                                save_disabled,
                                div()
                                    .text_size(px(11.))
                                    .font_family("monospace")
                                    .text_color(rgba(hud.shortcut))
                                    .child(save_replay_shortcut),
                                hud,
                            )
                            .when(!save_disabled, |row| {
                                row.on_click(cx.listener(|desktop, _, window, cx| {
                                    desktop.save_instant_replay(window, cx);
                                }))
                            }),
                        )
                        .child(
                            menu_row_with_icon(
                                "session-instant-rewind",
                                replay_rewind_icon(),
                                t.replay_instant_rewind,
                                if rewound {
                                    if hud.is_dark { 0xFBBF24 } else { 0xB45309 }
                                } else {
                                    hud.ink
                                },
                                false,
                                rewind_disabled,
                                rewind_trailing,
                                hud,
                            )
                            .when(!rewind_disabled, |row| {
                                row.on_click(cx.listener(|desktop, _, window, cx| {
                                    desktop.toggle_instant_rewind(window, cx);
                                }))
                            }),
                        ),
                )
            })
            .child(section_label(t.menu_section_settings, hud))
            .when(ready, |menu| {
                menu.child(
                    menu_row(
                        "session-quality-toggle",
                        IconName::Settings2,
                        t.quality_and_display,
                        false,
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(11.))
                            .text_color(rgba(hud.subtle))
                            .child(quality_summary)
                            .child(
                                Icon::new(if viewer.quality_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(11.))
                                .text_color(rgba(hud.subtle)),
                            ),
                        hud,
                    )
                    .on_click(cx.listener(|desktop, _, _, cx| {
                        if let Some(viewer) = desktop.active_viewer_mut() {
                            let next = !viewer.quality_expanded;
                            viewer.collapse_menu_insets();
                            viewer.quality_expanded = next;
                            if next {
                                viewer.telemetry = viewer.connection.telemetry();
                            }
                        }
                        cx.notify();
                    })),
                )
            })
            .when(ready && viewer.quality_expanded, |menu| {
                menu.child(inset_panel(card_bg, hud).child(quality_inset(viewer, hud, cx)))
            })
            .child(
                menu_row(
                    "session-hide-control-bar",
                    IconName::EyeOff,
                    t.hide_control_bar,
                    false,
                    div()
                        .text_size(px(11.))
                        .font_family("monospace")
                        .text_color(rgba(hud.shortcut))
                        .child(hide_bar_shortcut),
                    hud,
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
            .child(menu_divider(hud))
            .child(
                menu_row_with_icon(
                    "disconnect",
                    if ready {
                        disconnect_icon()
                    } else {
                        Icon::new(IconName::Close)
                    },
                    if ready { t.disconnect } else { t.cancel },
                    hud.danger,
                    true,
                    false,
                    div(),
                    hud,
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
            .child(pill_bar)
            .child(menu)
    }
}

fn section_label(label: &str, hud: SessionHudPalette) -> Div {
    div()
        .px(px(8.))
        .pt(px(5.))
        .pb(px(1.))
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(hud.subtle))
        .child(label.to_string())
}

fn inset_panel(card_bg: gpui::Rgba, hud: SessionHudPalette) -> Div {
    div()
        .rounded(px(7.))
        .bg(card_bg)
        .border_1()
        .border_color(rgba(hud.divider))
        .p(px(4.))
        .flex()
        .flex_col()
        .gap(px(2.))
}

fn quick_toggle_tile(
    id: &'static str,
    icon: Icon,
    label: &str,
    active: bool,
    disabled: bool,
    accent_tint: Option<u32>,
    hud: SessionHudPalette,
) -> gpui::Stateful<Div> {
    let icon_color = accent_tint.unwrap_or(hud.ink);
    let bg = if active {
        hud.badge_active_bg
    } else {
        hud.row_hover
    };
    div()
        .id(id)
        .relative()
        .min_w_0()
        .flex_1()
        .h(px(46.))
        .px(px(4.))
        .rounded(px(8.))
        .bg(rgba(bg))
        .border_1()
        .border_color(if let Some(accent) = accent_tint {
            rgb(accent).into()
        } else if active {
            rgba(hud.border)
        } else {
            rgba(hud.divider)
        })
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |style| style.bg(rgba(hud.badge_active_bg)))
        })
        .when(disabled, |el| el.cursor_default().opacity(0.45))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .when(accent_tint.is_some(), |el| {
            el.child(
                div()
                    .absolute()
                    .top(px(5.))
                    .right(px(5.))
                    .size(px(5.))
                    .rounded_full()
                    .bg(rgb(accent_tint.unwrap_or(hud.online))),
            )
        })
        .child(icon.size(px(14.)).text_color(if active {
            rgb(icon_color)
        } else {
            rgba(hud.muted)
        }))
        .child(
            div()
                .max_w_full()
                .text_size(px(10.5))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    rgb(hud.ink)
                } else {
                    rgba(hud.muted)
                })
                .truncate()
                .child(label.to_string()),
        )
}

fn menu_divider(hud: SessionHudPalette) -> Div {
    div().h(px(1.)).mx(px(6.)).my(px(3.)).bg(rgba(hud.divider))
}

fn menu_row(
    id: &'static str,
    icon: IconName,
    label: &str,
    destructive: bool,
    trailing: impl IntoElement,
    hud: SessionHudPalette,
) -> gpui::Stateful<Div> {
    let tint = if destructive { hud.danger } else { hud.ink };
    menu_row_with_icon(
        id,
        Icon::new(icon),
        label,
        tint,
        destructive,
        false,
        trailing,
        hud,
    )
}

#[allow(clippy::too_many_arguments)]
fn menu_row_with_icon(
    id: &'static str,
    icon: Icon,
    label: &str,
    icon_tint: u32,
    destructive: bool,
    disabled: bool,
    trailing: impl IntoElement,
    hud: SessionHudPalette,
) -> gpui::Stateful<Div> {
    let label_tint = if destructive { hud.danger } else { hud.ink };
    let hover_bg = if destructive {
        hud.danger_hover
    } else {
        hud.row_hover
    };
    div()
        .id(id)
        .h(px(28.))
        .px(px(8.))
        .rounded(px(6.))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |style| style.bg(rgba(hover_bg)))
        })
        .when(disabled, |el| el.cursor_default().opacity(0.45))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icon.size(px(13.)).flex_none().text_color(rgb(icon_tint)))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_size(px(12.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(rgb(label_tint))
                        .truncate()
                        .child(label.to_string()),
                ),
        )
        .child(div().flex_none().child(trailing))
}
