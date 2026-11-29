use gpui::{
    Bounds, Context, CursorStyle, Div, FontWeight, MouseButton, Pixels, canvas, div, fill, point,
    prelude::*, px, rgb, rgba, size,
};
use gpui_component::{Icon, IconName, tooltip::Tooltip};
use remoters_core::replay::ReplayDurationPreset;

use crate::{
    Desktop, Viewer, i18n,
    replay_dvr::{RewindController, SavedClipToast},
};

use super::{
    session_overlays::format_transfer_bytes,
    theme::{SessionHudPalette, folder_open_icon, pause_icon, play_icon, replay_clip_icon},
};

const REPLAY_AMBER_DOT: u32 = 0xF59E0B;
const REPLAY_AMBER_TEXT_DARK: u32 = 0xFBBF24;
const REPLAY_AMBER_TEXT_LIGHT: u32 = 0xB45309;
const REPLAY_AMBER_BG_DARK: u32 = 0xD977062E;
const REPLAY_AMBER_BG_LIGHT: u32 = 0xF59E0B22;
const REPLAY_AMBER_BORDER_DARK: u32 = 0xF59E0B66;
const REPLAY_AMBER_BORDER_LIGHT: u32 = 0xD9770655;
const LIVE_DOT_EMERALD: u32 = 0x10B981;

