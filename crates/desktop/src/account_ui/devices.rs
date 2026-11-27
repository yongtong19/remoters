use gpui::{ClipboardItem, Context, Div, FontWeight, div, prelude::*, px, rgb, rgba};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
};
use remoters_core::account::DeviceRecord;

use crate::{
    Desktop, i18n,
    ui::{Palette, muted, refresh_icon},
};

use super::{
    helpers::{connect_disabled_reason, device_can_connect, device_status_label},
    state::AccountSelection,
};

impl Desktop {
    pub fn render_account_workspace(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        match &self.account.selection {
            AccountSelection::Auth => self.account_auth_panel(p, cx),
            AccountSelection::Device(_) => {
                if let Some(device) = self.account.selected_device() {
                    self.account_device_panel(device, p, cx)
                } else {
                    div()
                        .w_full()
                        .max_w(px(440.))
                        .mx_auto()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.ink))
                                .child(s.device_no_longer_listed),
                        )
                        .child(muted(s.device_no_longer_listed_hint, p))
                }
            }
            AccountSelection::None => unreachable!(),
        }
    }

    fn account_device_panel(
        &self,
        device: &DeviceRecord,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        let is_this_device = device.device_id == self.account.local_device_id();
        let status_label = device_status_label(device);
        let can_connect = device_can_connect(device);
        let disabled_reason = connect_disabled_reason(device);
        let raw_address = device
            .host_address
            .as_deref()
            .map(str::trim)
            .filter(|addr| !addr.is_empty());
        let has_address = raw_address.is_some();
        let address_display = raw_address.unwrap_or(s.no_address_reported).to_owned();
        let address_to_copy = address_display.clone();

        let status_dot_color = if device.online { p.online } else { p.subtle };
        let status_text_color = if device.sharing && device.online {
            p.online
        } else if device.online {
            p.muted
        } else {
            p.subtle
        };

        let mut meta_parts = vec![format!("{} · {}", device.platform, address_display)];
        if is_this_device {
            meta_parts.push(s.this_device.to_owned());
        }
        if device.sharing && device.view_only {
            meta_parts.push(s.view_only.to_owned());
        }
        let meta_line = meta_parts.join(" · ");

        let display_info = device.sharing.then(|| {
            let trimmed = device.display_label.trim();
            if trimmed.is_empty() {
                s.active_sharing_session.to_owned()
            } else {
                device.display_label.clone()
            }
        });

        let device_for_connect = device.clone();
        let device_id_for_remove = device.device_id.clone();

        let remove_style = ButtonCustomVariant::new(cx)
            .color(rgba(0x00000000).into())
            .foreground(rgb(p.muted).into())
            .hover(rgb(p.danger_light).into())
            .active(rgb(p.danger_light).into());

        let block = div()
            .w_full()
            .max_w(px(440.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(22.))
                                    .line_height(px(28.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .truncate()
                                    .child(device.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div().size(px(6.)).rounded_full().bg(rgb(status_dot_color)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(status_text_color))
                                            .child(status_label),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("account-device-copy-address")
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .font_family("monospace")
                            .text_color(rgb(p.muted))
                            .truncate()
                            .when(has_address, |el| {
                                el.cursor_pointer()
                                    .hover(move |style| style.text_color(rgb(p.ink)))
                                    .on_click(cx.listener(move |desktop, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            address_to_copy.clone(),
                                        ));
                                        desktop.status = Some((s.address_copied.into(), false));
                                        cx.notify();
                                    }))
                            })
                            .child(meta_line),
                    )
                    .when_some(display_info, |col, info| {
                        col.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .truncate()
                                .child(info),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Button::new("account-device-connect")
                            .primary()
                            .small()
                            .h(px(30.))
                            .px(px(14.))
                            .disabled(!can_connect)
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(s.connect_btn),
                            )
                            .on_click(cx.listener(move |desktop, _, window, cx| {
                                desktop.connect_to_account_device(&device_for_connect, window, cx);
                            })),
                    )
                    .child(
                        Button::new("account-device-remove")
                            .custom(remove_style)
                            .small()
                            .h(px(30.))
                            .child(div().text_size(px(13.)).child(s.remove))
                            .on_click(cx.listener(move |desktop, _, _, cx| {
                                desktop
                                    .account
                                    .runtime
                                    .delete_device(device_id_for_remove.clone());
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("my-device-refresh")
                            .ghost()
                            .small()
                            .icon(refresh_icon())
                            .tooltip(s.refresh_my_devices)
                            .on_click(cx.listener(|desktop, _, _, _| {
                                desktop.account.runtime.refresh_devices();
                            })),
                    ),
            )
            .when_some(disabled_reason, |col, reason| col.child(muted(reason, p)))
            .children(self.notice(p))
            .when(!is_this_device || device.sharing, |col| {
                col.child(
                    div()
                        .pt(px(16.))
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(self.advanced_stream_options("device", p, cx)),
                )
            });

        div().w_full().flex().flex_col().child(block)
    }
}
