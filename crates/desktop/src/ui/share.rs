use gpui::{ClipboardItem, Context, Div, FontWeight, div, prelude::*, px, rgb};
#[cfg(target_os = "macos")]
use gpui_component::Disableable;
use gpui_component::{
    IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    input::Input,
    select::Select,
};

use crate::{Desktop, i18n, platform::display::DisplaySource, sharing::HostControlMode};

use super::{
    theme::{Palette, refresh_icon},
    widgets::{field, muted, segmented_control},
};

impl Desktop {
    pub(super) fn share_panel(&self, narrow: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let virtual_selected =
            self.display.read(cx).selected_value().copied() == Some(DisplaySource::Virtual);
        let form = div()
            .w_full()
            .max_w(px(380.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.ink))
                    .child(s.title_share_this_device),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .when(narrow, |fields| fields.flex_col())
                    .child(field(
                        s.local_or_vpn_ip,
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Select::new(&self.local_ip)
                                    .h(px(30.))
                                    .text_size(px(13.))
                                    .flex_1()
                                    .min_w_0()
                                    .bg(rgb(p.input_bg)),
                            )
                            .child(
                                Button::new("refresh")
                                    .ghost()
                                    .small()
                                    .icon(refresh_icon())
                                    .tooltip(s.refresh)
                                    .on_click(cx.listener(|desktop, _, window, cx| {
                                        desktop.refresh_addresses(window, cx)
                                    })),
                            ),
                        p,
                    ))
                    .child(
                        div().w(px(80.)).flex_none().child(field(
                            s.port,
                            Input::new(&self.port)
                                .h(px(30.))
                                .text_size(px(13.))
                                .w_full()
                                .bg(rgb(p.input_bg)),
                            p,
                        )),
                    ),
            )
            .child(field(
                s.display,
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div().flex_1().min_w_0().child(
                            Select::new(&self.display)
                                .h(px(30.))
                                .text_size(px(13.))
                                .w_full()
                                .bg(rgb(p.input_bg)),
                        ),
                    )
                    .child(
                        Button::new("refresh-displays")
                            .ghost()
                            .small()
                            .flex_none()
                            .icon(refresh_icon())
                            .tooltip(s.refresh)
                            .on_click(cx.listener(|desktop, _, window, cx| {
                                desktop.refresh_displays(window, cx)
                            })),
                    ),
                p,
            ))
            .when(virtual_selected, |form| {
                let hint = if cfg!(target_os = "windows") {
                    s.virtual_resolution_hint_win
                } else {
                    s.virtual_resolution_hint
                };
                form.child(field(
                    s.virtual_resolution,
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            Select::new(&self.virtual_resolution)
                                .h(px(30.))
                                .text_size(px(13.))
                                .w_full()
                                .bg(rgb(p.input_bg)),
                        )
                        .child(muted(hint, p)),
                    p,
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        Checkbox::new("view-only")
                            .checked(self.view_only)
                            .label(s.view_only)
                            .on_click(cx.listener(|desktop, value, _, cx| {
                                desktop.view_only = *value;
                                cx.notify();
                            })),
                    )
                    .child(muted(s.view_only_hint, p).ml(px(23.))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        Checkbox::new("privacy-screen")
                            .checked(self.privacy_screen)
                            .label(s.privacy_screen)
                            .on_click(cx.listener(|desktop, value, _, cx| {
                                desktop.set_privacy_screen(*value, cx);
                            })),
                    )
                    .child(muted(s.privacy_screen_hint, p).ml(px(23.))),
            )
            .when(!self.view_only, |form| {
                let modes = [
                    (s.control_collaborative, HostControlMode::Collaborative),
                    (s.control_single, HostControlMode::SingleController),
                ];
                form.child(field(
                    s.multi_control_mode,
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(segmented_control(
                            "host-control-mode",
                            &modes,
                            self.host_control_mode,
                            false,
                            p,
                            |desktop, next, _, cx| {
                                desktop.host_control_mode = next;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(muted(s.control_mode_hint, p)),
                    p,
                ))
            })
            .children(self.notice(p))
            .child(
                div()
                    .pt(px(4.))
                    .flex()
                    .items_center()
                    .justify_start()
                    .child(
                        Button::new("start-sharing")
                            .primary()
                            .small()
                            .h(px(30.))
                            .px(px(14.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(s.start_sharing),
                            )
                            .on_click(cx.listener(|desktop, _, _, cx| desktop.share(cx))),
                    ),
            );
        #[cfg(target_os = "macos")]
        let form = form.child(self.macos_service_card(p, cx));
        div().w_full().flex().flex_col().child(form)
    }

    #[cfg(target_os = "macos")]
    fn macos_service_card(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let busy = self.macos_service_busy;
        let (status_badge, primary_label, uninstall_visible) = match self.macos_service_status {
            crate::macos_service::MacosServiceStatus::NotInstalled => {
                (None, s.macos_service_install, false)
            }
            crate::macos_service::MacosServiceStatus::Installed { running } => (
                Some((
                    running,
                    if running {
                        s.macos_service_running
                    } else {
                        s.macos_service_installed
                    },
                )),
                s.macos_service_update,
                true,
            ),
        };
        div()
            .p(px(12.))
            .rounded(px(8.))
            .bg(rgb(p.input_bg))
            .border_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.ink))
                            .child(s.macos_service_title),
                    )
                    .when_some(status_badge, |row, (running, label)| {
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().size(px(6.)).rounded_full().bg(rgb(if running {
                                    p.online
                                } else {
                                    p.subtle
                                })))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(if running {
                                            p.online
                                        } else {
                                            p.muted
                                        }))
                                        .child(label),
                                ),
                        )
                    }),
            )
            .child(muted(s.macos_service_hint, p))
            .child(
                div()
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Button::new("macos-install-service")
                            .small()
                            .h(px(28.))
                            .px(px(12.))
                            .disabled(busy)
                            .when(busy, |btn| btn.icon(IconName::LoaderCircle))
                            .label(if busy {
                                s.macos_service_working
                            } else {
                                primary_label
                            })
                            .on_click(cx.listener(|desktop, _, _, cx| {
                                desktop.install_macos_service(cx);
                            })),
                    )
                    .when(uninstall_visible, |row| {
                        row.child(
                            Button::new("macos-uninstall-service")
                                .ghost()
                                .small()
                                .h(px(28.))
                                .px(px(10.))
                                .disabled(busy)
                                .label(s.macos_service_uninstall)
                                .on_click(cx.listener(|desktop, _, _, cx| {
                                    desktop.uninstall_macos_service(cx);
                                })),
                        )
                    }),
            )
    }

    pub(super) fn invitation(&self, _narrow: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let sharing = self.sharing.as_ref().expect("active sharing panel");
        let address = sharing.host.address.to_string();
        let code = if self.reveal {
            sharing
                .host
                .code
                .as_bytes()
                .chunks(28)
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            "•••• •••• •••• ••••".to_string()
        };
        let peer_count = sharing.peers.len();
        let connected = peer_count > 0;
        let status_text = if connected {
            i18n::fmt_connected_devices(peer_count)
        } else {
            s.waiting_for_guest.to_string()
        };
        let connected_ips: Vec<String> = sharing
            .peers
            .iter()
            .map(|peer| {
                let ip = peer.ip().to_string();
                if sharing.controller == Some(*peer)
                    && self.host_control_mode == HostControlMode::SingleController
                {
                    format!("{ip} ★")
                } else {
                    ip
                }
            })
            .collect();

        let mut meta_parts = vec![sharing.display_summary.clone()];
        if let Some((w, h, fps)) = sharing.active_format {
            meta_parts.push(format!("{w}×{h} @ {fps} Hz"));
        }
        if let Some(label) = self.privacy_screen_status_label() {
            meta_parts.push(label.to_string());
        }
        if sharing._beacon.is_some() {
            meta_parts.push(s.discoverable_on_lan.to_string());
        }

        let form = div()
            .w_full()
            .max_w(px(460.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .child(s.invitation),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div().size(px(6.)).rounded_full().bg(rgb(if connected {
                                            p.online
                                        } else {
                                            p.subtle
                                        })),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if connected {
                                                p.online
                                            } else {
                                                p.muted
                                            }))
                                            .child(status_text),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(meta_parts.join(" · ")),
                    )
                    .when(!connected_ips.is_empty(), |col| {
                        col.child(
                            div()
                                .text_xs()
                                .font_family("monospace")
                                .text_color(rgb(p.muted))
                                .child(connected_ips.join(" · ")),
                        )
                    }),
            )
            .child(invite_field(
                s.host_address,
                address,
                p,
                Button::new("copy-address")
                    .ghost()
                    .small()
                    .icon(IconName::Copy)
                    .label(s.copy)
                    .on_click(cx.listener(|desktop, _, _, cx| desktop.copy_invite(false, cx))),
            ))
            .child(invite_field(
                s.pairing_code,
                code,
                p,
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        Button::new("reveal-code")
                            .ghost()
                            .small()
                            .icon(if self.reveal {
                                IconName::EyeOff
                            } else {
                                IconName::Eye
                            })
                            .label(if self.reveal { s.hide } else { s.show })
                            .on_click(cx.listener(|desktop, _, _, cx| {
                                desktop.reveal = !desktop.reveal;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("copy-code")
                            .ghost()
                            .small()
                            .icon(IconName::Copy)
                            .label(s.copy)
                            .on_click(
                                cx.listener(|desktop, _, _, cx| desktop.copy_invite(true, cx)),
                            ),
                    ),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        Checkbox::new("active-privacy-screen")
                            .checked(self.privacy_screen)
                            .label(s.privacy_screen)
                            .on_click(cx.listener(|desktop, value, _, cx| {
                                desktop.set_privacy_screen(*value, cx);
                            })),
                    )
                    .child(muted(s.privacy_screen_hint, p).ml(px(23.))),
            )
            .children(self.notice(p))
            .child(
                div()
                    .pt(px(14.))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(muted(
                        if self.view_only {
                            s.view_only_access
                        } else if self.host_control_mode == HostControlMode::SingleController {
                            s.single_controller_access
                        } else {
                            s.collaborative_control_access
                        },
                        p,
                    ))
                    .child(
                        Button::new("stop-sharing")
                            .danger()
                            .small()
                            .h(px(30.))
                            .px(px(14.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(s.stop_sharing),
                            )
                            .on_click(cx.listener(|desktop, _, _, cx| {
                                desktop.stop_sharing(cx);
                            })),
                    ),
            );
        #[cfg(target_os = "macos")]
        let form = form.child(self.macos_service_card(p, cx));
        div().w_full().flex().flex_col().child(form)
    }

    fn copy_invite(&mut self, pairing: bool, cx: &mut Context<Self>) {
        if let Some(sharing) = &self.sharing {
            let s = i18n::tr();
            let (value, message) = if pairing {
                (sharing.host.code.clone(), s.pairing_code_copied)
            } else {
                (sharing.host.address.to_string(), s.address_copied)
            };
            cx.write_to_clipboard(ClipboardItem::new_string(value));
            self.status = Some((message.into(), false));
            cx.notify();
        }
    }
}

fn invite_field(label: &str, value: String, p: Palette, controls: impl IntoElement) -> Div {
    field(
        label,
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(8.))
            .bg(rgb(p.input_bg))
            .border_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .text_size(px(13.))
                    .font_family("monospace")
                    .text_color(rgb(p.ink))
                    .overflow_hidden()
                    .child(value),
            )
            .child(div().flex().justify_end().child(controls)),
        p,
    )
}
