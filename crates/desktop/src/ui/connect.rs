use gpui::{
    ClipboardItem, Context, Div, FontWeight, SharedString, Stateful, div, prelude::*, px, rgb,
    rgba,
};
use gpui_component::{
    Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    input::Input,
    select::Select,
};
use remoters_core::{network::Pairing, session::CodecPreference};

use crate::{Desktop, i18n, platform::display::ViewerResolution};

use super::{
    theme::{
        Palette, bitrate_options, clipboard_paste_icon, codec_options, dynamic_range_options,
        fps_options, frame_pacing_options, os_icon, qr_code_icon, upload_icon,
    },
    widgets::{
        PreviewCardProps, field, muted, quality_control_row, screen_preview_card, segmented_control,
    },
};

impl Desktop {
    pub(super) fn connect_panel(
        &self,
        narrow: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let s = i18n::tr();
        let selected_address = self.address.read(cx).value().trim().to_string();
        let entered_code = self.code.read(cx).value().trim().to_string();
        let selected_host = self
            .discovered
            .iter()
            .find(|host| host.address.to_string() == selected_address);
        let pairing_ready = Pairing::parse(&entered_code).is_ok();
        let host_preview = selected_host.and_then(|host| {
            let addr = host.address.to_string();
            self.previews.get(&addr).or_else(|| {
                self.account
                    .devices
                    .iter()
                    .find(|dev| {
                        dev.host_address
                            .as_deref()
                            .and_then(|raw| remoters_core::network::endpoint(raw).ok())
                            .is_some_and(|ep| ep == host.address)
                    })
                    .and_then(|dev| self.previews.get(&dev.device_id))
            })
        });
        let code_for_preview = entered_code.clone();
        let addr_for_preview = selected_address.clone();
        let addr_for_copy = selected_address.clone();

        let form = div()
            .w_full()
            .max_w(px(if selected_host.is_some() { 560. } else { 460. }))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .when_some(selected_host, |row, host| {
                                row.child(
                                    os_icon(&host.platform)
                                        .size(px(17.))
                                        .flex_none()
                                        .text_color(rgb(p.muted)),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .truncate()
                                    .child(
                                        selected_host
                                            .map(|host| host.host_name.clone())
                                            .unwrap_or_else(|| {
                                                s.title_connect_to_device.to_string()
                                            }),
                                    ),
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
            .when_some(selected_host, |col, host| {
                let disabled_reason = if !pairing_ready {
                    Some(s.pairing_code_placeholder)
                } else {
                    None
                };
                let refresh_addr = addr_for_preview.clone();
                let refresh_code = code_for_preview.clone();
                let copy_addr = addr_for_copy.clone();
                col.child(screen_preview_card(
                    PreviewCardProps {
                        id_prefix: "connect",
                        height: if narrow { 180. } else { 220. },
                        platform: &host.platform,
                        subtitle: &host.display_label,
                        can_connect: pairing_ready,
                        has_address: !copy_addr.is_empty(),
                        can_refresh_preview: !refresh_code.is_empty(),
                        disabled_reason,
                        preview: host_preview,
                    },
                    p,
                    |desktop, window, cx| desktop.connect(window, cx),
                    move |desktop, _, cx| {
                        desktop.ensure_device_preview(
                            &refresh_addr,
                            Some(&refresh_addr),
                            Some(&refresh_code),
                            true,
                        );
                        cx.notify();
                    },
                    move |desktop, _, cx| {
                        if !copy_addr.is_empty() {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_addr.clone()));
                            desktop.status = Some((s.address_copied.into(), false));
                            cx.notify();
                        }
                    },
                    cx,
                ))
            })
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
                    ))
                    .child(
                        div()
                            .id("connect-qr-drop-zone")
                            .w_full()
                            .p(px(10.))
                            .rounded(px(8.))
                            .bg(rgb(p.input_bg))
                            .border_1()
                            .border_color(rgb(p.border))
                            .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| {
                                style.border_color(rgb(p.cta_bg)).bg(rgb(p.surface))
                            })
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        qr_code_icon()
                                            .size(px(15.))
                                            .flex_none()
                                            .text_color(rgb(p.muted)),
                                    )
                                    .child(
                                        Button::new("connect-paste-qr")
                                            .small()
                                            .h(px(28.))
                                            .px(px(10.))
                                            .icon(clipboard_paste_icon())
                                            .label(s.paste_qr_code)
                                            .on_click(cx.listener(|desktop, _, window, cx| {
                                                desktop.paste_qr_from_clipboard(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("connect-upload-qr")
                                            .small()
                                            .h(px(28.))
                                            .px(px(10.))
                                            .icon(upload_icon())
                                            .label(s.upload_qr_image)
                                            .on_click(cx.listener(|desktop, _, window, cx| {
                                                desktop.upload_qr_image(window, cx);
                                            })),
                                    ),
                            )
                            .child(muted(s.qr_drop_hint, p)),
                    ),
            )
            .children(self.notice(p))
            .child(
                div()
                    .pt(px(4.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_start()
                    .gap(px(8.))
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
                    )
                    .child(
                        Button::new("connect-sidecar")
                            .ghost()
                            .small()
                            .h(px(30.))
                            .px(px(12.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.muted))
                                    .child(s.sidecar_quick_btn),
                            )
                            .on_click(cx.listener(|desktop, _, window, cx| {
                                desktop.start_sidecar_from_connect(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .pt(px(16.))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .child(self.advanced_stream_options("connect", p, cx)),
            );

        div()
            .id("connect-panel")
            .w_full()
            .min_h_full()
            .rounded(px(10.))
            .border_2()
            .border_color(rgba(0x00000000))
            .drag_over::<gpui::ExternalPaths>(move |style, _, _, _| {
                style.border_color(rgb(p.cta_bg))
            })
            .on_drop(cx.listener(|desktop, paths: &gpui::ExternalPaths, window, cx| {
                desktop.drop_qr_files(paths, window, cx);
            }))
            .flex()
            .flex_col()
            .child(form)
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
