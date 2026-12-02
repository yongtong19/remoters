use gpui::{Context, Div, FontWeight, div, prelude::*, px, rgb};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    input::Input,
};

use crate::{
    Desktop, i18n,
    ui::{Palette, field, muted},
};

use super::state::{AccountSelection, AuthMode};

impl Desktop {
    pub(super) fn account_auth_panel(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let s = i18n::tr();
        let is_register = self.account.auth_mode == AuthMode::Register;
        let busy = self.account.auth_busy;
        let show_totp = !is_register && self.account.totp_state.required;
        let totp_hint = self
            .account
            .totp_state
            .prompt
            .as_deref()
            .unwrap_or(s.totp_required_hint)
            .to_owned();

        let active_tab_bg = if p.is_dark() {
            p.surface_active
        } else {
            p.canvas
        };
        let sign_in_tab = ButtonCustomVariant::new(cx)
            .color(
                rgb(if !is_register {
                    active_tab_bg
                } else {
                    p.surface
                })
                .into(),
            )
            .foreground(rgb(if !is_register { p.ink } else { p.muted }).into())
            .hover(
                rgb(if !is_register {
                    active_tab_bg
                } else {
                    p.surface_hover
                })
                .into(),
            )
            .active(rgb(p.surface_active).into());
        let register_tab = ButtonCustomVariant::new(cx)
            .color(
                rgb(if is_register {
                    active_tab_bg
                } else {
                    p.surface
                })
                .into(),
            )
            .foreground(rgb(if is_register { p.ink } else { p.muted }).into())
            .hover(
                rgb(if is_register {
                    active_tab_bg
                } else {
                    p.surface_hover
                })
                .into(),
            )
            .active(rgb(p.surface_active).into());

        let form = div()
            .w_full()
            .max_w(px(420.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.ink))
                                    .child(if is_register {
                                        s.create_account
                                    } else {
                                        s.sign_in
                                    }),
                            )
                            .child(muted(s.auth_subtitle, p)),
                    )
                    .child(
                        div()
                            .w_full()
                            .p(px(2.))
                            .rounded(px(8.))
                            .bg(rgb(p.surface))
                            .border_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                Button::new("auth-mode-signin")
                                    .custom(sign_in_tab)
                                    .small()
                                    .flex_1()
                                    .label(s.sign_in)
                                    .disabled(busy)
                                    .on_click(cx.listener(|desktop, _, _, cx| {
                                        desktop.account.auth_mode = AuthMode::SignIn;
                                        desktop.account.auth_error = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("auth-mode-register")
                                    .custom(register_tab)
                                    .small()
                                    .flex_1()
                                    .label(s.create_account)
                                    .disabled(busy)
                                    .on_click(cx.listener(|desktop, _, window, cx| {
                                        desktop.account.auth_mode = AuthMode::Register;
                                        desktop.account.auth_error = None;
                                        desktop.account.reset_totp(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(field(
                        s.server_url,
                        Input::new(&self.account.server_url)
                            .h(px(30.))
                            .text_size(px(13.))
                            .w_full()
                            .bg(rgb(p.input_bg)),
                        p,
                    ))
                    .child(field(
                        s.username,
                        Input::new(&self.account.username)
                            .h(px(30.))
                            .text_size(px(13.))
                            .w_full()
                            .bg(rgb(p.input_bg)),
                        p,
                    ))
                    .when(is_register, |form| {
                        form.child(field(
                            s.display_name,
                            Input::new(&self.account.display_name)
                                .h(px(30.))
                                .text_size(px(13.))
                                .w_full()
                                .bg(rgb(p.input_bg)),
                            p,
                        ))
                    })
                    .child(field(
                        s.password,
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Input::new(&self.account.password)
                                    .h(px(30.))
                                    .text_size(px(13.))
                                    .flex_1()
                                    .min_w_0()
                                    .bg(rgb(p.input_bg)),
                            )
                            .child(
                                Button::new("auth-toggle-password")
                                    .ghost()
                                    .small()
                                    .flex_none()
                                    .tooltip(if self.account.show_password {
                                        s.hide_password
                                    } else {
                                        s.show_password
                                    })
                                    .icon(if self.account.show_password {
                                        IconName::EyeOff
                                    } else {
                                        IconName::Eye
                                    })
                                    .on_click(cx.listener(|desktop, _, window, cx| {
                                        desktop.account.show_password =
                                            !desktop.account.show_password;
                                        let show = desktop.account.show_password;
                                        desktop.account.password.update(cx, |input, cx| {
                                            input.set_masked(!show, window, cx);
                                        });
                                        cx.notify();
                                    })),
                            ),
                        p,
                    ))
                    .when(is_register, |form| {
                        form.child(field(
                            s.invite_code,
                            Input::new(&self.account.invite_code)
                                .h(px(30.))
                                .text_size(px(13.))
                                .w_full()
                                .bg(rgb(p.input_bg)),
                            p,
                        ))
                    })
                    .when(show_totp, |form| {
                        form.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(field(
                                    s.totp_code,
                                    Input::new(&self.account.totp_code)
                                        .h(px(30.))
                                        .text_size(px(13.))
                                        .font_family("monospace")
                                        .w_full()
                                        .bg(rgb(p.input_bg)),
                                    p,
                                ))
                                .child(muted(totp_hint, p)),
                        )
                    })
                    .when_some(self.account.auth_error.as_ref(), |form, error| {
                        form.child(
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
                                        .child(error.clone()),
                                ),
                        )
                    })
                    .child(
                        div()
                            .pt(px(4.))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("auth-cancel")
                                    .ghost()
                                    .small()
                                    .h(px(30.))
                                    .child(div().text_size(px(13.)).child(s.cancel))
                                    .disabled(busy)
                                    .on_click(cx.listener(|desktop, _, window, cx| {
                                        desktop.account.selection = AccountSelection::None;
                                        desktop.account.auth_error = None;
                                        desktop.account.reset_totp(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("auth-submit")
                                    .primary()
                                    .small()
                                    .h(px(30.))
                                    .px(px(14.))
                                    .disabled(busy)
                                    .when(busy, |btn| btn.icon(IconName::LoaderCircle))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(if busy {
                                                if is_register {
                                                    s.creating_account
                                                } else {
                                                    s.signing_in
                                                }
                                            } else if is_register {
                                                s.create_account
                                            } else {
                                                s.sign_in
                                            }),
                                    )
                                    .on_click(cx.listener(|desktop, _, _, cx| {
                                        desktop.account.submit_auth(cx);
                                    })),
                            ),
                    ),
            );

        div().w_full().flex().flex_col().child(form)
    }
}