pub(super) fn replay_preset_options() -> [(&'static str, ReplayDurationPreset); 4] {
    [
        (i18n::tr().replay_off, ReplayDurationPreset::Off),
        ("30s", ReplayDurationPreset::Secs30),
        ("60s", ReplayDurationPreset::Secs60),
        ("120s", ReplayDurationPreset::Secs120),
    ]
}

pub(super) fn format_behind_live(behind_secs: f64) -> String {
    let clamped = behind_secs.max(0.0);
    if clamped < 0.05 {
        "0.0s".to_owned()
    } else {
        format!("-{clamped:.1}s")
    }
}

pub(super) fn format_window_start(duration_us: u64) -> String {
    let secs = (duration_us as f64 / 1_000_000.0).round() as u64;
    format!("-{secs}s")
}

/// Floating bottom-center Rewind Scrubber Overlay shown while the session is rewound.
pub(super) fn rewind_scrubber_overlay(
    viewer: &Viewer,
    rewind: &RewindController,
    hud: SessionHudPalette,
    cx: &mut Context<Desktop>,
) -> gpui::Stateful<Div> {
    let s = i18n::tr();
    let behind_text = format!(
        "{} {}",
        s.replay_badge,
        format_behind_live(rewind.behind_live_secs())
    );
    let window_start = format_window_start(rewind.duration_us);
    let progress = rewind.progress_fraction();
    let ticks = rewind.keyframe_fractions.clone();
    let scrub_bounds = viewer.replay_scrub_bounds.clone();
    let is_dark = hud.is_dark;
    let track_bg = hud.track_bg;
    let thumb_border = if is_dark { 0x141414FF } else { 0xFFFFFFFF };
    let tick_color = if is_dark { 0xFFFFFF55 } else { 0x18181B45 };
    let play_tip = if rewind.playing {
        s.replay_pause
    } else {
        s.replay_play
    };

    div()
        .id("session-replay-scrubber")
        .occlude()
        .cursor(CursorStyle::Arrow)
        .w(px(540.))
        .rounded(px(14.))
        .px(px(14.))
        .py(px(10.))
        .shadow_lg()
        .border_1()
        .border_color(rgba(hud.border))
        .bg(rgba(hud.menu_bg))
        .flex()
        .flex_col()
        .gap(px(9.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        // Row 1: Amber REPLAY badge | -5s / Play-Pause / +5s | Save clip + Live
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                // Left: Amber REPLAY -14.2s badge
                .child(
                    div()
                        .flex_none()
                        .h(px(24.))
                        .px(px(9.))
                        .rounded_full()
                        .border_1()
                        .border_color(rgba(if is_dark {
                            REPLAY_AMBER_BORDER_DARK
                        } else {
                            REPLAY_AMBER_BORDER_LIGHT
                        }))
                        .bg(rgba(if is_dark {
                            REPLAY_AMBER_BG_DARK
                        } else {
                            REPLAY_AMBER_BG_LIGHT
                        }))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().size(px(6.)).rounded_full().bg(rgb(REPLAY_AMBER_DOT)))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_family("monospace")
                                .text_color(rgb(if is_dark {
                                    REPLAY_AMBER_TEXT_DARK
                                } else {
                                    REPLAY_AMBER_TEXT_LIGHT
                                }))
                                .child(behind_text),
                        ),
                )
                // Center: -5s / Play-Pause / +5s transport controls
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(step_button("replay-step-back", "-5s", -5, hud, cx))
                        .child(
                            div()
                                .id("replay-play-pause")
                                .size(px(28.))
                                .rounded_full()
                                .cursor_pointer()
                                .bg(rgba(hud.badge_bg))
                                .hover(move |style| style.bg(rgba(hud.badge_active_bg)))
                                .border_1()
                                .border_color(rgba(hud.divider))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(rgb(hud.ink))
                                .tooltip(move |window, cx| Tooltip::new(play_tip).build(window, cx))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|desktop, _, _, cx| {
                                    cx.stop_propagation();
                                    desktop.rewind_toggle_playing(cx);
                                }))
                                .child(
                                    (if rewind.playing {
                                        pause_icon()
                                    } else {
                                        play_icon()
                                    })
                                    .size(px(12.))
                                    .text_color(rgb(hud.ink)),
                                ),
                        )
                        .child(step_button("replay-step-forward", "+5s", 5, hud, cx)),
                )
                // Right: [Save clip] + primary [Live]
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("replay-save-clip-btn")
                                .h(px(26.))
                                .px(px(10.))
                                .rounded_full()
                                .cursor_pointer()
                                .bg(rgba(hud.badge_bg))
                                .hover(move |style| style.bg(rgba(hud.badge_active_bg)))
                                .border_1()
                                .border_color(rgba(hud.divider))
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hud.ink))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|desktop, _, window, cx| {
                                    cx.stop_propagation();
                                    desktop.save_instant_replay(window, cx);
                                }))
                                .child(replay_clip_icon().size(px(12.)).text_color(rgba(hud.muted)))
                                .child(s.replay_save_clip),
                        )
                        .child(
                            div()
                                .id("replay-return-live-btn")
                                .h(px(26.))
                                .px(px(11.))
                                .rounded_full()
                                .cursor_pointer()
                                .bg(rgb(hud.base.cta_bg))
                                .hover(move |style| style.bg(rgb(hud.base.cta_hover)))
                                .active(move |style| style.bg(rgb(hud.base.cta_active)))
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(hud.base.cta_text))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(|desktop, _, window, cx| {
                                    cx.stop_propagation();
                                    desktop.exit_instant_rewind(window, cx);
                                }))
                                .child(div().size(px(6.)).rounded_full().bg(rgb(LIVE_DOT_EMERALD)))
                                .child(s.replay_live),
                        ),
                ),
        )
        // Row 2: Interactive timeline bar with keyframe ticks
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .font_family("monospace")
                        .text_color(rgba(hud.subtle))
                        .child(window_start),
                )
                .child(
                    div()
                        .id("replay-scrub-track")
                        .flex_1()
                        .h(px(18.))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|desktop, event: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                desktop.begin_rewind_scrub(event.position, cx);
                            }),
                        )
                        .on_mouse_move(cx.listener(
                            |desktop, event: &gpui::MouseMoveEvent, _, cx| {
                                if desktop
                                    .active_viewer()
                                    .and_then(|v| v.rewind.as_ref())
                                    .is_some_and(|r| r.scrub_dragging)
                                {
                                    cx.stop_propagation();
                                    desktop.rewind_seek_to_pointer(event.position, cx);
                                }
                            },
                        ))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|desktop, _, _, cx| {
                                desktop.finish_rewind_scrub(cx);
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|desktop, _, _, cx| {
                                desktop.finish_rewind_scrub(cx);
                            }),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    scrub_bounds.set(Some(bounds));
                                },
                                move |bounds, _, window, _| {
                                    paint_scrub_timeline(
                                        bounds,
                                        progress,
                                        &ticks,
                                        track_bg,
                                        tick_color,
                                        thumb_border,
                                        window,
                                    );
                                },
                            )
                            .size_full(),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .font_family("monospace")
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(hud.subtle))
                        .child(s.replay_live.to_uppercase()),
                ),
        )
}

fn step_button(
    id: &'static str,
    label: &'static str,
    delta_secs: i64,
    hud: SessionHudPalette,
    cx: &mut Context<Desktop>,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .h(px(24.))
        .px(px(8.))
        .rounded_full()
        .cursor_pointer()
        .bg(rgba(hud.badge_bg))
        .hover(move |style| style.bg(rgba(hud.badge_active_bg)))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .font_family("monospace")
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(hud.ink))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |desktop, _, _, cx| {
            cx.stop_propagation();
            desktop.rewind_step_seconds(delta_secs, cx);
        }))
        .child(label)
}

