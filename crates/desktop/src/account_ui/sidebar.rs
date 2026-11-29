use gpui::{AnyElement, Context, Div, FontWeight, div, prelude::*, px, rgb, rgba};
use gpui_component::{
    Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
};
use remoters_core::account::DeviceRecord;

use crate::{
    Desktop, Role,
    ui::{Palette, os_icon, refresh_icon},
};

use super::{
    helpers::{device_group_label, is_shared_device, partition_owned_and_shared_devices},
    state::AccountSelection,
};

impl Desktop {
    pub fn account_sidebar_section(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = crate::i18n::tr();
        let signed_in = self.account.user.is_some();
        let online_count = self.account.devices.iter().filter(|d| d.online).count();
        let total_count = self.account.devices.len();
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .px(px(10.))
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.subtle))
                                    .child(s.my_devices),
                            )
                            .when(signed_in && total_count > 0, |hdr| {
                                hdr.child(
                                    div()
                                        .text_size(px(10.))
                                        .font_family("monospace")
                                        .text_color(rgb(p.subtle))
                                        .child(format!("{online_count}/{total_count}")),
                                )
                            }),
                    )
                    .when(signed_in, |header| {
                        header.child(
                            Button::new("my-devices-refresh")
                                .ghost()
                                .xsmall()
                                .icon(refresh_icon())
                                .tooltip(s.refresh_my_devices)
                                .on_click(cx.listener(|desktop, _, _, _| {
                                    desktop.account.runtime.refresh_devices();
                                })),
                        )
                    }),
            )
            .child(if !signed_in {
                let selected = matches!(self.account.selection, AccountSelection::Auth);
                div()
                    .id("sidebar-sign-in-sync")
                    .w_full()
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(6.))
                    .bg(rgb(if selected {
                        p.surface_active
                    } else {
                        p.sidebar
                    }))
                    .hover(move |style| {
                        style.bg(rgb(if selected {
                            p.surface_active
                        } else {
                            p.surface_hover
                        }))
                    })
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        if desktop.idle() {
                            desktop.account.open_auth(window, cx);
                            cx.notify();
                        }
                    }))
                    .child(
                        Icon::new(IconName::User)
                            .size(px(13.))
                            .flex_none()
                            .text_color(rgb(if selected { p.ink } else { p.muted })),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_size(px(13.))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(rgb(if selected { p.ink } else { p.muted }))
                            .truncate()
                            .child(s.sign_in_to_sync),
                    )
                    .into_any_element()
            } else if self.account.devices.is_empty() {
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_xs()
                    .text_color(rgb(p.subtle))
                    .child(s.syncing_devices)
                    .into_any_element()
            } else {
                let (owned, shared) = partition_owned_and_shared_devices(&self.account.devices);
                let mut rows: Vec<AnyElement> = Vec::with_capacity(
                    self.account.devices.len() + usize::from(!shared.is_empty()),
                );
                let mut row_idx = 0usize;
                for device in owned {
                    rows.push(self.account_device_row(row_idx, device, p, cx));
                    row_idx += 1;
                }
                if !shared.is_empty() {
                    rows.push(
                        div()
                            .px(px(10.))
                            .pt(px(8.))
                            .pb(px(2.))
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.subtle))
                            .child(s.shared_devices)
                            .into_any_element(),
                    );
                    for device in shared {
                        rows.push(self.account_device_row(row_idx, device, p, cx));
                        row_idx += 1;
                    }
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(rows)
                    .into_any_element()
            })
    }

    fn account_device_row(
        &self,
        index: usize,
        device: &DeviceRecord,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = crate::i18n::tr();
        let selected = matches!(
            &self.account.selection,
            AccountSelection::Device(id) if id == &device.device_id
        );
        let device_id = device.device_id.clone();
        let host_address = device.host_address.clone();
        let pairing_code = device.pairing_code.clone();
        let shared = is_shared_device(device);
        let group = device_group_label(device).map(ToOwned::to_owned);
        let badge_text = if shared && device.view_only {
            Some(s.view_only)
        } else if shared {
            Some(s.shared_badge)
        } else {
            None
        };
        let icon_color = if selected {
            p.ink
        } else if device.online {
            p.muted
        } else {
            p.subtle
        };

        div()
            .id(("my-device-row", index))
            .w_full()
            .cursor_pointer()
            .rounded(px(7.))
            .border_1()
            .border_color(if selected {
                rgb(p.border).into()
            } else {
                rgba(0x00000000)
            })
            .px(px(10.))
            .py(px(6.5))
            .bg(rgb(if selected {
                p.surface_active
            } else {
                p.sidebar
            }))
            .hover(move |style| {
                style.bg(rgb(if selected {
                    p.surface_active
                } else {
                    p.surface_hover
                }))
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .on_click(cx.listener(move |desktop, _, _, cx| {
                if desktop.idle() {
                    desktop.role = Role::Connect;
                    desktop.account.selection = AccountSelection::Device(device_id.clone());
                    desktop.status = None;
                    desktop.ensure_device_preview(
                        &device_id,
                        host_address.as_deref(),
                        pairing_code.as_deref(),
                        false,
                    );
                    cx.notify();
                }
            }))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(
                        os_icon(&device.platform)
                            .size(px(15.))
                            .flex_none()
                            .text_color(rgb(icon_color)),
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
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(rgb(if selected || device.online {
                                        p.ink
                                    } else {
                                        p.muted
                                    }))
                                    .truncate()
                                    .child(device.name.clone()),
                            )
                            .when_some(group, |col, group_label| {
                                col.child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(10.))
                                        .text_color(rgb(p.subtle))
                                        .truncate()
                                        .child(group_label),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .when_some(badge_text, |right, label| {
                        right.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(rgb(p.surface))
                                .border_1()
                                .border_color(rgb(p.border))
                                .text_size(px(9.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                    })
                    .child(
                        div()
                            .size(px(6.))
                            .flex_none()
                            .rounded_full()
                            .bg(rgb(if device.online { p.online } else { p.subtle }))
                            .when(!device.online, |dot| dot.opacity(0.45)),
                    ),
            )
            .into_any_element()
    }

    pub fn account_sidebar_footer(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = crate::i18n::tr();
        let idle = self.idle();
        if let Some(user) = &self.account.user {
            div()
                .mt_auto()
                .pt(px(10.))
                .border_t_1()
                .border_color(rgb(p.border))
                .px(px(6.))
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
                        .gap(px(8.))
                        .child(
                            Icon::new(IconName::User)
                                .size(px(13.))
                                .flex_none()
                                .text_color(rgb(p.muted)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .truncate()
                                .child(format!("@{}", user.username)),
                        ),
                )
                .child(
                    div()
                        .id("sidebar-sign-out")
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .when(idle, |el| {
                            el.cursor_pointer()
                                .hover(move |style| style.text_color(rgb(p.ink)))
                        })
                        .when(!idle, |el| el.opacity(0.5))
                        .on_click(cx.listener(|desktop, _, _, cx| {
                            if desktop.idle() {
                                desktop.account.runtime.sign_out();
                                cx.notify();
                            }
                        }))
                        .child(s.sign_out),
                )
        } else {
            let selected = matches!(self.account.selection, AccountSelection::Auth);
            div()
                .mt_auto()
                .pt(px(10.))
                .border_t_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .id("sidebar-account-footer")
                        .w_full()
                        .cursor_pointer()
                        .rounded(px(6.))
                        .px(px(10.))
                        .py(px(6.))
                        .bg(rgb(if selected {
                            p.surface_active
                        } else {
                            p.sidebar
                        }))
                        .hover(move |style| {
                            style.bg(rgb(if selected {
                                p.surface_active
                            } else {
                                p.surface_hover
                            }))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .on_click(cx.listener(|desktop, _, window, cx| {
                            if desktop.idle() {
                                desktop.account.open_auth(window, cx);
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if selected { p.ink } else { p.muted }))
                                .truncate()
                                .child(s.account),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.ink))
                                .child(s.sign_in),
                        ),
                )
        }
    }
}
