use gpui::{Context, CursorStyle, Div, FontWeight, div, prelude::*, px, rgb, rgba};

use crate::{
    Desktop, Viewer, i18n,
    metrics::{SessionTelemetry, format_bitrate, format_byte_rate, format_latency},
    platform::display::{ViewerResolution, VirtualSpec},
};

use super::{
    theme::{SessionHudPalette, bitrate_options, fps_options, frame_pacing_options},
    widgets::{format_bitrate_choice, quality_mode_label, segmented_control_themed},
};

pub(super) fn stats_inset(stats: &SessionTelemetry, hud: SessionHudPalette) -> Div {
    let s = i18n::tr();
    div()
        .px(px(8.))
        .pt(px(2.))
        .pb(px(5.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(stats_row(s.codec, quality_mode_label(stats), hud))
        .child(stats_row(
            s.frame_rate,
            format!("{:.1} fps", stats.fps),
            hud,
        ))
        .child(stats_row(s.bitrate, format_bitrate(stats.video_bps), hud))
        .child(stats_row(
            s.network,
            format!(
                "↓ {} · ↑ {}",
                format_byte_rate(stats.net_rx_bytes_per_sec),
                format_byte_rate(stats.net_tx_bytes_per_sec)
            ),
            hud,
        ))
        .child(stats_row(s.e2e_latency, format_latency(stats.e2e_ms), hud))
        .child(stats_row(
            s.encode_decode,
            format!(
                "{} / {}",
                format_latency(stats.encode_ms),
                format_latency(stats.decode_ms)
            ),
            hud,
        ))
        .child(stats_row(
            s.rtt_loss,
            i18n::fmt_rtt_loss(&format_latency(stats.rtt_ms), stats.lost_packets),
            hud,
        ))
}

pub(super) fn quality_inset(
    viewer: &Viewer,
    hud: SessionHudPalette,
    cx: &mut Context<Desktop>,
) -> Div {
    let s = i18n::tr();
    let fps_choices = fps_options();
    let bitrates = bitrate_options();
    let pacings = frame_pacing_options();
    let fixed_row_1 = [
        (
            "1920 × 1080",
            ViewerResolution::Fixed(VirtualSpec {
                width: 1920,
                height: 1080,
                fps: 60,
            }),
        ),
        (
            "2560 × 1440",
            ViewerResolution::Fixed(VirtualSpec {
                width: 2560,
                height: 1440,
                fps: 60,
            }),
        ),
    ];
    let fixed_row_2 = [
        (
            "2560 × 1600",
            ViewerResolution::Fixed(VirtualSpec {
                width: 2560,
                height: 1600,
                fps: 60,
            }),
        ),
        (
            "3840 × 2160 (4K)",
            ViewerResolution::Fixed(VirtualSpec {
                width: 3840,
                height: 2160,
                fps: 60,
            }),
        ),
    ];
    div()
        .px(px(8.))
        .pt(px(2.))
        .pb(px(6.))
        .flex()
        .flex_col()
        .gap(px(7.))
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_size(px(11.))
                .child(
                    div()
                        .flex_none()
                        .text_color(rgba(hud.muted))
                        .child(s.stream),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .font_family("monospace")
                        .text_color(rgb(hud.ink))
                        .truncate()
                        .child(quality_mode_label(&viewer.telemetry)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(rgba(hud.muted))
                                .child(s.resolution),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hud.ink))
                                .truncate()
                                .child(format_resolution_choice(viewer.resolution)),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .p(px(2.))
                        .rounded(px(6.))
                        .bg(if hud.is_dark {
                            rgba(hud.track_bg)
                        } else {
                            rgb(hud.base.surface)
                        })
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(resolution_pill(
                            "session-res-match",
                            s.match_this_display,
                            ViewerResolution::MatchLocal,
                            viewer.resolution,
                            hud,
                            cx,
                        ))
                        .child(resolution_pill_row(
                            "session-res-row1",
                            &fixed_row_1,
                            viewer.resolution,
                            hud,
                            cx,
                        ))
                        .child(resolution_pill_row(
                            "session-res-row2",
                            &fixed_row_2,
                            viewer.resolution,
                            hud,
                            cx,
                        ))
                        .child(resolution_pill(
                            "session-res-host",
                            s.host_default,
                            ViewerResolution::HostDefault,
                            viewer.resolution,
                            hud,
                            cx,
                        )),
                ),
        )
        .child(
            div()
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
                                .child(s.max_fps),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hud.ink))
                                .child(format_fps_choice(viewer.fps_cap)),
                        ),
                )
                .child(segmented_control_themed(
                    "session-quality-fps",
                    &fps_choices,
                    viewer.fps_cap,
                    true,
                    hud.is_dark,
                    |desktop, next, window, cx| {
                        desktop.set_active_fps_cap(next, window, cx);
                    },
                    cx,
                )),
        )
        .child(
            div()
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
                                .child(s.bitrate),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hud.ink))
                                .child(format_bitrate_choice(viewer.active_bitrate_mbps)),
                        ),
                )
                .child(segmented_control_themed(
                    "session-quality-bitrate",
                    &bitrates,
                    viewer.active_bitrate_mbps,
                    true,
                    hud.is_dark,
                    |desktop, next, window, cx| {
                        desktop.set_active_bitrate_mbps(next, window, cx);
                    },
                    cx,
                )),
        )
        .child(
            div()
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
                                .child(s.frame_pacing),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hud.ink))
                                .child(i18n::frame_pacing_label(viewer.frame_pacing)),
                        ),
                )
                .child(segmented_control_themed(
                    "session-quality-pacing",
                    &pacings,
                    viewer.frame_pacing,
                    true,
                    hud.is_dark,
                    |desktop, next, window, cx| {
                        desktop.set_frame_pacing(next, window, cx);
                    },
                    cx,
                )),
        )
}

