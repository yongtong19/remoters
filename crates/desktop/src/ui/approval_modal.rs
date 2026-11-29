use gpui::{
    AnyElement, Context, FontWeight, MouseButton, div, prelude::*, px, relative, rgb, rgba,
};
use gpui_component::{Icon, IconName};

use crate::{
    Desktop,
    host_service::{DEFAULT_HOST_APPROVAL_TIMEOUT, PendingApprovalRequest, unix_now_ms},
    i18n,
};

use super::theme::Palette;

pub(crate) fn display_requester_name(raw: &str, guest_fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("guest") {
        guest_fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn countdown_progress_ratio(remaining_ms: u64, total_ms: u64) -> f32 {
    if total_ms == 0 {
        return 0.0;
    }
    (remaining_ms as f32 / total_ms as f32).clamp(0.0, 1.0)
}

impl Desktop {
    pub(super) fn approval_modal_overlay(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.pending_approvals();
        let active = pending.first()?.clone();
        let total_pending = pending.len();
        Some(self.render_approval_modal(active, total_pending, p, cx))
    }

    fn render_approval_modal(
        &self,
        req: PendingApprovalRequest,
        total_pending: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = i18n::tr();
        let now_ms = unix_now_ms();
        let remaining_ms = req.remaining_ms_at(now_ms);
        let remaining_secs = req.remaining_secs_at(now_ms);
        let total_ms = DEFAULT_HOST_APPROVAL_TIMEOUT.as_millis() as u64;
        let progress = countdown_progress_ratio(remaining_ms, total_ms);
        let urgent = remaining_secs <= 8;
        let responding = self.is_approval_responding(&req.request_id);

        let requester_display = display_requester_name(&req.requester, s.approval_guest_label);
        let source_ip_display = req
            .source_ip
            .as_deref()
            .map(str::trim)
            .filter(|ip| !ip.is_empty())
            .unwrap_or(s.approval_source_ip_unknown)
            .to_owned();
        let requested_access_label = if req.requested_view_only {
            s.approval_access_view_only
        } else {
            s.approval_access_control
        };

        let scrim = if p.is_dark() {
            rgba(0x000000B0)
        } else {
            rgba(0x09090B72)
        };
        let card_border = if p.is_dark() { 0x2E2E32 } else { 0xDFE2E8 };
        let amber_accent = if p.is_dark() { 0xF59E0B } else { 0xD97706 };
        let badge_bg = if p.is_dark() { 0x2A1F0B } else { 0xFEF3C7 };
        let badge_border = if p.is_dark() { 0x52390D } else { 0xFDE68A };
        let badge_fg = if p.is_dark() { 0xFBBF24 } else { 0xB45309 };
        let progress_color = if urgent { p.danger } else { amber_accent };

        let req_id_deny = req.request_id.clone();
        let req_id_esc = req.request_id.clone();
        let req_id_view = req.request_id.clone();
        let req_id_control = req.request_id.clone();

        let deny_btn = div()
            .id("approval-deny")
            .h(px(34.))
            .px(px(14.))
            .rounded(px(8.))
            .bg(rgb(p.danger_light))
            .border_1()
            .border_color(rgb(p.danger_border()))
            .text_color(rgb(p.danger))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .items_center()
            .gap(px(6.))
            .when(responding, |el| el.opacity(0.6))
            .when(!responding, |el| {
                el.cursor_pointer()
                    .hover(move |style| {
                        style
                            .bg(rgb(p.danger))
                            .border_color(rgb(p.danger))
                            .text_color(rgb(0xFFFFFF))
                    })
                    .active(move |style| {
                        style
                            .bg(rgb(p.danger_active()))
                            .border_color(rgb(p.danger_active()))
                            .text_color(rgb(0xFFFFFF))
                    })
                    .on_click(cx.listener(move |desktop, _, _, cx| {
                        cx.stop_propagation();
                        desktop.respond_to_approval(req_id_deny.clone(), false, false, cx);
                    }))
            })
            .child(Icon::new(IconName::Close).size(px(13.)))
            .child(s.approval_deny);

        let view_only_primary = req.requested_view_only;
        let view_only_btn = div()
            .id("approval-view-only")
            .h(px(34.))
            .px(px(13.))
            .rounded(px(8.))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .items_center()
            .gap(px(6.))
            .when(view_only_primary, |el| {
                el.bg(rgb(p.cta_bg)).text_color(rgb(p.cta_text))
            })
            .when(!view_only_primary, |el| {
                el.bg(rgb(p.surface))
                    .border_1()
                    .border_color(rgb(p.border))
                    .text_color(rgb(p.ink))
            })
            .when(responding, |el| el.opacity(0.6))
            .when(!responding, |el| {
                el.cursor_pointer()
                    .hover(move |style| {
                        if view_only_primary {
                            style.bg(rgb(p.cta_hover))
                        } else {
                            style.bg(rgb(p.surface_hover))
                        }
                    })
                    .active(move |style| {
                        if view_only_primary {
                            style.bg(rgb(p.cta_active))
                        } else {
                            style.bg(rgb(p.surface_active))
                        }
                    })
                    .on_click(cx.listener(move |desktop, _, _, cx| {
                        cx.stop_propagation();
                        desktop.respond_to_approval(req_id_view.clone(), true, true, cx);
                    }))
            })
            .child(Icon::new(IconName::Eye).size(px(13.)))
            .child(s.approval_allow_view_only);

        let allow_control_btn = (!req.requested_view_only).then(|| {
            div()
                .id("approval-allow-control")
                .h(px(34.))
                .px(px(14.))
                .rounded(px(8.))
                .bg(rgb(p.cta_bg))
                .text_color(rgb(p.cta_text))
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .gap(px(6.))
                .when(responding, |el| el.opacity(0.6))
                .when(!responding, |el| {
                    el.cursor_pointer()
                        .hover(move |style| style.bg(rgb(p.cta_hover)))
                        .active(move |style| style.bg(rgb(p.cta_active)))
                        .on_click(cx.listener(move |desktop, _, _, cx| {
                            cx.stop_propagation();
                            desktop.respond_to_approval(req_id_control.clone(), true, false, cx);
                        }))
                })
                .child(Icon::new(IconName::Check).size(px(13.)))
                .child(s.approval_allow_control)
        });

        let access_pill = div()
            .flex_none()
            .px(px(9.))
            .py(px(3.))
            .rounded(px(999.))
            .bg(rgb(if req.requested_view_only {
                p.canvas
            } else {
                badge_bg
            }))
            .border_1()
            .border_color(rgb(if req.requested_view_only {
                p.border
            } else {
                badge_border
            }))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if req.requested_view_only {
                p.muted
            } else {
                badge_fg
            }))
            .child(requested_access_label);

        let countdown_pill = div()
            .id("approval-countdown")
            .flex_none()
            .px(px(10.))
            .py(px(4.))
            .rounded(px(999.))
            .bg(rgb(if urgent { p.danger_light } else { p.surface }))
            .border_1()
            .border_color(rgb(if urgent { p.danger_border() } else { p.border }))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(if urgent { p.danger } else { p.ink }))
            .child(i18n::fmt_approval_countdown(remaining_secs));

        let card = div()
            .id("host-approval-card")
            .w_full()
            .max_w(px(492.))
            .rounded(px(14.))
            .bg(rgb(p.canvas))
            .border_1()
            .border_color(rgb(card_border))
            .shadow_lg()
            .p(px(22.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .size(px(38.))
                                    .rounded(px(10.))
                                    .flex_none()
                                    .bg(rgb(badge_bg))
                                    .border_1()
                                    .border_color(rgb(badge_border))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        Icon::new(IconName::Bell)
                                            .size(px(17.))
                                            .text_color(rgb(badge_fg)),
                                    ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .text_size(px(16.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(p.ink))
                                                    .child(s.approval_title),
                                            )
                                            .when(total_pending > 1, |row| {
                                                row.child(
                                                    div()
                                                        .px(px(7.))
                                                        .py(px(1.))
                                                        .rounded(px(999.))
                                                        .bg(rgb(p.surface))
                                                        .border_1()
                                                        .border_color(rgb(p.border))
                                                        .text_size(px(11.))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(p.muted))
                                                        .child(i18n::fmt_approval_more_pending(
                                                            total_pending - 1,
                                                        )),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(rgb(p.muted))
                                            .child(s.approval_subtitle),
                                    ),
                            ),
                    )
                    .child(countdown_pill),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded(px(999.))
                    .bg(rgb(p.surface))
                    .child(
                        div()
                            .h_full()
                            .rounded(px(999.))
                            .w(relative(progress))
                            .bg(rgb(progress_color)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(10.))
                    .bg(rgb(p.surface))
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
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .size(px(34.))
                                            .rounded(px(999.))
                                            .flex_none()
                                            .bg(rgb(p.canvas))
                                            .border_1()
                                            .border_color(rgb(p.border))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(IconName::User)
                                                    .size(px(15.))
                                                    .text_color(rgb(p.ink)),
                                            ),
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
                                                    .text_size(px(11.))
                                                    .text_color(rgb(p.muted))
                                                    .child(s.approval_requester_label),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(15.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(p.ink))
                                                    .truncate()
                                                    .child(requester_display),
                                            ),
                                    ),
                            )
                            .child(access_pill),
                    )
                    .child(div().w_full().h(px(1.)).bg(rgb(p.border)))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(16.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgb(p.muted))
                                            .child(s.approval_source_ip_label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(p.ink))
                                            .child(source_ip_display),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgb(p.muted))
                                            .child(s.approval_access_label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(p.ink))
                                            .child(requested_access_label),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(p.muted))
                    .child(s.approval_timeout_hint),
            )
            .child(
                div()
                    .w_full()
                    .pt(px(2.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(deny_btn)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(view_only_btn)
                            .children(allow_control_btn),
                    ),
            );

        div()
            .id("host-approval-scrim")
            .occlude()
            .track_focus(&self.approval_focus)
            .absolute()
            .inset_0()
            .bg(scrim)
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(
                cx.listener(move |desktop, event: &gpui::KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape"
                        && !desktop.is_approval_responding(&req_id_esc)
                    {
                        cx.stop_propagation();
                        desktop.respond_to_approval(req_id_esc.clone(), false, false, cx);
                    }
                }),
            )
            .child(card)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{countdown_progress_ratio, display_requester_name};

    #[test]
    fn requester_name_and_progress_ratio_behave_predictably() {
        assert_eq!(display_requester_name("@bob", "Guest"), "@bob");
        assert_eq!(display_requester_name("  @alice  ", "Guest"), "@alice");
        assert_eq!(display_requester_name("", "访客"), "访客");
        assert_eq!(display_requester_name("Guest", "访客"), "访客");
        assert_eq!(display_requester_name("guest", "Invitado"), "Invitado");

        assert_eq!(countdown_progress_ratio(28_000, 28_000), 1.0);
        assert_eq!(countdown_progress_ratio(14_000, 28_000), 0.5);
        assert_eq!(countdown_progress_ratio(0, 28_000), 0.0);
        assert_eq!(countdown_progress_ratio(50_000, 28_000), 1.0);
        assert_eq!(countdown_progress_ratio(100, 0), 0.0);
    }
}
