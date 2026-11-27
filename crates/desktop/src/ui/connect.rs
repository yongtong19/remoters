use gpui::{Context, Div, FontWeight, SharedString, div, prelude::*, px, rgb};
use gpui_component::{
    Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    select::Select,
};
use remoters_core::session::CodecPreference;

use crate::{Desktop, i18n, platform::display::ViewerResolution};

use super::{
    theme::{
        Palette, bitrate_options, codec_options, dynamic_range_options, fps_options,
        frame_pacing_options,
    },
    widgets::{field, muted, quality_control_row, segmented_control},
};

impl Desktop {
    pub(super) fn connect_panel(&self, _narrow: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let selected_address = self.address.read(cx).value().trim().to_string();
        let selected_host = self
            .discovered
            .iter()
            .find(|host| host.address.to_string() == selected_address);

        let form = div()
            .w_full()
            .max_w(px(460.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.ink))
                            .child(
                                selected_host
                                    .map(|host| host.host_name.clone())
                                    .unwrap_or_else(|| s.title_connect_to_device.to_string()),
                            ),
                    )
                    .when_some(selected_host, |header, host| {
                        let meta = if host.view_only {
                            format!("{} · {} · {}", host.platform, host.address, s.view_only)
                        } else {
                            format!("{} · {}", host.platform, host.address)
                        };
                        header.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .font_family("monospace")
                                .text_color(rgb(p.muted))
                                .truncate()
                                .child(meta),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(field(
                        s.host_address,
                        Input::new(&self.address)
                            .h(px(30.))
                            .text_size(px(13.))
                            .w_full()
                            .bg(rgb(p.input_bg)),
                        p,
                    ))
                    .child(field(
                        s.pairing_code,
                        Input::new(&self.code)
                            .h(px(30.))
                            .text_size(px(13.))
                            .w_full()
                            .bg(rgb(p.input_bg)),
                        p,
                    )),
            )
            .children(self.notice(p))
            .child(
                div()
                    .pt(px(4.))
                    .flex()
                    .items_center()
                    .justify_start()
                    .child(
                        Button::new("connect")
                            .primary()
                            .small()
                            .h(px(30.))
                            .px(px(14.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(s.connect_btn),
                            )
                            .on_click(
                                cx.listener(|desktop, _, window, cx| desktop.connect(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .pt(px(16.))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .child(self.advanced_stream_options("connect", p, cx)),
            );

        div().w_full().flex().flex_col().child(form)
    }

    pub(crate) fn advanced_stream_options(
        &self,
        id_prefix: &'static str,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        let open = self.advanced_options_open;
        let summary = self.advanced_options_summary(cx);

        div()
            .w_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-advanced-toggle")))
                    .w_full()
                    .cursor_pointer()
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .on_click(cx.listener(|desktop, _, _, cx| {
                        desktop.advanced_options_open = !desktop.advanced_options_open;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if open { p.ink } else { p.muted }))
                                    .child(s.advanced_options),
                            )
                            .child(
                                Icon::new(if open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(12.))
                                .text_color(rgb(p.subtle)),
                            ),
                    )
                    .when(!open, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_right()
                                .text_xs()
                                .text_color(rgb(p.subtle))
                                .truncate()
                                .child(summary),
                        )
                    }),
            )
            .when(open, |container| {
                container.child(
                    div()
                        .w_full()
                        .pt(px(14.))
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .child(field(
                            s.display_resolution,
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    Select::new(&self.viewer_resolution)
                                        .h(px(30.))
                                        .max_w(px(300.))
                                        .text_size(px(13.))
                                        .w_full()
                                        .bg(rgb(p.input_bg)),
                                )
                                .child(muted(s.display_resolution_hint, p)),
                            p,
                        ))
                        .child(field(
                            s.stream_quality,
                            self.connect_quality_block(id_prefix, p, cx),
                            p,
                        )),
                )
            })
    }

    fn advanced_options_summary(&self, cx: &Context<Self>) -> String {
        let s = i18n::tr();
        let resolution = match self
            .viewer_resolution
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(ViewerResolution::MatchLocal)
        {
            ViewerResolution::MatchLocal => s.match_this_display.to_string(),
            ViewerResolution::Fixed(spec) => format!("{}×{}", spec.width, spec.height),
            ViewerResolution::HostDefault => s.host_default.to_string(),
        };
        let codec = match self.codec_preference {
            CodecPreference::Auto => s.opt_auto,
            CodecPreference::Av1 => "AV1",
            CodecPreference::Hevc => "HEVC",
            CodecPreference::H264 => "H.264",
        };
        let mut parts = vec![resolution, codec.to_string()];
        if self.hdr_enabled {
            parts.push("HDR".to_string());
        }
        if let Some(fps) = self.fps_cap {
            parts.push(format!("{fps} Hz"));
        }
        if let Some(mbps) = self.bitrate_mbps {
            parts.push(format!("{mbps} Mbps"));
        }
        parts.join(" · ")
    }

    fn connect_quality_block(
        &self,
        id_prefix: &'static str,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        let codecs = codec_options();
        let dynamic_ranges = dynamic_range_options();
        let fps = fps_options();
        let bitrates = bitrate_options();
        let pacings = frame_pacing_options();
        let (codec_id, hdr_id, fps_id, bitrate_id, pacing_id) = if id_prefix == "device" {
            (
                "device-codec",
                "device-hdr",
                "device-fps",
                "device-bitrate",
                "device-pacing",
            )
        } else {
            (
                "connect-codec",
                "connect-hdr",
                "connect-fps",
                "connect-bitrate",
                "connect-pacing",
            )
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(quality_control_row(
                s.codec,
                segmented_control(
                    codec_id,
                    &codecs,
                    self.codec_preference,
                    false,
                    p,
                    |desktop, next, _, cx| {
                        desktop.codec_preference = next;
                        cx.notify();
                    },
                    cx,
                ),
                p,
            ))
            .child(quality_control_row(
                s.dynamic_range,
                segmented_control(
                    hdr_id,
                    &dynamic_ranges,
                    self.hdr_enabled,
                    false,
                    p,
                    |desktop, next, _, cx| {
                        desktop.hdr_enabled = next;
                        cx.notify();
                    },
                    cx,
                ),
                p,
            ))
            .child(quality_control_row(
                s.frame_rate,
                segmented_control(
                    fps_id,
                    &fps,
                    self.fps_cap,
                    false,
                    p,
                    |desktop, next, _, cx| {
                        desktop.fps_cap = next;
                        cx.notify();
                    },
                    cx,
                ),
                p,
            ))
            .child(quality_control_row(
                s.bitrate,
                segmented_control(
                    bitrate_id,
                    &bitrates,
                    self.bitrate_mbps,
                    false,
                    p,
                    |desktop, next, _, cx| {
                        desktop.bitrate_mbps = next;
                        cx.notify();
                    },
                    cx,
                ),
                p,
            ))
            .child(quality_control_row(
                s.frame_pacing,
                segmented_control(
                    pacing_id,
                    &pacings,
                    self.frame_pacing,
                    false,
                    p,
                    |desktop, next, _, cx| {
                        desktop.frame_pacing = next;
                        cx.notify();
                    },
                    cx,
                ),
                p,
            ))
    }
}
