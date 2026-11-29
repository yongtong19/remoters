use gpui::{
    AnyElement, Context, Corner, Div, FontWeight, MouseButton, anchored, deferred, div, point,
    prelude::*, px, rgb, rgba,
};
use gpui_component::{
    Icon, IconName, Sizable, TitleBar,
    button::{Button, ButtonVariants},
    tooltip::Tooltip,
};
use remoters_core::network::discovery::DiscoveredHost;

use crate::{
    ActiveTab, Desktop, Role, SessionTab, SessionTabStatus,
    account_ui::AccountSelection,
    i18n::{self, Locale},
};

use super::theme::{
    APP_ICON_PNG_PATH, Palette, TITLEBAR_H, ThemePreference, os_icon, refresh_icon,
};

const CONNECTING_AMBER: u32 = 0xD97706;
const MACOS_TITLEBAR_LEFT_INSET: f32 = 80.0;
const MACOS_FULLSCREEN_EXTRA_INSET: f32 = 12.0;

impl Desktop {
    pub(super) fn title_bar(
        &self,
        sidebar_width: f32,
        has_sidebar: bool,
        fullscreen: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> TitleBar {
        let t = i18n::tr();
        let home_active = self.active_tab == ActiveTab::Home;
        let brand_slot_width = if cfg!(target_os = "macos") {
            let inset = MACOS_TITLEBAR_LEFT_INSET
                + if fullscreen {
                    MACOS_FULLSCREEN_EXTRA_INSET
                } else {
                    0.0
                };
            (sidebar_width - inset).max(0.)
        } else {
            sidebar_width
        };

        let home_tab = div()
            .id("tab-home")
            .h(px(26.))
            .flex_none()
            .cursor_pointer()
            .rounded(px(6.))
            .px(px(10.))
            .flex()
            .items_center()
            .text_xs()
            .font_weight(if home_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(rgb(if home_active { p.ink } else { p.muted }))
            .when(home_active, |el| el.bg(rgb(p.surface)))
            .when(!home_active, |el| {
                el.hover(move |style| style.bg(rgb(p.surface_hover)).text_color(rgb(p.ink)))
            })
            .on_click(cx.listener(|desktop, _, window, cx| {
                desktop.activate_tab(ActiveTab::Home, window, cx);
            }))
            .child(t.home_tab);

        let session_tabs: Vec<AnyElement> = self
            .sessions
            .iter()
            .map(|tab| self.session_tab_pill(tab, p, cx))
            .collect();

        let new_session_tip = t.new_session;
        let add_tab = div()
            .id("tab-new")
            .size(px(24.))
            .flex_none()
            .cursor_pointer()
            .rounded(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(p.muted))
            .hover(move |style| style.bg(rgb(p.surface_hover)).text_color(rgb(p.ink)))
            .tooltip(move |window, cx| Tooltip::new(new_session_tip).build(window, cx))
            .on_click(cx.listener(|desktop, _, window, cx| {
                desktop.open_new_session_tab(window, cx);
            }))
            .child(Icon::new(IconName::Plus).size(px(13.)));

        let theme_switcher = self.theme_switcher(p, cx);
        let lang_switcher = self.language_switcher(p, cx);

        let brand_slot = div()
            .id("titlebar-brand-slot")
            .h_full()
            .flex_none()
            .overflow_hidden()
            .px(px(12.))
            .when(has_sidebar, |el| {
                el.w(px(brand_slot_width))
                    .bg(rgb(p.sidebar))
                    .border_r_1()
                    .border_color(rgb(p.border))
            })
            .when(!has_sidebar, |el| el.bg(rgb(p.canvas)))
            .flex()
            .items_center()
            .child(
                div()
                    .id("titlebar-brand")
                    .min_w_0()
                    .when(has_sidebar, |el| el.w_full())
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .on_click(cx.listener(|desktop, _, window, cx| {
                        desktop.activate_tab(ActiveTab::Home, window, cx);
                    }))
                    .child(gpui::img(APP_ICON_PNG_PATH).size(px(20.)).flex_none())
                    .child(
                        div()
                            .min_w_0()
                            .when(has_sidebar, |el| el.flex_1())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.ink))
                            .truncate()
                            .child(t.app_name),
                    ),
            );

        TitleBar::new()
            .h(px(TITLEBAR_H))
            .when(!cfg!(target_os = "macos"), |bar| bar.pl(px(0.)))
            .when(cfg!(target_os = "macos") && has_sidebar, |bar| {
                bar.bg(rgb(p.sidebar))
            })
            .when(!has_sidebar, |bar| bar.bg(rgb(p.canvas)))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(brand_slot)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .h_full()
                            .bg(rgb(p.canvas))
                            .pl(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .overflow_hidden()
                            .child(home_tab)
                            .children(session_tabs)
                            .child(add_tab),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .h_full()
                    .bg(rgb(p.canvas))
                    .pr_3()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(theme_switcher)
                    .child(lang_switcher),
            )
    }

