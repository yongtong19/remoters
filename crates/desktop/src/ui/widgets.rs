use std::sync::Arc;

use gpui::{
    BorderStyle, Bounds, Context, Corners, Div, Edges, FontWeight, MouseButton, PaintQuad,
    RenderImage, SharedString, Window, canvas, div, point, prelude::*, px, rgb, rgba, size,
    transparent_black,
};
use gpui_component::{Icon, IconName, tooltip::Tooltip};

use crate::{Desktop, i18n, metrics::SessionTelemetry, preview::PreviewEntry};

use super::theme::{Palette, SESSION_INK, os_icon, refresh_icon};

impl Desktop {
    pub(crate) fn notice(&self, p: Palette) -> Option<Div> {
        self.status.as_ref().map(|(message, error)| {
            let accent = if *error { p.danger } else { p.online };
            let text_color = if *error { p.danger } else { p.muted };
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(2.))
                .child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .flex_none()
                        .bg(rgb(accent)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(rgb(text_color))
                        .child(message.clone()),
                )
        })
    }
}

pub(super) fn quality_control_row(label: &str, control: Div, p: Palette) -> Div {
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(label.to_string()),
        )
        .child(control)
}

pub(super) fn segmented_control<T: Copy + Eq + 'static>(
    id_prefix: &'static str,
    options: &[(&'static str, T)],
    selected: T,
    compact: bool,
    p: Palette,
    on_select: impl Fn(&mut Desktop, T, &mut Window, &mut Context<Desktop>) + Clone + 'static,
    cx: &mut Context<Desktop>,
) -> Div {
    segmented_control_inner(
        id_prefix,
        options,
        selected,
        compact,
        Some(p),
        on_select,
        cx,
    )
}

pub(super) fn segmented_control_themed<T: Copy + Eq + 'static>(
    id_prefix: &'static str,
    options: &[(&'static str, T)],
    selected: T,
    compact: bool,
    dark_hud: bool,
    on_select: impl Fn(&mut Desktop, T, &mut Window, &mut Context<Desktop>) + Clone + 'static,
    cx: &mut Context<Desktop>,
) -> Div {
    segmented_control_inner(
        id_prefix,
        options,
        selected,
        compact,
        (!dark_hud).then_some(Palette::LIGHT),
        on_select,
        cx,
    )
}

fn segmented_control_inner<T: Copy + Eq + 'static>(
    id_prefix: &'static str,
    options: &[(&'static str, T)],
    selected: T,
    compact: bool,
    palette: Option<Palette>,
    on_select: impl Fn(&mut Desktop, T, &mut Window, &mut Context<Desktop>) + Clone + 'static,
    cx: &mut Context<Desktop>,
) -> Div {
    let mut track = div()
        .p(px(2.))
        .rounded(px(8.))
        .bg(match palette {
            Some(p) => rgb(p.surface).into(),
            None => rgba(0x0B0B0BB8),
        })
        .when(!compact, |el| {
            el.border_1().border_color(match palette {
                Some(p) => rgb(p.border).into(),
                None => rgba(0xFFFFFF18),
            })
        })
        .flex()
        .items_center()
        .gap(px(2.));
    if compact {
        track = track.w_full();
    }
    let last_index = options.len().saturating_sub(1);
    for (index, (label, value)) in options.iter().enumerate() {
        let active = *value == selected;
        let value = *value;
        let callback = on_select.clone();
        let dense_compact = compact && options.len() >= 6;
        let wide_last = compact && options.len() > 2 && index == last_index && label.len() > 4;
        let mut pill = div()
            .id((id_prefix, index))
            .cursor_pointer()
            .rounded(px(6.))
            .py(px(if compact { 4. } else { 4. }))
            .px(px(if compact {
                if wide_last {
                    if dense_compact { 6. } else { 8. }
                } else if dense_compact {
                    3.
                } else {
                    4.
                }
            } else {
                10.
            }))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(if compact { 11. } else { 12. }))
            .font_weight(if active {
                if compact {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::SEMIBOLD
                }
            } else if compact {
                FontWeight::NORMAL
            } else {
                FontWeight::MEDIUM
            })
            .text_color(match palette {
                Some(p) => rgb(if active { p.ink } else { p.muted }).into(),
                None => {
                    if active {
                        rgb(SESSION_INK).into()
                    } else {
                        rgba(0xFFFFFF99)
                    }
                }
            })
            .when(active, |el| match palette {
                Some(p) if compact => el
                    .bg(rgb(if p.is_dark() {
                        p.surface_active
                    } else {
                        p.canvas
                    }))
                    .shadow_xs(),
                Some(p) => el
                    .bg(rgb(if p.is_dark() {
                        p.surface_active
                    } else {
                        p.canvas
                    }))
                    .border_1()
                    .border_color(rgb(if p.is_dark() { 0x3A3A3A } else { p.border }))
                    .shadow_xs(),
                None => el.bg(rgb(0x2E2E2E)).shadow_xs(),
            })
            .when(!active, |el| {
                el.when(!compact, |btn| {
                    btn.border_1().border_color(rgba(0x00000000))
                })
                .hover(move |style| {
                    style.text_color(match palette {
                        Some(p) => rgb(p.ink),
                        None => rgb(SESSION_INK),
                    })
                })
            })
            .on_click(cx.listener(move |desktop, _, window, cx| {
                callback(desktop, value, window, cx);
            }))
            .child(div().min_w_0().truncate().child(*label));
        if compact && !wide_last {
            pill = pill.flex_1().min_w_0();
        } else if compact {
            pill = pill.flex_none();
        }
        track = track.child(pill);
    }
    if compact { track } else { track.flex_none() }
}

pub(crate) fn format_bitrate_choice(mbps: Option<u16>) -> String {
    match mbps {
        None => crate::i18n::tr().opt_auto.to_string(),
        Some(value) => format!("{value} Mbps"),
    }
}

fn normalize_codec_label(codec: &str) -> &str {
    let trimmed = codec.trim();
    if trimmed.is_empty() || trimmed == "—" {
        crate::i18n::tr().opt_auto
    } else {
        trimmed
    }
}

pub(crate) fn quality_summary_label(codec: &str, hdr: bool, bitrate_mbps: Option<u16>) -> String {
    let codec_label = normalize_codec_label(codec);
    if hdr {
        format!(
            "{codec_label} · HDR · {}",
            format_bitrate_choice(bitrate_mbps)
        )
    } else {
        format!("{codec_label} · {}", format_bitrate_choice(bitrate_mbps))
    }
}

pub(crate) fn quality_mode_label(stats: &SessionTelemetry) -> String {
    let codec_label = normalize_codec_label(stats.codec);
    let hdr_part = if stats.hdr { " · HDR" } else { "" };
    if stats.width > 0 && stats.height > 0 && stats.target_fps > 0 {
        format!(
            "{codec_label}{hdr_part} · {}×{} · {} Hz",
            stats.width, stats.height, stats.target_fps
        )
    } else if stats.hdr {
        format!("{codec_label} · HDR")
    } else {
        codec_label.to_string()
    }
}

pub(crate) fn muted(message: impl Into<gpui::SharedString>, p: Palette) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(p.muted))
        .child(message.into())
}

