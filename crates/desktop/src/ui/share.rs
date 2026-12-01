use gpui::{
    Bounds, ClipboardItem, Context, Div, FontWeight, canvas, div, point, prelude::*, px, rgb, size,
};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    input::Input,
    select::Select,
};

use crate::{
    Desktop,
    app::{resolve_service_display_endpoint, resolve_service_peers},
    host_service::ServicePlatformStatus,
    i18n,
    platform::display::DisplaySource,
    sharing::HostControlMode,
};

use super::{
    theme::{Palette, qr_code_icon, refresh_icon},
    widgets::{field, muted, segmented_control},
};

impl Desktop {
    pub(super) fn share_panel(&self, narrow: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let ipc_snapshot = self.service_ipc.as_ref().map(|ipc| &ipc.snapshot);
        let ipc_managed = ipc_snapshot.is_some();
        let cmd_busy = self.service_cmd_busy;
        let service_error = ipc_snapshot
            .and_then(|snap| snap.last_error.as_deref().or(snap.account_error.as_deref()))
            .map(ToOwned::to_owned);
        let virtual_selected =
            self.display.read(cx).selected_value().copied() == Some(DisplaySource::Virtual);
        let form = div()
            .w_full()
            .max_w(px(420.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .child(s.title_share_this_device),
                            )
                            .when(ipc_managed, |row| {
                                row.child(service_managed_pill(s.service_managed_badge, p))
                            }),
                    )
                    .when(ipc_managed, |col| col.child(muted(s.service_ready_hint, p))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .when(narrow, |fields| fields.flex_col())
                    .child(field(
                        s.local_or_vpn_ip,
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div().flex_1().min_w_0().w_full().flex().flex_col().child(
                                    Select::new(&self.local_ip)
                                        .h(px(30.))
                                        .text_size(px(13.))
                                        .w_full()
                                        .bg(rgb(p.input_bg)),
                                ),
                            )
                            .child(
                                Button::new("refresh")
                                    .ghost()
                                    .small()
                                    .flex_none()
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
            .child(
                // A 0px flex_none sibling in a horizontal flex row forces Taffy's main-axis
                // pass to assign `field` a definite width so gpui-component `Select` fills it.
                div()
                    .flex()
                    .child(field(
                        s.display,
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div().flex_1().min_w_0().w_full().flex().flex_col().child(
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
                    .child(div().w(px(0.)).flex_none()),
            )
            .when(virtual_selected, |form| {
                let hint = if cfg!(target_os = "windows") {
                    s.virtual_resolution_hint_win
                } else {
                    s.virtual_resolution_hint
                };
                form.child(
                    div()
                        .flex()
                        .child(field(
                            s.virtual_resolution,
                            div()
                                .w_full()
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
                        .child(div().w(px(0.)).flex_none()),
                )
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
                        .child(div().w_full().flex().items_start().child(segmented_control(
                            "host-control-mode",
                            &modes,
                            self.host_control_mode,
                            false,
                            p,
                            |desktop, next, _, cx| {
                                desktop.set_host_control_mode(next, cx);
                            },
                            cx,
                        )))
                        .child(muted(s.control_mode_hint, p)),
                    p,
                ))
            })
            .children(self.notice(p))
            .when_some(
                service_error.filter(|_| self.status.is_none()),
                |form, err| form.child(service_error_banner(err, p)),
            )
            .child(
                div()
                    .pt(px(4.))
                    .flex()
                    .items_center()
                    .justify_start()
                    .gap(px(8.))
                    .child(
                        Button::new("start-sharing")
                            .primary()
                            .small()
                            .h(px(30.))
                            .px(px(14.))
                            .disabled(cmd_busy)
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(s.start_sharing),
                            )
                            .on_click(cx.listener(|desktop, _, _, cx| desktop.share(cx))),
                    )
                    .when(ipc_managed, |row| {
                        row.child(
                            Button::new("service-apply-settings")
                                .ghost()
                                .small()
                                .h(px(30.))
                                .px(px(10.))
                                .disabled(cmd_busy)
                                .label(s.service_apply_settings)
                                .on_click(cx.listener(|desktop, _, _, cx| {
                                    desktop.apply_service_settings(cx);
                                })),
                        )
                    }),
            )
            .child(self.background_service_card(p, cx));
        div().w_full().flex().flex_col().child(form)
    }

    fn background_service_card(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let busy = self.service_busy;
        let ipc_running = self.service_ipc.is_some();
        let (status_badge, primary_label, uninstall_visible) = match self.service_status {
            ServicePlatformStatus::NotInstalled if ipc_running => {
                (Some((true, s.service_running)), s.service_install, false)
            }
            ServicePlatformStatus::NotInstalled => (None, s.service_install, false),
            ServicePlatformStatus::Installed { running } => {
                let effective_running = running || ipc_running;
                (
                    Some((
                        effective_running,
                        if effective_running {
                            s.service_running
                        } else {
                            s.service_installed
                        },
                    )),
                    s.service_update,
                    true,
                )
            }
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
                            .child(s.service_title),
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
                                        .text_color(rgb(if running { p.online } else { p.muted }))
                                        .child(label),
                                ),
                        )
                    }),
            )
            .child(muted(i18n::service_hint_for_platform(), p))
            .child(
                div()
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Button::new("background-install-service")
                            .small()
                            .h(px(28.))
                            .px(px(12.))
                            .disabled(busy)
                            .when(busy, |btn| btn.icon(IconName::LoaderCircle))
                            .label(if busy {
                                s.service_working
                            } else {
                                primary_label
                            })
                            .on_click(cx.listener(|desktop, _, _, cx| {
                                desktop.install_background_service(cx);
                            })),
                    )
                    .when(uninstall_visible, |row| {
                        row.child(
                            Button::new("background-uninstall-service")
                                .ghost()
                                .small()
                                .h(px(28.))
                                .px(px(10.))
                                .disabled(busy)
                                .label(s.service_uninstall)
                                .on_click(cx.listener(|desktop, _, _, cx| {
                                    desktop.uninstall_background_service(cx);
                                })),
                        )
                    }),
            )
    }