fn format_resolution_choice(choice: ViewerResolution) -> String {
    let s = i18n::tr();
    match choice {
        ViewerResolution::MatchLocal => s.match_this_display.to_string(),
        ViewerResolution::Fixed(spec) => format!("{} × {}", spec.width, spec.height),
        ViewerResolution::HostDefault => s.host_default.to_string(),
    }
}

fn format_fps_choice(fps_cap: Option<u16>) -> String {
    match fps_cap {
        None => i18n::tr().opt_auto.to_string(),
        Some(fps) => format!("{fps} Hz"),
    }
}

fn resolution_pill(
    id: &'static str,
    label: &'static str,
    value: ViewerResolution,
    selected: ViewerResolution,
    hud: SessionHudPalette,
    cx: &mut Context<Desktop>,
) -> gpui::Stateful<Div> {
    let active = value == selected;
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .cursor_pointer()
        .rounded(px(4.))
        .py(px(4.))
        .px(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.))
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
        .when(active, |el| {
            el.bg(rgb(if hud.is_dark {
                hud.accent
            } else {
                hud.base.canvas
            }))
            .shadow_xs()
        })
        .when(!active, |el| {
            el.hover(move |style| style.text_color(rgb(hud.ink)))
        })
        .on_click(cx.listener(move |desktop, _, window, cx| {
            desktop.set_active_resolution(value, window, cx);
        }))
        .child(div().truncate().child(label))
}

fn resolution_pill_row(
    id_prefix: &'static str,
    options: &[(&'static str, ViewerResolution); 2],
    selected: ViewerResolution,
    hud: SessionHudPalette,
    cx: &mut Context<Desktop>,
) -> Div {
    let mut row = div().w_full().flex().items_center().gap(px(2.));
    for (index, &(label, value)) in options.iter().enumerate() {
        let active = value == selected;
        row = row.child(
            div()
                .id((id_prefix, index))
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .rounded(px(4.))
                .py(px(4.))
                .px(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.))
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
                .when(active, |el| {
                    el.bg(rgb(if hud.is_dark {
                        hud.accent
                    } else {
                        hud.base.canvas
                    }))
                    .shadow_xs()
                })
                .when(!active, |el| {
                    el.hover(move |style| style.text_color(rgb(hud.ink)))
                })
                .on_click(cx.listener(move |desktop, _, window, cx| {
                    desktop.set_active_resolution(value, window, cx);
                }))
                .child(div().truncate().child(label)),
        );
    }
    row
}

pub(super) fn stats_hud(stats: &SessionTelemetry, hud: SessionHudPalette) -> Div {
    let s = i18n::tr();
    div()
        .w(px(228.))
        .cursor(CursorStyle::Arrow)
        .flex()
        .flex_col()
        .gap(px(5.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(8.))
        .shadow_lg()
        .border_1()
        .border_color(rgba(hud.border))
        .bg(rgba(hud.pill_bg))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(11.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(hud.ink))
                        .child(s.live_stats),
                )
                .child(div().text_color(rgba(hud.subtle)).child(if stats.hdr {
                    format!("{} · HDR · {}×{}", stats.codec, stats.width, stats.height)
                } else {
                    format!("{} · {}×{}", stats.codec, stats.width, stats.height)
                })),
        )
        .child(stats_row(
            s.frame_rate,
            format!("{:.1} fps", stats.fps),
            hud,
        ))
        .child(stats_row(s.bitrate, format_bitrate(stats.video_bps), hud))
        .child(stats_row(
            s.network,
            format!(
                "↓ {} · ↑ {}",
                format_byte_rate(stats.net_rx_bytes_per_sec),
                format_byte_rate(stats.net_tx_bytes_per_sec)
            ),
            hud,
        ))
        .child(stats_row(s.e2e_latency, format_latency(stats.e2e_ms), hud))
        .child(stats_row(
            s.encode_decode,
            format!(
                "{} / {}",
                format_latency(stats.encode_ms),
                format_latency(stats.decode_ms)
            ),
            hud,
        ))
        .child(stats_row(
            s.rtt_loss,
            i18n::fmt_rtt_loss(&format_latency(stats.rtt_ms), stats.lost_packets),
            hud,
        ))
}

fn stats_row(label: &str, value: String, hud: SessionHudPalette) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .text_size(px(11.))
        .child(div().text_color(rgba(hud.muted)).child(label.to_string()))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .font_family("monospace")
                .text_color(rgb(hud.ink))
                .child(value),
        )
}
