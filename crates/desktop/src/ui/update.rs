use gpui::{
    Context, Corner, Div, FontWeight, MouseButton, anchored, deferred, div, point, prelude::*, px,
    relative, rgb,
};
use gpui_component::{Icon, IconName};
use remoters_core::update::{ReleaseInfo, UpdateSource, select_platform_asset};

use crate::{
    Desktop,
    app::updater::{FALLBACK_RELEASES_URL, UpdatePhase, summarize_release_notes},
    i18n,
};

use super::{
    session_overlays::format_transfer_bytes,
    theme::{Palette, SESSION_ACCENT, download_icon},
};

impl Desktop {
    pub(super) fn sidebar_update_footer(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let has_release = self.update.release().is_some();
        let popover_open = self.update.popover_open && has_release;

        let trigger_row = if let Some(release) = self.update.release() {
            let label = match &self.update.phase {
                UpdatePhase::Downloading {
                    downloaded, total, ..
                } => {
                    if let Some(total) = total.filter(|&t| t > 0) {
                        let pct = ((*downloaded).saturating_mul(100) / total).min(100);
                        i18n::fmt_update_downloading_pct(pct)
                    } else {
                        s.update_downloading.to_owned()
                    }
                }
                UpdatePhase::Verifying { .. } => s.update_verifying_short.to_owned(),
                UpdatePhase::Ready { .. } => s.update_ready_short.to_owned(),
                _ => i18n::fmt_update_available(&release.version),
            };
            let dot_color = match &self.update.phase {
                UpdatePhase::Error { .. } => p.danger,
                _ => p.online,
            };
            div()
                .id("sidebar-update-pill")
                .w_full()
                .cursor_pointer()
                .rounded(px(7.))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(if popover_open {
                    p.surface_active
                } else {
                    p.surface
                }))
                .hover(move |style| style.bg(rgb(p.surface_hover)))
                .px(px(9.))
                .py(px(6.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|desktop, _, _, cx| {
                    cx.stop_propagation();
                    desktop.update.popover_open = !desktop.update.popover_open;
                    cx.notify();
                }))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .size(px(6.))
                                .flex_none()
                                .rounded_full()
                                .bg(rgb(dot_color)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.ink))
                                .truncate()
                                .child(label),
                        ),
                )
                .child(
                    Icon::new(if popover_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronUp
                    })
                    .size(px(11.))
                    .flex_none()
                    .text_color(rgb(p.subtle)),
                )
                .into_any_element()
        } else {
            let current_ver = format!("v{}", env!("CARGO_PKG_VERSION"));
            let (status_label, clickable, is_err) = match &self.update.phase {
                UpdatePhase::Checking { manual: true } => (s.update_checking, false, false),
                UpdatePhase::UpToDate { .. } => (s.update_up_to_date, false, false),
                UpdatePhase::Error { .. } => (s.update_check_failed, true, true),
                _ => (s.check_for_updates, true, false),
            };
            div()
                .w_full()
                .px(px(4.))
                .py(px(2.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .font_family("monospace")
                        .text_color(rgb(p.subtle))
                        .child(current_ver),
                )
                .child(
                    div()
                        .id("sidebar-check-updates")
                        .min_w_0()
                        .text_size(px(11.))
                        .text_color(rgb(if is_err { p.danger } else { p.subtle }))
                        .truncate()
                        .when(clickable, |el| {
                            el.cursor_pointer()
                                .hover(move |style| style.text_color(rgb(p.ink)))
                                .on_click(cx.listener(|desktop, _, _, cx| {
                                    let wake = desktop.wake.clone();
                                    desktop.update.check_for_updates(true, wake);
                                    cx.notify();
                                }))
                        })
                        .child(status_label),
                )
                .into_any_element()
        };

        div()
            .relative()
            .w_full()
            .child(trigger_row)
            .when(popover_open, |container| {
                if let Some(release) = self.update.release() {
                    let card = self.update_popover_card(release, p, cx);
                    container.child(
                        div().absolute().top_0().left_0().w_0().h_0().child(
                            deferred(
                                anchored()
                                    .anchor(Corner::BottomLeft)
                                    .offset(point(px(0.), px(-8.)))
                                    .snap_to_window_with_margin(px(12.))
                                    .child(card),
                            )
                            .with_priority(15),
                        ),
                    )
                } else {
                    container
                }
            })
    }

    fn update_popover_card(
        &self,
        release: &ReleaseInfo,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let s = i18n::tr();
        let version_heading = format!("{} v{}", s.app_name, release.version);
        let source_label = match release.source {
            UpdateSource::Cnb => "CNB",
            UpdateSource::GitHub => "GitHub",
        };
        let notes_summary = summarize_release_notes(&release.notes, 5, 320);
        let has_asset = select_platform_asset(release).is_some();
        let fallback_url = if release.html_url.trim().is_empty() {
            FALLBACK_RELEASES_URL.to_owned()
        } else {
            release.html_url.clone()
        };

        let status_section = match &self.update.phase {
            UpdatePhase::Downloading {
                downloaded, total, ..
            } => {
                let (pct, frac, detail) = match total.filter(|&t| t > 0) {
                    Some(total_bytes) => {
                        let pct = ((*downloaded).saturating_mul(100) / total_bytes).min(100);
                        let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
                        let detail = format!(
                            "{pct}% · {} / {}",
                            format_transfer_bytes(*downloaded),
                            format_transfer_bytes(total_bytes)
                        );
                        (Some(pct), frac, detail)
                    }
                    None => (None, 0.35, format_transfer_bytes(*downloaded)),
                };
                let _ = pct;
                Some(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .overflow_hidden()
                                .bg(rgb(p.surface))
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac))
                                        .rounded_full()
                                        .bg(rgb(SESSION_ACCENT)),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(px(11.))
                                .child(div().text_color(rgb(p.muted)).child(s.update_downloading))
                                .child(
                                    div()
                                        .font_family("monospace")
                                        .text_color(rgb(p.subtle))
                                        .child(detail),
                                ),
                        ),
                )
            }
            UpdatePhase::Verifying { .. } => Some(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(0xD97706)))
                    .child(s.update_verifying_sha256),
            ),
            UpdatePhase::Ready {
                verified_path,
                launched,
                ..
            } => {
                let path_hint = if cfg!(target_os = "macos") {
                    if *launched {
                        s.update_opened_dmg.to_owned()
                    } else {
                        verified_path.display().to_string()
                    }
                } else if cfg!(target_os = "windows") {
                    if *launched {
                        s.update_launched_installer.to_owned()
                    } else {
                        verified_path.display().to_string()
                    }
                } else {
                    verified_path.display().to_string()
                };
                Some(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.online))
                                .child(div().size(px(6.)).rounded_full().bg(rgb(p.online)))
                                .child(s.update_sha256_verified),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(p.muted))
                                .child(path_hint),
                        ),
                )
            }
            UpdatePhase::Error { message, .. } => Some(
                div()
                    .w_full()
                    .rounded(px(6.))
                    .bg(rgb(p.danger_light))
                    .border_1()
                    .border_color(rgb(p.danger_border()))
                    .px(px(8.))
                    .py(px(6.))
                    .text_size(px(11.))
                    .text_color(rgb(p.danger))
                    .child(message.clone()),
            ),
            _ => None,
        };

        let is_busy = self.update.is_busy();
        let is_ready = matches!(self.update.phase, UpdatePhase::Ready { .. });
        let primary_label = if is_busy {
            if matches!(self.update.phase, UpdatePhase::Verifying { .. }) {
                s.update_verifying_short
            } else {
                s.update_downloading
            }
        } else if is_ready {
            if cfg!(target_os = "linux") {
                s.update_reveal_installer
            } else {
                s.update_open_installer
            }
        } else if !has_asset {
            s.update_open_releases
        } else {
            s.update_download_install
        };
        let fallback_url_primary = fallback_url.clone();
        let fallback_url_link = fallback_url;

        div()
            .id("update-popover-card")
            .occlude()
            .w(px(296.))
            .rounded(px(10.))
            .p(px(12.))
            .bg(rgb(p.canvas))
            .border_1()
            .border_color(rgb(p.border))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down_out(cx.listener(|desktop, _, _, cx| {
                if desktop.update.popover_open {
                    desktop.update.popover_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .w_full()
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
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .truncate()
                                    .child(version_heading),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(rgb(p.surface))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.muted))
                                    .child(source_label),
                            ),
                    )
                    .child(
                        div()
                            .id("update-popover-close")
                            .flex_none()
                            .size(px(20.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(p.subtle))
                            .hover(move |style| {
                                style.bg(rgb(p.surface_hover)).text_color(rgb(p.ink))
                            })
                            .on_click(cx.listener(|desktop, _, _, cx| {
                                cx.stop_propagation();
                                desktop.update.popover_open = false;
                                cx.notify();
                            }))
                            .child(Icon::new(IconName::Close).size(px(11.))),
                    ),
            )
            .when(!notes_summary.is_empty(), |card| {
                card.child(
                    div()
                        .id("update-notes-summary")
                        .w_full()
                        .max_h(px(104.))
                        .overflow_y_scroll()
                        .rounded(px(7.))
                        .bg(rgb(p.surface))
                        .px(px(9.))
                        .py(px(7.))
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(rgb(p.muted))
                        .child(notes_summary),
                )
            })
            .children(status_section)
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("update-primary-action")
                            .flex_1()
                            .h(px(30.))
                            .px(px(12.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(6.))
                            .when(!is_busy, |btn| {
                                btn.cursor_pointer()
                                    .bg(rgb(p.cta_bg))
                                    .hover(move |style| style.bg(rgb(p.cta_hover)))
                                    .active(move |style| style.bg(rgb(p.cta_active)))
                                    .text_color(rgb(p.cta_text))
                                    .on_click(cx.listener(move |desktop, _, _, cx| {
                                        cx.stop_propagation();
                                        if is_ready {
                                            let _ = desktop.update.open_verified_installer();
                                        } else if !has_asset {
                                            cx.open_url(&fallback_url_primary);
                                        } else {
                                            let wake = desktop.wake.clone();
                                            desktop.update.start_download_and_install(wake);
                                        }
                                        cx.notify();
                                    }))
                            })
                            .when(is_busy, |btn| {
                                btn.bg(rgb(p.surface))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .text_color(rgb(p.muted))
                            })
                            .child(download_icon().size(px(13.)).flex_none())
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(primary_label),
                            ),
                    )
                    .child(
                        div()
                            .id("update-release-page-link")
                            .flex_none()
                            .h(px(30.))
                            .px(px(8.))
                            .rounded(px(7.))
                            .cursor_pointer()
                            .hover(move |style| {
                                style.bg(rgb(p.surface_hover)).text_color(rgb(p.ink))
                            })
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.muted))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.open_url(&fallback_url_link);
                            }))
                            .child(s.update_releases_link)
                            .child(Icon::new(IconName::ExternalLink).size(px(10.))),
                    ),
            )
    }
}