fn paint_scrub_timeline(
    bounds: Bounds<Pixels>,
    progress: f32,
    keyframe_fractions: &[f32],
    track_bg: u32,
    tick_color: u32,
    thumb_border: u32,
    window: &mut gpui::Window,
) {
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height);
    let track_h = 5.0f32;
    let track_y = bounds.origin.y + px((h - track_h) / 2.0);
    let track_bounds = Bounds::new(point(bounds.origin.x, track_y), size(px(w), px(track_h)));

    // Base track
    window.paint_quad(fill(track_bounds, rgba(track_bg)).corner_radii(px(track_h / 2.0)));

    // Keyframe ticks along the track
    let tick_h = 9.0f32;
    let tick_y = bounds.origin.y + px((h - tick_h) / 2.0);
    // Cap rendered ticks to keep ultra-dense buffers visually clean.
    let step = (keyframe_fractions.len() / 48).max(1);
    for &frac in keyframe_fractions.iter().step_by(step) {
        let tx = bounds.origin.x + px((frac.clamp(0.0, 1.0) * (w - 2.0)).round());
        let tick_bounds = Bounds::new(point(tx, tick_y), size(px(1.5), px(tick_h)));
        window.paint_quad(fill(tick_bounds, rgba(tick_color)).corner_radii(px(0.75)));
    }

    // Filled amber progress bar
    let clamped = progress.clamp(0.0, 1.0);
    let fill_w = (w * clamped).max(track_h);
    let fill_bounds = Bounds::new(
        point(bounds.origin.x, track_y),
        size(px(fill_w), px(track_h)),
    );
    window.paint_quad(fill(fill_bounds, rgb(REPLAY_AMBER_DOT)).corner_radii(px(track_h / 2.0)));

    // Scrubber thumb
    let thumb_d = 12.0f32;
    let thumb_x =
        bounds.origin.x + px((w * clamped - thumb_d / 2.0).clamp(0.0, (w - thumb_d).max(0.0)));
    let thumb_y = bounds.origin.y + px((h - thumb_d) / 2.0);
    let outer = Bounds::new(point(thumb_x, thumb_y), size(px(thumb_d), px(thumb_d)));
    window.paint_quad(fill(outer, rgba(thumb_border)).corner_radii(px(thumb_d / 2.0)));
    let inner_d = 8.0f32;
    let inner = Bounds::new(
        point(
            thumb_x + px((thumb_d - inner_d) / 2.0),
            thumb_y + px((thumb_d - inner_d) / 2.0),
        ),
        size(px(inner_d), px(inner_d)),
    );
    window.paint_quad(fill(inner, rgb(REPLAY_AMBER_DOT)).corner_radii(px(inner_d / 2.0)));
}

/// Floating Save Clip Toast shown after saving an Instant Replay clip.
pub(super) fn replay_saved_toast_pill(
    toast: &SavedClipToast,
    hud: SessionHudPalette,
    cx: &mut Context<Desktop>,
) -> gpui::Stateful<Div> {
    let s = i18n::tr();
    let label = i18n::fmt_saved_replay_clip(toast.duration_secs);
    let size_text = (toast.size_bytes > 0).then(|| format_transfer_bytes(toast.size_bytes));

    div()
        .id("session-replay-saved-toast")
        .occlude()
        .cursor(CursorStyle::Arrow)
        .rounded_full()
        .pl(px(12.))
        .pr(px(8.))
        .py(px(6.))
        .shadow_lg()
        .border_1()
        .border_color(rgba(hud.border))
        .bg(rgba(hud.menu_bg))
        .flex()
        .items_center()
        .gap(px(10.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(
                    Icon::new(IconName::Check)
                        .size(px(13.))
                        .text_color(rgb(hud.online)),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(hud.ink))
                        .child(label),
                )
                .when_some(size_text, |row, sz| {
                    row.child(
                        div()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(rgba(hud.subtle))
                            .child(format!("· {sz}")),
                    )
                }),
        )
        .child(
            div()
                .id("session-replay-show-in-folder")
                .h(px(24.))
                .px(px(10.))
                .rounded_full()
                .cursor_pointer()
                .bg(rgb(hud.base.cta_bg))
                .hover(move |style| style.bg(rgb(hud.base.cta_hover)))
                .active(move |style| style.bg(rgb(hud.base.cta_active)))
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(hud.base.cta_text))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|desktop, _, _, cx| {
                    cx.stop_propagation();
                    desktop.reveal_saved_replay_clip(cx);
                }))
                .child(
                    folder_open_icon()
                        .size(px(11.5))
                        .text_color(rgb(hud.base.cta_text)),
                )
                .child(s.replay_show_in_folder),
        )
        .child(
            div()
                .id("session-replay-toast-dismiss")
                .size(px(20.))
                .rounded_full()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgba(hud.muted))
                .hover(move |style| style.bg(rgba(hud.row_hover)).text_color(rgb(hud.ink)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|desktop, _, _, cx| {
                    cx.stop_propagation();
                    desktop.dismiss_saved_replay_toast(cx);
                }))
                .child(Icon::new(IconName::Close).size(px(11.))),
        )
}

#[cfg(test)]
mod tests {
    use super::{format_behind_live, format_window_start};

    #[test]
    fn replay_time_formatters_render_cleanly() {
        assert_eq!(format_behind_live(0.0), "0.0s");
        assert_eq!(format_behind_live(0.02), "0.0s");
        assert_eq!(format_behind_live(14.23), "-14.2s");
        assert_eq!(format_window_start(60_000_000), "-60s");
        assert_eq!(format_window_start(30_000_000), "-30s");
    }
}