    pub(super) fn invitation(&self, _narrow: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let cmd_busy = self.service_cmd_busy;

        if self.fixture_share_invite.is_none()
            && let Some(ipc) = self.service_ipc.as_ref().filter(|ipc| ipc.snapshot.sharing)
        {
            let snap = &ipc.snapshot;
            let address = resolve_service_display_endpoint(snap);
            let raw_code = snap.pairing_code.as_deref().unwrap_or("");
            let code = format_pairing_code(raw_code, self.reveal);
            let peers = resolve_service_peers(snap);
            let peer_count = snap.viewer_count.max(peers.len());
            let connected = peer_count > 0;
            let status_text = if connected {
                i18n::fmt_connected_devices(peer_count)
            } else {
                s.waiting_for_guest.to_string()
            };
            let control_mode = snap.control_mode_enum();
            let privacy_enabled = snap.privacy_screen;
            let view_only = snap.view_only;
            let service_error = snap
                .last_error
                .as_deref()
                .or(snap.account_error.as_deref())
                .map(ToOwned::to_owned);

            let mut meta_parts = Vec::new();
            if let Some(target) = snap
                .display_target
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                meta_parts.push(target.to_owned());
            }
            if let Some((w, h, fps)) = snap.active_format {
                meta_parts.push(format!("{w}×{h} @ {fps} Hz"));
            }
            if let Some(label) = self.privacy_screen_status_label() {
                meta_parts.push(label.to_string());
            }

            let peer_rows: Vec<Div> = peers
                .into_iter()
                .enumerate()
                .map(|(index, peer)| {
                    let ip_label = peer
                        .address
                        .split(':')
                        .next()
                        .unwrap_or(&peer.address)
                        .to_owned();
                    let label = if peer.is_controller
                        && control_mode == HostControlMode::SingleController
                    {
                        format!("{ip_label} ★")
                    } else {
                        ip_label
                    };
                    let peer_addr = peer.address;
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(px(6.))
                        .bg(rgb(p.input_bg))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(
                            div()
                                .text_xs()
                                .font_family("monospace")
                                .text_color(rgb(p.ink))
                                .child(label),
                        )
                        .child(
                            Button::new(("disconnect-peer", index))
                                .ghost()
                                .xsmall()
                                .disabled(cmd_busy)
                                .label(s.disconnect)
                                .on_click(cx.listener(move |desktop, _, _, cx| {
                                    desktop.disconnect_service_peer(Some(peer_addr.clone()), cx);
                                })),
                        )
                })
                .collect();

            let modes = [
                (s.control_collaborative, HostControlMode::Collaborative),
                (s.control_single, HostControlMode::SingleController),
            ];

            let form = div()
                .w_full()
                .max_w(px(460.))
                .mx_auto()
                .pb(px(12.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .text_size(px(20.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(p.ink))
                                                .child(s.invitation),
                                        )
                                        .child(service_managed_pill(s.service_managed_badge, p)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div().size(px(6.)).rounded_full().bg(rgb(
                                                if connected { p.online } else { p.subtle },
                                            )),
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
                        .when(!meta_parts.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(meta_parts.join(" · ")),
                            )
                        })
                        .when(!peer_rows.is_empty(), |col| {
                            col.child(
                                div()
                                    .pt(px(4.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .children(peer_rows),
                            )
                        }),
                )
                .child(invite_field(
                    s.host_address,
                    address,
                    true,
                    p,
                    Button::new("copy-address")
                        .ghost()
                        .small()
                        .flex_none()
                        .icon(IconName::Copy)
                        .label(s.copy)
                        .on_click(cx.listener(|desktop, _, _, cx| desktop.copy_invite(false, cx))),
                ))
                .child(invite_field(
                    s.pairing_code,
                    code,
                    !self.reveal,
                    p,
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            Button::new("rotate-code")
                                .ghost()
                                .small()
                                .disabled(cmd_busy)
                                .icon(refresh_icon())
                                .label(s.rotate_pairing_code)
                                .on_click(cx.listener(|desktop, _, _, cx| {
                                    desktop.rotate_service_pairing_code(cx);
                                })),
                        )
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
                .children(self.share_qr_card(p, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            Checkbox::new("active-privacy-screen")
                                .checked(privacy_enabled)
                                .label(s.privacy_screen)
                                .on_click(cx.listener(|desktop, value, _, cx| {
                                    desktop.set_privacy_screen(*value, cx);
                                })),
                        )
                        .child(muted(s.privacy_screen_hint, p).ml(px(23.))),
                )
                .when(!view_only, |form| {
                    form.child(field(
                        s.multi_control_mode,
                        div().w_full().flex().items_start().child(segmented_control(
                            "active-host-control-mode",
                            &modes,
                            control_mode,
                            false,
                            p,
                            |desktop, next, _, cx| {
                                desktop.set_host_control_mode(next, cx);
                            },
                            cx,
                        )),
                        p,
                    ))
                })
                .children(self.notice(p))
                .when_some(
                    service_error.filter(|_| self.status.is_none()),
                    |form, err| form.child(service_error_banner(err, p)),
                )
                .child(
                    div()
                        .pt(px(10.))
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(muted(
                            if view_only {
                                s.view_only_access
                            } else if control_mode == HostControlMode::SingleController {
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
                                .disabled(cmd_busy)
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
                )
                .child(self.background_service_card(p, cx));
            return div().w_full().flex().flex_col().child(form);
        }

        let (
            address,
            raw_code,
            peers,
            controller,
            display_summary,
            active_format,
            discoverable_on_lan,
            effective_view_only,
        ) = if let Some(fixture) = self.fixture_share_invite.as_ref() {
            (
                fixture.address.clone(),
                fixture.code.as_str(),
                [].as_slice(),
                None,
                fixture.display_summary.clone(),
                fixture.active_format,
                fixture.discoverable_on_lan,
                fixture.view_only,
            )
        } else {
            let sharing = self.sharing.as_ref().expect("active sharing panel");
            (
                sharing.host.address.to_string(),
                sharing.host.code.as_str(),
                sharing.peers.as_slice(),
                sharing.controller,
                sharing.display_summary.clone(),
                sharing.active_format,
                sharing._beacon.is_some(),
                self.view_only,
            )
        };
        let code = format_pairing_code(raw_code, self.reveal);
        let peer_count = peers.len();
        let connected = peer_count > 0;
        let status_text = if connected {
            i18n::fmt_connected_devices(peer_count)
        } else {
            s.waiting_for_guest.to_string()
        };
        let peer_rows: Vec<Div> = peers
            .iter()
            .enumerate()
            .map(|(index, peer)| {
                let ip = peer.ip().to_string();
                let label = if controller == Some(*peer)
                    && self.host_control_mode == HostControlMode::SingleController
                {
                    format!("{ip} ★")
                } else {
                    ip
                };
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .bg(rgb(p.input_bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(
                        div()
                            .text_xs()
                            .font_family("monospace")
                            .text_color(rgb(p.ink))
                            .child(label),
                    )
                    .child(
                        Button::new(("disconnect-local-peer", index))
                            .ghost()
                            .xsmall()
                            .label(s.disconnect)
                            .on_click(cx.listener(|desktop, _, _, cx| {
                                desktop.disconnect_in_process_peer(cx);
                            })),
                    )
            })
            .collect();

        let modes = [
            (s.control_collaborative, HostControlMode::Collaborative),
            (s.control_single, HostControlMode::SingleController),
        ];

        let mut meta_parts = vec![display_summary];
        if let Some((w, h, fps)) = active_format {
            meta_parts.push(format!("{w}×{h} @ {fps} Hz"));
        }
        if let Some(label) = self.privacy_screen_status_label() {
            meta_parts.push(label.to_string());
        }
        if discoverable_on_lan {
            meta_parts.push(s.discoverable_on_lan.to_string());
        }

        let form =
            div()
                .w_full()
                .max_w(px(460.))
                .mx_auto()
                .pb(px(12.))
                .flex()
                .flex_col()
                .gap(px(14.))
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
                                            div().size(px(6.)).rounded_full().bg(rgb(
                                                if connected { p.online } else { p.subtle },
                                            )),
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
                        .when(!peer_rows.is_empty(), |col| {
                            col.child(
                                div()
                                    .pt(px(4.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .children(peer_rows),
                            )
                        }),
                )
                .child(invite_field(
                    s.host_address,
                    address,
                    true,
                    p,
                    Button::new("copy-address")
                        .ghost()
                        .small()
                        .flex_none()
                        .icon(IconName::Copy)
                        .label(s.copy)
                        .on_click(cx.listener(|desktop, _, _, cx| desktop.copy_invite(false, cx))),
                ))
                .child(invite_field(
                    s.pairing_code,
                    code,
                    !self.reveal,
                    p,
                    div()
                        .flex_none()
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
                .children(self.share_qr_card(p, cx))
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
                .when(!effective_view_only, |form| {
                    form.child(field(
                        s.multi_control_mode,
                        div().w_full().flex().items_start().child(segmented_control(
                            "active-local-host-control-mode",
                            &modes,
                            self.host_control_mode,
                            false,
                            p,
                            |desktop, next, _, cx| {
                                desktop.set_host_control_mode(next, cx);
                            },
                            cx,
                        )),
                        p,
                    ))
                })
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
                            if effective_view_only {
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
                )
                .child(self.background_service_card(p, cx));
        div().w_full().flex().flex_col().child(form)
    }

    fn share_qr_card(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let cache = self.share_qr_cache.as_ref()?;
        let s = i18n::tr();
        let image = cache.image.clone();
        let img_w = cache.width.max(1) as f32;
        let img_h = cache.height.max(1) as f32;

        Some(
            div()
                .p(px(12.))
                .rounded(px(8.))
                .bg(rgb(p.input_bg))
                .border_1()
                .border_color(rgb(p.border))
                .flex()
                .items_center()
                .gap(px(14.))
                .child(
                    div()
                        .size(px(136.))
                        .flex_none()
                        .p(px(6.))
                        .rounded(px(8.))
                        .bg(rgb(0xFFFFFF))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, _| {
                                    let scale = (f32::from(bounds.size.width) / img_w)
                                        .min(f32::from(bounds.size.height) / img_h);
                                    if scale > 0.0 {
                                        let fitted = size(px(img_w * scale), px(img_h * scale));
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
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    qr_code_icon()
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(rgb(p.ink)),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(p.ink))
                                        .child(s.pairing_qr),
                                ),
                        )
                        .child(muted(s.pairing_qr_hint, p))
                        .child(
                            div().pt(px(2.)).flex().items_center().child(
                                Button::new("copy-pairing-qr")
                                    .small()
                                    .h(px(28.))
                                    .px(px(10.))
                                    .icon(IconName::Copy)
                                    .label(s.copy_qr_code)
                                    .on_click(cx.listener(|desktop, _, _, cx| {
                                        desktop.copy_share_qr(cx);
                                    })),
                            ),
                        ),
                ),
        )
    }

    fn copy_invite(&mut self, pairing: bool, cx: &mut Context<Self>) {
        let s = i18n::tr();
        let copy_pair = if let Some(fixture) = self.fixture_share_invite.as_ref() {
            if pairing {
                Some((fixture.code.clone(), s.pairing_code_copied))
            } else {
                Some((fixture.address.clone(), s.address_copied))
            }
        } else if let Some(ipc) = self.service_ipc.as_ref().filter(|i| i.snapshot.sharing) {
            if pairing {
                ipc.snapshot
                    .pairing_code
                    .clone()
                    .map(|c| (c, s.pairing_code_copied))
            } else {
                let addr = resolve_service_display_endpoint(&ipc.snapshot);
                (!addr.is_empty()).then_some((addr, s.address_copied))
            }
        } else {
            self.sharing.as_ref().map(|sharing| {
                if pairing {
                    (sharing.host.code.clone(), s.pairing_code_copied)
                } else {
                    (sharing.host.address.to_string(), s.address_copied)
                }
            })
        };
        if let Some((value, message)) = copy_pair {
            cx.write_to_clipboard(ClipboardItem::new_string(value));
            self.status = Some((message.into(), false));
            cx.notify();
        }
    }
}

fn format_pairing_code(raw: &str, reveal: bool) -> String {
    if reveal {
        raw.as_bytes()
            .chunks(28)
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        "•••• •••• •••• ••••".to_string()
    }
}

fn service_managed_pill(label: &'static str, p: Palette) -> Div {
    div()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(999.))
        .bg(rgb(p.surface))
        .border_1()
        .border_color(rgb(p.border))
        .flex()
        .items_center()
        .gap(px(5.))
        .child(div().size(px(6.)).rounded_full().bg(rgb(p.online)))
        .child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(label),
        )
}

fn service_error_banner(message: String, p: Palette) -> Div {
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
                .bg(rgb(p.danger)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .text_color(rgb(p.danger))
                .child(message),
        )
}

fn invite_field(
    label: &str,
    value: String,
    inline: bool,
    p: Palette,
    controls: impl IntoElement,
) -> Div {
    let box_el = if inline {
        div()
            .w_full()
            .min_h(px(40.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pl(px(12.))
            .pr(px(6.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(rgb(p.input_bg))
            .border_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13.))
                    .font_family("monospace")
                    .text_color(rgb(p.ink))
                    .truncate()
                    .child(value),
            )
            .child(controls)
    } else {
        div()
            .w_full()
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
            .child(div().flex().justify_end().child(controls))
    };
    field(label, box_el, p)
}