pub(crate) fn field(label: &str, element: impl IntoElement, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .min_w_0()
        .w_full()
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(label.to_string()),
        )
        .child(element)
}

pub(crate) struct PreviewCardProps<'a> {
    pub id_prefix: &'static str,
    pub height: f32,
    pub platform: &'a str,
    pub subtitle: &'a str,
    pub can_connect: bool,
    pub has_address: bool,
    pub can_refresh_preview: bool,
    pub disabled_reason: Option<&'a str>,
    pub preview: Option<&'a PreviewEntry>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn screen_preview_card(
    props: PreviewCardProps<'_>,
    p: Palette,
    on_connect: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
    on_refresh_preview: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
    on_copy_address: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + 'static,
    cx: &mut Context<Desktop>,
) -> Div {
    let s = i18n::tr();
    let preview_img: Option<Arc<RenderImage>> = props.preview.and_then(|entry| entry.image.clone());
    let has_preview_img = preview_img.is_some();
    let img_dims = props
        .preview
        .map(|entry| (entry.width.max(1) as f32, entry.height.max(1) as f32))
        .unwrap_or((16.0, 9.0));
    let is_loading = props.preview.is_some_and(|entry| entry.loading);
    let can_connect = props.can_connect;
    let can_refresh = props.can_refresh_preview;
    let has_address = props.has_address;
    let platform = props.platform.to_owned();
    let subtitle = props.subtitle.to_owned();
    let disabled_reason_owned = props.disabled_reason.map(ToOwned::to_owned);
    let fallback_caption = disabled_reason_owned.clone().unwrap_or_else(|| {
        if is_loading {
            s.loading_preview.to_owned()
        } else {
            s.preview_unavailable.to_owned()
        }
    });
    let hero_bg = if p.is_dark() { 0x161922 } else { 0x1E2430 };

    let on_hero_connect = on_connect.clone();
    let on_hero_refresh = on_refresh_preview;

    let hero = div()
        .id(SharedString::from(format!(
            "{}-preview-hero",
            props.id_prefix
        )))
        .group("preview-hero")
        .w_full()
        .h(px(props.height))
        .relative()
        .rounded_t(px(11.))
        .overflow_hidden()
        .bg(rgb(hero_bg))
        .when(can_connect, |el| {
            el.cursor_pointer()
                .on_click(cx.listener(move |desktop, _, window, cx| {
                    on_hero_connect(desktop, window, cx);
                }))
        })
        .child(if let Some(image) = preview_img {
            div()
                .size_full()
                .when(!can_connect, |el| el.opacity(0.65))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let scale = (f32::from(bounds.size.width) / img_dims.0)
                                .max(f32::from(bounds.size.height) / img_dims.1);
                            if scale > 0.0 {
                                let fitted = size(px(img_dims.0 * scale), px(img_dims.1 * scale));
                                let origin = bounds.origin
                                    + point(
                                        (bounds.size.width - fitted.width) / 2.0,
                                        (bounds.size.height - fitted.height) / 2.0,
                                    );
                                let _ = window.paint_image(
                                    Bounds::new(origin, fitted),
                                    gpui::Corners::default(),
                                    image,
                                    0,
                                    false,
                                );
                            }
                        },
                    )
                    .size_full(),
                )
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .px_6()
                .child(
                    os_icon(&platform)
                        .size(px(34.))
                        .text_color(rgba(0xFFFFFF4D)),
                )
                .when(!subtitle.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .max_w(px(360.))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(0xFFFFFFB3))
                            .truncate()
                            .child(subtitle),
                    )
                })
                .child(
                    div()
                        .max_w(px(360.))
                        .text_size(px(11.))
                        .text_color(rgba(0xFFFFFF99))
                        .truncate()
                        .child(fallback_caption),
                )
                .into_any_element()
        })
        .when(can_connect, |hero| {
            hero.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000038))
                    .opacity(0.0)
                    .group_hover("preview-hero", |style| style.opacity(1.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .h(px(32.))
                            .px(px(16.))
                            .rounded_full()
                            .bg(rgba(0x000000B8))
                            .border_1()
                            .border_color(rgba(0xFFFFFF38))
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xFFFFFF))
                            .child(s.enter_desktop)
                            .child("→"),
                    ),
            )
        })
        .when_some(
            disabled_reason_owned.filter(|_| !can_connect && has_preview_img),
            |hero, reason| {
                hero.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .px(px(14.))
                        .py(px(10.))
                        .bg(rgba(0x0000009E))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .max_w(px(460.))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .truncate()
                                .child(reason),
                        ),
                )
            },
        )
        .when(has_preview_img, |hero| {
            let canvas_color = p.canvas;
            let border_color = p.border;
            hero.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let pad = px(12.);
                        window.paint_quad(PaintQuad {
                            bounds: Bounds::new(
                                bounds.origin - point(pad, pad),
                                size(
                                    bounds.size.width + pad * 2.0,
                                    bounds.size.height + pad * 2.0,
                                ),
                            ),
                            corner_radii: Corners {
                                top_left: px(23.),
                                top_right: px(23.),
                                bottom_left: px(0.),
                                bottom_right: px(0.),
                            },
                            background: transparent_black().into(),
                            border_widths: Edges {
                                top: pad,
                                right: pad,
                                bottom: px(0.),
                                left: pad,
                            },
                            border_color: rgb(canvas_color).into(),
                            border_style: BorderStyle::Solid,
                        });
                        let inset = px(1.);
                        window.paint_quad(PaintQuad {
                            bounds: Bounds::new(
                                bounds.origin - point(inset, inset),
                                size(
                                    bounds.size.width + inset * 2.0,
                                    bounds.size.height + inset * 2.0,
                                ),
                            ),
                            corner_radii: Corners {
                                top_left: px(12.),
                                top_right: px(12.),
                                bottom_left: px(0.),
                                bottom_right: px(0.),
                            },
                            background: transparent_black().into(),
                            border_widths: Edges {
                                top: inset,
                                right: inset,
                                bottom: px(0.),
                                left: inset,
                            },
                            border_color: rgb(border_color).into(),
                            border_style: BorderStyle::Solid,
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
        })
        .when(can_refresh, |hero| {
            let refresh_tip = s.refresh_preview;
            hero.child(
                div()
                    .id(SharedString::from(format!(
                        "{}-hero-refresh",
                        props.id_prefix
                    )))
                    .absolute()
                    .top(px(10.))
                    .right(px(10.))
                    .size(px(28.))
                    .cursor_pointer()
                    .rounded_full()
                    .bg(rgba(0x00000078))
                    .hover(|style| style.bg(rgba(0x000000B0)))
                    .border_1()
                    .border_color(rgba(0xFFFFFF30))
                    .flex()
                    .items_center()
                    .justify_center()
                    .tooltip(move |window, cx| Tooltip::new(refresh_tip).build(window, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |desktop, _, window, cx| {
                        cx.stop_propagation();
                        on_hero_refresh(desktop, window, cx);
                    }))
                    .child(refresh_icon().size(px(13.)).text_color(rgb(0xFFFFFF))),
            )
        });

    let bar = div()
        .w_full()
        .h(px(46.))
        .border_t_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.canvas))
        .px(px(10.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .id(SharedString::from(format!(
                    "{}-act-connect",
                    props.id_prefix
                )))
                .h(px(30.))
                .px(px(14.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .when(can_connect, |el| {
                    el.cursor_pointer()
                        .bg(rgb(p.cta_bg))
                        .hover(move |style| style.bg(rgb(p.cta_hover)))
                        .active(move |style| style.bg(rgb(p.cta_active)))
                        .text_color(rgb(p.cta_text))
                        .on_click(cx.listener(move |desktop, _, window, cx| {
                            on_connect(desktop, window, cx);
                        }))
                })
                .when(!can_connect, |el| {
                    el.bg(rgb(p.surface))
                        .border_1()
                        .border_color(rgb(p.border))
                        .text_color(rgb(p.muted))
                        .opacity(0.6)
                })
                .child(Icon::new(IconName::ExternalLink).size(px(13.)).flex_none())
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(s.enter_desktop),
                ),
        )
        .when(has_address, |bar| {
            bar.child(
                div()
                    .id(SharedString::from(format!("{}-act-copy", props.id_prefix)))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(p.surface_hover)))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .on_click(cx.listener(move |desktop, _, window, cx| {
                        on_copy_address(desktop, window, cx);
                    }))
                    .child(
                        Icon::new(IconName::Copy)
                            .size(px(13.))
                            .flex_none()
                            .text_color(rgb(p.muted)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.ink))
                            .child(s.copy_address),
                    ),
            )
        });

    div()
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.canvas))
        .shadow_xs()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(hero)
        .child(bar)
}

