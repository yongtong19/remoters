use gpui::{Context, Div, FontWeight, MouseButton, SharedString, div, prelude::*, px, rgb, rgba};
use gpui_component::{
    Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
};
use remoters_core::kvm::{KvmPeerEdgeConfig, ScreenEdge};

use crate::{
    Desktop, i18n,
    sidecar::{SidecarPhase, SidecarResolutionMode, detect_local_sidecar_spec},
};

use super::{
    theme::{Palette, os_icon},
    widgets::{muted, quality_control_row, segmented_control},
};

#[derive(Clone, Debug)]
pub(crate) struct KvmDeviceCandidate {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) platform: String,
    pub(crate) address: String,
    pub(crate) online: bool,
    pub(crate) sharing: bool,
}

impl Desktop {
    pub(crate) fn kvm_sidecar_candidates(&self) -> Vec<KvmDeviceCandidate> {
        let local_id = self.account.local_device_id();
        let mut out = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();
        let mut seen_addrs = std::collections::HashSet::new();

        for dev in &self.account.devices {
            if dev.device_id == local_id {
                continue;
            }
            let addr = dev
                .host_address
                .as_deref()
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .unwrap_or("")
                .to_owned();
            if seen_ids.insert(dev.device_id.clone()) {
                if !addr.is_empty() {
                    seen_addrs.insert(addr.clone());
                }
                out.push(KvmDeviceCandidate {
                    id: dev.device_id.clone(),
                    name: dev.name.clone(),
                    platform: dev.platform.clone(),
                    address: addr,
                    online: dev.online,
                    sharing: dev.sharing,
                });
            }
        }

        for host in &self.discovered {
            let addr = host.address.to_string();
            if seen_addrs.contains(&addr) {
                continue;
            }
            let id = format!("lan:{addr}");
            if seen_ids.insert(id.clone()) {
                seen_addrs.insert(addr.clone());
                out.push(KvmDeviceCandidate {
                    id,
                    name: host.host_name.clone(),
                    platform: host.platform.clone(),
                    address: addr,
                    online: true,
                    sharing: true,
                });
            }
        }

        // Prioritize online sharing peers first, then online peers, then offline.
        out.sort_by_key(|c| (!c.online, !c.sharing, c.name.to_ascii_lowercase()));
        out
    }

    pub(crate) fn active_sidecar_badge(&self) -> Option<(&'static str, bool)> {
        let s = i18n::tr();
        for tab in &self.sessions {
            if let Some(sidecar) = tab.viewer.sidecar.as_ref() {
                return match &sidecar.phase {
                    SidecarPhase::Active { .. } => Some((s.sidecar_status_active, true)),
                    SidecarPhase::Requesting => Some((s.sidecar_status_requesting, false)),
                    SidecarPhase::Rejected { .. } => None,
                };
            }
        }
        None
    }