    fn theme_switcher(&self, p: Palette, cx: &mut Context<Self>) -> Button {
        let t = i18n::tr();
        let is_dark = p.is_dark();
        Button::new("theme-switcher")
            .ghost()
            .small()
            .h(px(24.))
            .w(px(26.))
            .px(px(0.))
            .rounded(px(6.))
            .icon(
                Icon::new(if is_dark {
                    IconName::Sun
                } else {
                    IconName::Moon
                })
                .size(px(13.))
                .text_color(rgb(p.muted)),
            )
            .tooltip(if is_dark {
                t.switch_to_light
            } else {
                t.switch_to_dark
            })
            .on_click(cx.listener(|desktop, _, window, cx| {
                cx.stop_propagation();
                desktop.locale_menu_open = false;
                let next = if super::theme::palette(window).is_dark() {
                    ThemePreference::Light
                } else {
                    ThemePreference::Dark
                };
                super::theme::set_theme_preference(next, Some(window), cx);
                cx.notify();
            }))
    }

    fn language_switcher(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let active_locale = i18n::locale();
        let menu_open = self.locale_menu_open;

        let trigger = div()
            .id("locale-switcher")
            .h(px(24.))
            .flex_none()
            .cursor_pointer()
            .rounded(px(6.))
            .px(px(8.))
            .bg(rgb(if menu_open { p.surface } else { p.canvas }))
            .hover(move |style| style.bg(rgb(p.surface)))
            .flex()
            .items_center()
            .gap(px(4.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |desktop, _, _, cx| {
                    cx.stop_propagation();
                    desktop.locale_menu_open = !menu_open;
                    cx.notify();
                }),
            )
            .child(
                Icon::new(IconName::Globe)
                    .size(px(12.))
                    .text_color(rgb(p.muted)),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if menu_open { p.ink } else { p.muted }))
                    .child(active_locale.short_label()),
            )
            .child(
                Icon::new(if menu_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size(px(10.))
                .text_color(rgb(p.subtle)),
            );

        div()
            .relative()
            .flex_none()
            .child(trigger)
            .when(menu_open, |container| {
                let items = Locale::ALL.into_iter().enumerate().map(|(index, loc)| {
                    let selected = loc == active_locale;
                    div()
                        .id(("locale-option", index))
                        .w_full()
                        .cursor_pointer()
                        .rounded(px(6.))
                        .px(px(9.))
                        .py(px(6.))
                        .bg(rgb(if selected { p.surface } else { p.canvas }))
                        .hover(move |style| {
                            style.bg(rgb(if selected { p.surface } else { p.surface_hover }))
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |desktop, _, window, cx| {
                            cx.stop_propagation();
                            desktop.set_locale(loc, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if selected { p.ink } else { p.muted }))
                                .child(loc.native_name()),
                        )
                        .when(selected, |row| {
                            row.child(
                                Icon::new(IconName::Check)
                                    .size(px(13.))
                                    .text_color(rgb(p.ink)),
                            )
                        })
                });

                let menu = div()
                    .id("locale-menu")
                    .occlude()
                    .w(px(164.))
                    .rounded(px(8.))
                    .p(px(4.))
                    .bg(rgb(p.canvas))
                    .border_1()
                    .border_color(rgb(p.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_mouse_down_out(cx.listener(|desktop, _, _, cx| {
                        if desktop.locale_menu_open {
                            desktop.locale_menu_open = false;
                            cx.notify();
                        }
                    }))
                    .children(items);

                container.child(
                    div().absolute().top_full().right_0().w_0().h_0().child(
                        deferred(
                            anchored()
                                .anchor(Corner::TopRight)
                                .offset(point(px(0.), px(6.)))
                                .snap_to_window_with_margin(px(8.))
                                .child(menu),
                        )
                        .with_priority(10),
                    ),
                )
            })
    }

    pub(super) fn session_tab_pill(
        &self,
        tab: &SessionTab,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab_id = tab.id;
        let active = self.active_tab == ActiveTab::Session(tab_id);
        let dot_color = match tab.status() {
            SessionTabStatus::Connecting | SessionTabStatus::Reconnecting => CONNECTING_AMBER,
            SessionTabStatus::Live => p.online,
            SessionTabStatus::Closed => p.danger,
        };
        div()
            .id(("tab-session", tab_id))
            .h(px(26.))
            .max_w(px(176.))
            .min_w(px(72.))
            .cursor_pointer()
            .rounded(px(6.))
            .pl(px(9.))
            .pr(px(5.))
            .flex()
            .items_center()
            .gap(px(6.))
            .when(active, |el| {
                el.bg(rgb(p.surface)).border_1().border_color(rgb(p.border))
            })
            .when(!active, |el| {
                el.border_1()
                    .border_color(rgba(0x00000000))
                    .hover(move |style| style.bg(rgb(p.surface_hover)))
            })
            .on_click(cx.listener(move |desktop, _, window, cx| {
                desktop.activate_tab(ActiveTab::Session(tab_id), window, cx);
            }))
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
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(rgb(if active { p.ink } else { p.muted }))
                    .truncate()
                    .child(tab.title.clone()),
            )
            .child(
                div()
                    .id(("tab-close", tab_id))
                    .size(px(16.))
                    .flex_none()
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(p.subtle))
                    .hover(move |style| style.bg(rgb(p.surface_active)).text_color(rgb(p.ink)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |desktop, _, window, cx| {
                        cx.stop_propagation();
                        desktop.close_session_tab(tab_id, window, cx);
                    }))
                    .child(Icon::new(IconName::Close).size(px(10.))),
            )
            .into_any_element()
    }

    pub(super) fn sidebar(&self, width: f32, p: Palette, cx: &mut Context<Self>) -> Div {
        let t = i18n::tr();
        let selected_address = self.address.read(cx).value().trim().to_string();
        let account_active = self.account.is_active_workspace();
        let navigation = [
            (
                Role::Connect,
                "nav-connect",
                t.nav_connect,
                IconName::ExternalLink,
                false,
            ),
            (
                Role::Share,
                "nav-share",
                t.nav_share,
                IconName::WindowRestore,
                self.is_sharing_active(),
            ),
            (
                Role::KvmSidecar,
                "nav-kvm-sidecar",
                t.nav_kvm_sidecar,
                IconName::LayoutDashboard,
                self.soft_kvm.is_enabled() || self.active_sidecar_badge().is_some(),
            ),
        ];

        let mut nearby_rows = Vec::with_capacity(self.discovered.len());
        for (index, host) in self.discovered.iter().enumerate() {
            nearby_rows.push(self.sidebar_device_row(index, host, &selected_address, p, cx));
        }

        div()
            .w(px(width))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(p.sidebar))
            .border_r_1()
            .border_color(rgb(p.border))
            .px(px(10.))
            .py(px(12.))
            .gap(px(12.))
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(self.account_sidebar_section(p, cx))
                    .child(div().h(px(1.)).mx(px(4.)).bg(rgb(p.border)))
                    .child(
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
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(p.subtle))
                                            .child(t.nearby_devices),
                                    )
                                    .child(
                                        Button::new("sidebar-refresh")
                                            .ghost()
                                            .xsmall()
                                            .icon(refresh_icon())
                                            .tooltip(t.scan_nearby_devices)
                                            .on_click(cx.listener(|desktop, _, _, cx| {
                                                desktop.refresh_discovered(cx);
                                            })),
                                    ),
                            )
                            .when(nearby_rows.is_empty(), |col| {
                                col.child(
                                    div()
                                        .px(px(10.))
                                        .py(px(5.))
                                        .text_xs()
                                        .text_color(rgb(p.subtle))
                                        .child(t.no_nearby_devices),
                                )
                            })
                            .children(nearby_rows),
                    )
                    .child(div().h(px(1.)).mx(px(4.)).bg(rgb(p.border)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .px(px(10.))
                                    .py(px(4.))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.subtle))
                                    .child(t.remote_section),
                            )
                            .children(navigation.into_iter().map(
                                |(role, id, title, icon, active_dot)| {
                                    let selected = !account_active && self.role == role;
                                    div()
                                        .id(id)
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
                                            if desktop.role != role
                                                || desktop.account.is_active_workspace()
                                            {
                                                desktop.role = role;
                                                desktop.account.selection = AccountSelection::None;
                                                desktop.account.pending_remove_device_id = None;
                                                desktop.status = None;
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
                                                .child(Icon::new(icon).size(px(15.)).text_color(
                                                    rgb(if selected { p.ink } else { p.muted }),
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(13.))
                                                        .font_weight(if selected {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(rgb(if selected {
                                                            p.ink
                                                        } else {
                                                            p.muted
                                                        }))
                                                        .truncate()
                                                        .child(title),
                                                ),
                                        )
                                        .when(active_dot, |row| {
                                            row.child(
                                                div()
                                                    .size(px(6.))
                                                    .flex_none()
                                                    .rounded_full()
                                                    .bg(rgb(p.online)),
                                            )
                                        })
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(self.sidebar_update_footer(p, cx))
                    .child(self.account_sidebar_footer(p, cx)),
            )
    }

    fn sidebar_device_row(
        &self,
        index: usize,
        host: &DiscoveredHost,
        selected_address: &str,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host_address = host.address.to_string();
        let selected = !self.account.is_active_workspace()
            && self.role == Role::Connect
            && selected_address == host_address;
        let host_clone = host.clone();
        div()
            .id(("sidebar-device", index))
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
            .on_click(cx.listener(move |desktop, _, window, cx| {
                desktop.role = Role::Connect;
                desktop.account.selection = AccountSelection::None;
                desktop.account.pending_remove_device_id = None;
                desktop.select_discovered(&host_clone, window, cx);
            }))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(
                        os_icon(&host.platform)
                            .size(px(15.))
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
                            .child(host.host_name.clone()),
                    ),
            )
            .child(
                div()
                    .size(px(6.))
                    .flex_none()
                    .rounded_full()
                    .bg(rgb(p.online)),
            )
            .into_any_element()
    }
}