pub(super) fn monitor_mark(width: f32, height: f32, tint: u32) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .child(
            div()
                .w(px(width))
                .h(px(height))
                .rounded(px(width * 0.1))
                .border_1()
                .border_color(rgb(tint)),
        )
        .child(div().w(px(width * 0.08)).h(px(height * 0.19)).bg(rgb(tint)))
        .child(div().w(px(width * 0.37)).h(px(1.)).bg(rgb(tint)))
}

#[cfg(test)]
mod tests {
    use crate::{
        i18n::{Locale, with_locale_for_test},
        metrics::SessionTelemetry,
    };

    use super::{format_bitrate_choice, quality_mode_label, quality_summary_label};

    #[test]
    fn quality_summary_and_mode_labels_format_codec_and_bitrate() {
        with_locale_for_test(Locale::En, || {
            assert_eq!(format_bitrate_choice(None), "Auto");
            assert_eq!(format_bitrate_choice(Some(80)), "80 Mbps");

            assert_eq!(quality_summary_label("HEVC", false, None), "HEVC · Auto");
            assert_eq!(
                quality_summary_label("HEVC", false, Some(80)),
                "HEVC · 80 Mbps"
            );
            assert_eq!(
                quality_summary_label("H.264", false, Some(25)),
                "H.264 · 25 Mbps"
            );
            assert_eq!(quality_summary_label("—", false, None), "Auto · Auto");
            assert_eq!(quality_summary_label("", false, Some(50)), "Auto · 50 Mbps");

            let telemetry = SessionTelemetry {
                width: 2560,
                height: 1440,
                target_fps: 120,
                codec: "HEVC",
                ..SessionTelemetry::default()
            };
            assert_eq!(quality_mode_label(&telemetry), "HEVC · 2560×1440 · 120 Hz");

            let hdr_telemetry = SessionTelemetry {
                width: 3024,
                height: 1900,
                target_fps: 120,
                codec: "AV1",
                hdr: true,
                ..SessionTelemetry::default()
            };
            assert_eq!(
                quality_mode_label(&hdr_telemetry),
                "AV1 · HDR · 3024×1900 · 120 Hz"
            );
            assert_eq!(
                quality_summary_label("AV1", true, Some(80)),
                "AV1 · HDR · 80 Mbps"
            );

            let empty_telemetry = SessionTelemetry {
                codec: "—",
                ..SessionTelemetry::default()
            };
            assert_eq!(quality_mode_label(&empty_telemetry), "Auto");
        });

        with_locale_for_test(Locale::ZhCn, || {
            assert_eq!(format_bitrate_choice(None), "自动");
            assert_eq!(quality_summary_label("HEVC", false, None), "HEVC · 自动");
            assert_eq!(quality_summary_label("—", false, None), "自动 · 自动");
            let empty_telemetry = SessionTelemetry {
                codec: "—",
                ..SessionTelemetry::default()
            };
            assert_eq!(quality_mode_label(&empty_telemetry), "自动");
        });
    }
}