    pub(super) fn kvm_sidecar_panel(
        &self,
        narrow: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        let candidates = self.kvm_sidecar_candidates();
        let online_candidates: Vec<&KvmDeviceCandidate> =
            candidates.iter().filter(|c| c.online).collect();

        let selected_target = self
            .sidecar_target_id
            .as_deref()
            .and_then(|id| candidates.iter().find(|c| c.id == id))
            .or_else(|| {
                online_candidates
                    .iter()
                    .copied()
                    .find(|c| c.sharing)
                    .or_else(|| online_candidates.first().copied())
            });

        let resolved_spec = self
            .sidecar_resolution_mode
            .resolve_spec(self.sidecar_placement);
        let spec_summary = format!(
            "{} × {} · {}% · {} Hz",
            resolved_spec.width,
            resolved_spec.height,
            resolved_spec.scale_factor_x100,
            resolved_spec.refresh_hz
        );

        let local_spec = detect_local_sidecar_spec(ScreenEdge::Right);
        let local_dims_label = format!("{} × {}", local_spec.width, local_spec.height);

        let sidecar_status = self.active_sidecar_badge();
        let sidecar_status_label = sidecar_status
            .map(|(label, _)| label)
            .unwrap_or(s.sidecar_status_ready);
        let sidecar_status_active = sidecar_status.is_some_and(|(_, active)| active);

        let placement_options = [
            (s.edge_left, ScreenEdge::Left),
            (s.edge_right, ScreenEdge::Right),
            (s.edge_top, ScreenEdge::Top),
            (s.edge_bottom, ScreenEdge::Bottom),
        ];
        let resolution_options = [
            (s.match_this_display, SidecarResolutionMode::MatchLocal),
            ("1080p", SidecarResolutionMode::Fhd1080p),
            ("1440p", SidecarResolutionMode::Qhd1440p),
            ("4K", SidecarResolutionMode::Uhd4k),
        ];

        let target_id_for_extend = selected_target.map(|c| c.id.clone());
        let can_extend = selected_target.is_some_and(|c| c.online && !c.address.is_empty());

        let sidecar_card = div()
            .w_full()
            .rounded(px(10.))
            .bg(rgb(p.canvas))
            .border_1()
            .border_color(rgb(p.border))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                Icon::new(IconName::WindowRestore)
                                    .size(px(15.))
                                    .text_color(rgb(p.ink)),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .child(s.sidecar_section_title),
                            ),
                    )
                    .child(
                        div()
                            .h(px(22.))
                            .px(px(8.))
                            .rounded_full()
                            .bg(rgb(p.surface))
                            .border_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(div().size(px(6.)).rounded_full().bg(rgb(
                                if sidecar_status_active {
                                    p.online
                                } else {
                                    p.subtle
                                },
                            )))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if sidecar_status_active {
                                        p.ink
                                    } else {
                                        p.muted
                                    }))
                                    .child(sidecar_status_label),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.muted))
                            .child(s.sidecar_target_device),
                    )
                    .when(online_candidates.is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .rounded(px(8.))
                                .bg(rgb(p.surface))
                                .border_1()
                                .border_color(rgb(p.border))
                                .px(px(12.))
                                .py(px(10.))
                                .child(muted(s.sidecar_no_target_devices, p)),
                        )
                    })
                    .when(!online_candidates.is_empty(), |col| {
                        col.child(div().w_full().flex().flex_wrap().gap(px(8.)).children(
                            online_candidates.iter().enumerate().map(|(idx, cand)| {
                                let is_selected =
                                    selected_target.is_some_and(|sel| sel.id == cand.id);
                                let cand_id = cand.id.clone();
                                div()
                                    .id(("sidecar-target", idx))
                                    .cursor_pointer()
                                    .rounded(px(8.))
                                    .px(px(10.))
                                    .py(px(7.))
                                    .bg(rgb(if is_selected {
                                        p.surface_active
                                    } else {
                                        p.surface
                                    }))
                                    .border_1()
                                    .border_color(rgb(if is_selected {
                                        if p.is_dark() { 0x4A4A4A } else { p.ink }
                                    } else {
                                        p.border
                                    }))
                                    .hover(move |style| {
                                        style.bg(rgb(if is_selected {
                                            p.surface_active
                                        } else {
                                            p.surface_hover
                                        }))
                                    })
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .on_click(cx.listener(move |desktop, _, _, cx| {
                                        desktop.sidecar_target_id = Some(cand_id.clone());
                                        cx.notify();
                                    }))
                                    .child(
                                        os_icon(&cand.platform)
                                            .size(px(14.))
                                            .flex_none()
                                            .text_color(rgb(if is_selected {
                                                p.ink
                                            } else {
                                                p.muted
                                            })),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .font_weight(if is_selected {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(rgb(p.ink))
                                                    .child(cand.name.clone()),
                                            )
                                            .when(!cand.address.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .text_size(px(10.))
                                                        .font_family("monospace")
                                                        .text_color(rgb(p.subtle))
                                                        .child(cand.address.clone()),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(rgb(p.online)),
                                    )
                            }),
                        ))
                    }),
            )
            .child(quality_control_row(
                s.sidecar_placement,
                segmented_control(
                    "sidecar-placement",
                    &placement_options,
                    self.sidecar_placement,
                    false,
                    p,
                    |desktop, edge, _, cx| {
                        desktop.sidecar_placement = edge;
                        cx.notify();
                    },
                    cx,
                ),
                p,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(quality_control_row(
                        s.sidecar_resolution_scale,
                        segmented_control(
                            "sidecar-resolution",
                            &resolution_options,
                            self.sidecar_resolution_mode,
                            false,
                            p,
                            |desktop, mode, _, cx| {
                                desktop.sidecar_resolution_mode = mode;
                                cx.notify();
                            },
                            cx,
                        ),
                        p,
                    ))
                    .child(
                        div().w_full().flex().justify_end().child(
                            div()
                                .text_size(px(11.))
                                .font_family("monospace")
                                .text_color(rgb(p.subtle))
                                .child(spec_summary),
                        ),
                    ),
            )
            .child(
                div()
                    .pt(px(4.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        Button::new("sidecar-extend-btn")
                            .primary()
                            .small()
                            .h(px(32.))
                            .px(px(14.))
                            .disabled(!can_extend)
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(s.sidecar_extend_btn),
                            )
                            .on_click(cx.listener(move |desktop, _, window, cx| {
                                if let Some(ref target_id) = target_id_for_extend {
                                    desktop.start_sidecar_for_candidate(target_id, window, cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .text_size(px(11.))
                            .text_color(rgb(p.subtle))
                            .child(s.sidecar_teardown_hint),
                    ),
            );

        let kvm_enabled = self.soft_kvm.is_enabled();
        let edge_lock_label = if cfg!(target_os = "macos") {
            s.kvm_edge_lock_mac
        } else {
            s.kvm_edge_lock_win
        };

        let kvm_master_switch = div()
            .id("kvm-master-switch")
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(8.))
            .on_click(cx.listener(|desktop, _, _, cx| {
                desktop.toggle_soft_kvm_enabled(cx);
            }))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if kvm_enabled { p.ink } else { p.muted }))
                    .child(if kvm_enabled {
                        s.kvm_status_on
                    } else {
                        s.kvm_status_off
                    }),
            )
            .child(
                div()
                    .w(px(36.))
                    .h(px(20.))
                    .rounded_full()
                    .p(px(2.))
                    .bg(rgb(if kvm_enabled {
                        p.online
                    } else if p.is_dark() {
                        0x323236
                    } else {
                        0xD4D4D8
                    }))
                    .flex()
                    .items_center()
                    .when(kvm_enabled, |track| track.justify_end())
                    .when(!kvm_enabled, |track| track.justify_start())
                    .child(
                        div()
                            .size(px(16.))
                            .rounded_full()
                            .bg(rgb(0xFFFFFF))
                            .shadow_xs(),
                    ),
            );

        let kvm_card = div()
            .w_full()
            .rounded(px(10.))
            .bg(rgb(p.canvas))
            .border_1()
            .border_color(rgb(p.border))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                Icon::new(IconName::LayoutDashboard)
                                    .size(px(15.))
                                    .text_color(rgb(p.ink)),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .child(s.kvm_section_title),
                            )
                            .child(
                                div()
                                    .h(px(20.))
                                    .px(px(7.))
                                    .rounded_full()
                                    .bg(rgb(p.surface))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .flex()
                                    .items_center()
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.muted))
                                    .child(s.kvm_zero_video_badge),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.muted))
                                    .child(s.kvm_enable_toggle),
                            )
                            .child(kvm_master_switch),
                    ),
            )
            .child(self.kvm_topology_diagram(narrow, &local_dims_label, p, cx))
            .when_some(self.kvm_selected_edge, |card, edge| {
                card.child(self.kvm_edge_assignment_bar(edge, &candidates, p, cx))
            })
            .child(
                div()
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .when(narrow, |el| el.flex_col())
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                Checkbox::new("kvm-edge-lock")
                                    .checked(self.kvm_topology.edge_lock_enabled)
                                    .label(edge_lock_label)
                                    .on_click(cx.listener(|desktop, value, _, cx| {
                                        desktop.set_kvm_edge_lock(*value, cx);
                                    })),
                            )
                            .child(muted(s.kvm_edge_lock_hint, p).ml(px(23.))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                Checkbox::new("kvm-fullscreen-guard")
                                    .checked(self.kvm_topology.fullscreen_guard)
                                    .label(s.kvm_fullscreen_guard)
                                    .on_click(cx.listener(|desktop, value, _, cx| {
                                        desktop.set_kvm_fullscreen_guard(*value, cx);
                                    })),
                            )
                            .child(muted(s.kvm_fullscreen_guard_hint, p).ml(px(23.))),
                    ),
            );

        div().w_full().flex().flex_col().child(
            div()
                .w_full()
                .max_w(px(680.))
                .mx_auto()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.ink))
                                .child(s.kvm_sidecar_title),
                        )
                        .child(muted(s.kvm_sidecar_subtitle, p)),
                )
                .children(self.notice(p))
                .child(sidecar_card)
                .child(kvm_card),
        )
    }

    fn kvm_topology_diagram(
        &self,
        narrow: bool,
        local_dims_label: &str,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        let local_platform = crate::app::host_platform();
        let kvm_status = self.soft_kvm.status();
        let focus_badge = match &kvm_status.active_focus {
            crate::soft_kvm::KvmFocusState::Local => s.kvm_local_badge.to_owned(),
            crate::soft_kvm::KvmFocusState::Remote { peer_label, .. } => format!("→ {peer_label}"),
        };
        let center_w = if narrow { 150. } else { 184. };

        let center_tile = div()
            .w(px(center_w))
            .h(px(74.))
            .flex_none()
            .rounded(px(9.))
            .bg(rgb(p.canvas))
            .border_1()
            .border_color(rgb(if p.is_dark() { 0x4A4A4A } else { p.ink }))
            .shadow_xs()
            .px(px(10.))
            .py(px(8.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(3.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(os_icon(local_platform).size(px(14.)).text_color(rgb(p.ink)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.ink))
                            .child(s.kvm_this_computer),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .font_family("monospace")
                    .text_color(rgb(p.subtle))
                    .child(local_dims_label.to_owned()),
            )
            .child(
                div()
                    .h(px(18.))
                    .px(px(7.))
                    .rounded_full()
                    .bg(rgb(p.surface))
                    .border_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(div().size(px(5.)).rounded_full().bg(rgb(p.online)))
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.muted))
                            .child(focus_badge),
                    ),
            );

        div()
            .w_full()
            .rounded(px(9.))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .p(px(10.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .child(self.kvm_edge_slot(ScreenEdge::Top, false, p, cx))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(self.kvm_edge_slot(ScreenEdge::Left, true, p, cx))
                    .child(center_tile)
                    .child(self.kvm_edge_slot(ScreenEdge::Right, true, p, cx)),
            )
            .child(self.kvm_edge_slot(ScreenEdge::Bottom, false, p, cx))
    }

    fn kvm_edge_slot(
        &self,
        edge: ScreenEdge,
        side_slot: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let s = i18n::tr();
        let edge_label = match edge {
            ScreenEdge::Left => s.edge_left,
            ScreenEdge::Right => s.edge_right,
            ScreenEdge::Top => s.edge_top,
            ScreenEdge::Bottom => s.edge_bottom,
        };
        let assigned = self.kvm_topology.slot_for_edge(edge).cloned();
        let is_selected = self.kvm_selected_edge == Some(edge);
        let id = SharedString::from(format!("kvm-edge-slot-{}", edge.as_str()));

        let mut slot = div()
            .id(id)
            .cursor_pointer()
            .rounded(px(8.))
            .px(px(10.))
            .py(px(6.))
            .border_1()
            .border_color(rgb(if is_selected {
                if p.is_dark() { 0x606066 } else { p.ink }
            } else if assigned.is_some() {
                if p.is_dark() { 0x38383C } else { 0xD1D5DB }
            } else {
                p.border
            }))
            .bg(rgb(if is_selected {
                p.surface_active
            } else if assigned.is_some() {
                p.canvas
            } else {
                p.surface
            }))
            .hover(move |style| style.bg(rgb(p.surface_hover)))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(3.))
            .on_click(cx.listener(move |desktop, _, _, cx| {
                if desktop.kvm_selected_edge == Some(edge) {
                    desktop.kvm_selected_edge = None;
                } else {
                    desktop.kvm_selected_edge = Some(edge);
                }
                cx.notify();
            }));

        if side_slot {
            slot = slot.flex_1().min_w(px(110.)).h(px(76.));
        } else {
            slot = slot.w(px(184.)).h(px(44.));
        }

        if let Some(peer) = assigned {
            let platform = self
                .account
                .devices
                .iter()
                .find(|d| d.device_id == peer.peer_id)
                .map(|d| d.platform.as_str())
                .or_else(|| {
                    self.discovered
                        .iter()
                        .find(|h| h.address.to_string() == peer.peer_address)
                        .map(|h| h.platform.as_str())
                })
                .unwrap_or("linux");

            slot.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.subtle))
                            .child(edge_label),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "kvm-edge-clear-{}",
                                edge.as_str()
                            )))
                            .size(px(16.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(p.subtle))
                            .hover(move |style| {
                                style.bg(rgb(p.surface_active)).text_color(rgb(p.ink))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |desktop, _, _, cx| {
                                cx.stop_propagation();
                                desktop.clear_kvm_edge(edge, cx);
                            }))
                            .child(Icon::new(IconName::Close).size(px(10.))),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .child(
                        os_icon(platform)
                            .size(px(13.))
                            .flex_none()
                            .text_color(rgb(p.ink)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.ink))
                            .truncate()
                            .child(peer.peer_label),
                    ),
            )
            .when(side_slot && !peer.peer_address.is_empty(), |col| {
                col.child(
                    div()
                        .max_w_full()
                        .text_size(px(10.))
                        .font_family("monospace")
                        .text_color(rgb(p.subtle))
                        .truncate()
                        .child(peer.peer_address),
                )
            })
        } else {
            slot.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_color(rgb(p.muted))
                    .child(Icon::new(IconName::Plus).size(px(11.)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(edge_label),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(rgb(p.subtle))
                    .child(s.kvm_assign_slot),
            )
        }
    }

    fn kvm_edge_assignment_bar(
        &self,
        edge: ScreenEdge,
        candidates: &[KvmDeviceCandidate],
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let s = i18n::tr();
        let edge_label = match edge {
            ScreenEdge::Left => s.edge_left,
            ScreenEdge::Right => s.edge_right,
            ScreenEdge::Top => s.edge_top,
            ScreenEdge::Bottom => s.edge_bottom,
        };
        let current_peer_id = self
            .kvm_topology
            .slot_for_edge(edge)
            .map(|entry| entry.peer_id.as_str());

        div()
            .w_full()
            .rounded(px(8.))
            .bg(rgb(p.surface))
            .border_1()
            .border_color(rgb(p.border))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.ink))
                            .child(format!("{} · {edge_label}", s.kvm_assign_device_for_edge)),
                    )
                    .when(current_peer_id.is_some(), |row| {
                        row.child(
                            Button::new("kvm-clear-selected-edge")
                                .ghost()
                                .xsmall()
                                .child(div().text_xs().child(s.kvm_clear_slot))
                                .on_click(cx.listener(move |desktop, _, _, cx| {
                                    desktop.clear_kvm_edge(edge, cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .when(candidates.is_empty(), |row| {
                        row.child(muted(s.sidecar_no_target_devices, p))
                    })
                    .children(candidates.iter().enumerate().map(|(idx, cand)| {
                        let assigned_here = current_peer_id == Some(cand.id.as_str());
                        let cfg = KvmPeerEdgeConfig {
                            peer_id: cand.id.clone(),
                            peer_label: cand.name.clone(),
                            peer_address: if cand.address.is_empty() {
                                cand.id.clone()
                            } else {
                                cand.address.clone()
                            },
                            edge,
                            enabled: true,
                        };
                        div()
                            .id(("kvm-assign-candidate", idx))
                            .cursor_pointer()
                            .rounded(px(6.))
                            .px(px(9.))
                            .py(px(5.))
                            .bg(rgb(if assigned_here {
                                p.surface_active
                            } else {
                                p.canvas
                            }))
                            .border_1()
                            .border_color(if assigned_here {
                                rgb(if p.is_dark() { 0x52525B } else { p.ink }).into()
                            } else {
                                rgba(0x00000000)
                            })
                            .hover(move |style| style.bg(rgb(p.surface_hover)))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .on_click(cx.listener(move |desktop, _, _, cx| {
                                desktop.assign_kvm_edge(cfg.clone(), cx);
                            }))
                            .child(
                                os_icon(&cand.platform)
                                    .size(px(12.))
                                    .text_color(rgb(p.muted)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(if assigned_here {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(rgb(p.ink))
                                    .child(cand.name.clone()),
                            )
                            .child(div().size(px(5.)).rounded_full().bg(rgb(if cand.online {
                                p.online
                            } else {
                                p.subtle
                            })))
                    })),
            )
    }
}
