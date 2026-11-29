use gpui::{ClipboardItem, Context, Div, FontWeight, div, prelude::*, px, rgb, rgba};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
};
use remoters_core::account::DeviceRecord;

use crate::{
    Desktop, i18n,
    ui::{
        Palette, PreviewCardProps, muted, os_icon, power_icon, refresh_icon, screen_preview_card,
    },
};

use super::{
    helpers::{
        connect_disabled_reason, device_can_connect, device_group_label, device_owner_label,
        device_status_label, is_shared_device,
    },
    state::AccountSelection,
};

impl Desktop {
    pub fn render_account_workspace(
        &self,
        narrow: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        match &self.account.selection {
            AccountSelection::Auth => self.account_auth_panel(p, cx),
            AccountSelection::Device(_) => {
                if let Some(device) = self.account.selected_device() {
                    self.account_device_panel(device, narrow, p, cx)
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
        narrow: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        let is_this_device = device.device_id == self.account.local_device_id();
        let shared = is_shared_device(device);
        let group_label = device_group_label(device).map(ToOwned::to_owned);
        let owner_label = device_owner_label(device);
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
            p.ink
        } else if device.online {
            p.muted
        } else {
            p.subtle
        };

        let mut meta_parts = vec![format!("{} · {}", device.platform, address_display)];
        if is_this_device {
            meta_parts.push(s.this_device.to_owned());
        }
        if let Some(owner) = owner_label {
            meta_parts.push(format!("{} {owner}", s.shared_by_prefix));
        }
        if device.sharing && device.view_only {
            meta_parts.push(s.view_only.to_owned());
        }
        if let Some(metrics) = device.metrics.as_ref()
            && let Some(encoder) = metrics.encoder.as_deref().filter(|e| !e.trim().is_empty())
        {
            meta_parts.push(encoder.to_owned());
        }
        let meta_line = meta_parts.join(" · ");

        let display_info = if device.sharing {
            let trimmed = device.display_label.trim();
            if trimmed.is_empty() {
                s.active_sharing_session.to_owned()
            } else {
                device.display_label.clone()
            }
        } else {
            String::new()
        };

        let preview = self.previews.get(&device.device_id);
        let device_for_connect = device.clone();
        let device_for_sidecar = device.clone();
        let device_id_for_refresh = device.device_id.clone();
        let addr_for_refresh = device.host_address.clone();
        let code_for_refresh = device.pairing_code.clone();
        let address_for_bar = address_to_copy;
        let device_id_for_arm = device.device_id.clone();
        let device_id_for_remove = device.device_id.clone();
        let confirming_remove =
            self.account.pending_remove_device_id.as_deref() == Some(device.device_id.as_str());
        let wol_mac = (!device.online)
            .then(|| {
                device
                    .mac_address
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(ToOwned::to_owned)
            })
            .flatten();
        let wol_busy =
            self.account.wol_busy_device_id.as_deref() == Some(device.device_id.as_str());
        let wol_feedback = self
            .account
            .wol_feedback
            .as_ref()
            .filter(|(id, _, _)| id == &device.device_id)
            .map(|(_, msg, is_err)| (msg.clone(), *is_err));
        let device_id_for_wol = device.device_id.clone();

        let remove_style = ButtonCustomVariant::new(cx)
            .color(rgba(0x00000000).into())
            .foreground(rgb(p.muted).into())
            .hover(rgb(p.danger_light).into())
            .active(rgb(p.danger_light).into());

        let block = div()
            .w_full()
            .max_w(px(640.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                os_icon(&device.platform)
                                    .size(px(18.))
                                    .flex_none()
                                    .text_color(rgb(p.muted)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(20.))
                                    .line_height(px(26.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .truncate()
                                    .child(device.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(22.))
                                    .px(px(8.))
                                    .rounded_full()
                                    .bg(rgb(p.surface))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(
                                        div().size(px(6.)).rounded_full().bg(rgb(status_dot_color)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(status_text_color))
                                            .child(status_label),
                                    ),
                            )
                            .when_some(group_label, |hdr, group| {
                                hdr.child(
                                    div()
                                        .flex_none()
                                        .h(px(22.))
                                        .px(px(8.))
                                        .rounded_full()
                                        .bg(rgb(p.surface))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.muted))
                                        .child(group),
                                )
                            })
                            .when(shared, |hdr| {
                                hdr.child(
                                    div()
                                        .flex_none()
                                        .h(px(22.))
                                        .px(px(8.))
                                        .rounded_full()
                                        .bg(rgb(p.surface))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.muted))
                                        .child(if device.view_only {
                                            s.view_only
                                        } else {
                                            s.shared_badge
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .when(can_connect && !is_this_device, |actions| {
                                actions.child(
                                    Button::new("my-device-sidecar")
                                        .ghost()
                                        .small()
                                        .h(px(26.))
                                        .px(px(8.))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(p.muted))
                                                .child(s.sidecar_quick_btn),
                                        )
                                        .on_click(cx.listener(move |desktop, _, window, cx| {
                                            desktop.start_sidecar_for_account_device(
                                                &device_for_sidecar,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new("my-device-refresh")
                                    .ghost()
                                    .small()
                                    .icon(refresh_icon())
                                    .tooltip(s.refresh_my_devices)
                                    .on_click(cx.listener(|desktop, _, _, _| {
                                        desktop.account.runtime.refresh_devices();
                                    })),
                            )
                            .when(!shared, |actions| {
                                actions
                                    .child(div().w(px(1.)).h(px(16.)).bg(rgb(p.border)))
                                    .child(if confirming_remove {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(
                                                Button::new("account-device-remove-confirm")
                                                    .danger()
                                                    .small()
                                                    .h(px(26.))
                                                    .px(px(8.))
                                                    .child(div().text_xs().child(s.confirm_remove))
                                                    .on_click(cx.listener(
                                                        move |desktop, _, _, cx| {
                                                            desktop
                                                                .account
                                                                .pending_remove_device_id = None;
                                                            desktop.account.runtime.delete_device(
                                                                device_id_for_remove.clone(),
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("account-device-remove-cancel")
                                                    .ghost()
                                                    .small()
                                                    .h(px(26.))
                                                    .px(px(6.))
                                                    .child(div().text_xs().child(s.cancel))
                                                    .on_click(cx.listener(|desktop, _, _, cx| {
                                                        desktop.account.pending_remove_device_id =
                                                            None;
                                                        cx.notify();
                                                    })),
                                            )
                                            .into_any_element()
                                    } else {
                                        Button::new("account-device-remove")
                                            .custom(remove_style)
                                            .small()
                                            .h(px(26.))
                                            .child(div().text_xs().child(s.remove))
                                            .on_click(cx.listener(move |desktop, _, _, cx| {
                                                desktop.account.pending_remove_device_id =
                                                    Some(device_id_for_arm.clone());
                                                cx.notify();
                                            }))
                                            .into_any_element()
                                    })
                            }),
                    ),
            )
            .child(screen_preview_card(
                PreviewCardProps {
                    id_prefix: "device",
                    height: if narrow { 220. } else { 296. },
                    platform: &device.platform,
                    subtitle: &display_info,
                    can_connect,
                    has_address,
                    can_refresh_preview: can_connect,
                    disabled_reason: disabled_reason.as_deref(),
                    preview,
                },
                p,
                move |desktop, window, cx| {
                    desktop.connect_to_account_device(&device_for_connect, window, cx);
                },
                move |desktop, _, cx| {
                    desktop.ensure_device_preview(
                        &device_id_for_refresh,
                        addr_for_refresh.as_deref(),
                        code_for_refresh.as_deref(),
                        true,
                    );
                    cx.notify();
                },
                move |desktop, _, cx| {
                    if has_address {
                        cx.write_to_clipboard(ClipboardItem::new_string(address_for_bar.clone()));
                        desktop.status = Some((s.address_copied.into(), false));
                        cx.notify();
                    }
                },
                cx,
            ))
            .when_some(wol_mac, |col, mac| {
                let mac_for_click = mac.clone();
                let dev_id_for_click = device_id_for_wol.clone();
                let wake_btn_style = ButtonCustomVariant::new(cx)
                    .color(rgb(p.cta_bg).into())
                    .foreground(rgb(p.cta_text).into())
                    .hover(rgb(p.cta_hover).into())
                    .active(rgb(p.cta_active).into());
                col.child(
                    div()
                        .w_full()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.surface))
                        .px(px(12.))
                        .py(px(10.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            power_icon()
                                                .size(px(15.))
                                                .flex_none()
                                                .text_color(rgb(p.muted)),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .flex()
                                                .flex_col()
                                                .gap(px(1.))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(p.ink))
                                                        .child(s.wake_on_lan),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .font_family("monospace")
                                                        .text_color(rgb(p.subtle))
                                                        .truncate()
                                                        .child(mac),
                                                ),
                                        ),
                                )
                                .child(
                                    Button::new("account-device-wake")
                                        .custom(wake_btn_style)
                                        .small()
                                        .h(px(28.))
                                        .px(px(12.))
                                        .disabled(wol_busy)
                                        .icon(power_icon())
                                        .label(if wol_busy {
                                            s.waking_device
                                        } else {
                                            s.wake_device
                                        })
                                        .on_click(cx.listener(move |desktop, _, _, cx| {
                                            let wake = desktop.wake.clone();
                                            desktop.account.wake_device(
                                                dev_id_for_click.clone(),
                                                mac_for_click.clone(),
                                                wake,
                                            );
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when_some(wol_feedback, |card, (msg, is_err)| {
                            card.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .pt(px(2.))
                                    .border_t_1()
                                    .border_color(rgb(p.border))
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(rgb(if is_err { p.danger } else { p.online })),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .text_xs()
                                            .text_color(rgb(if is_err {
                                                p.danger
                                            } else {
                                                p.muted
                                            }))
                                            .child(msg),
                                    ),
                            )
                        }),
                )
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .font_family("monospace")
                    .text_color(rgb(p.muted))
                    .truncate()
                    .child(if display_info.is_empty() {
                        meta_line
                    } else {
                        format!("{meta_line} · {display_info}")
                    }),
            )
            .children(self.notice(p))
            .when(!is_this_device || device.sharing, |col| {
                col.child(
                    div()
                        .pt(px(12.))
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(self.advanced_stream_options("device", p, cx)),
                )
            });

        div().w_full().flex().flex_col().child(block)
    }
}
