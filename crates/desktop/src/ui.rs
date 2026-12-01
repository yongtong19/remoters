mod approval_modal;
pub(crate) mod coherence_window;
mod connect;
mod kvm_sidecar;
mod replay_overlay;
mod session;
mod session_menu;
mod session_overlays;
mod share;
mod shell;
mod theme;
mod update;
mod widgets;

use gpui::{Context, Window, div, prelude::*, px, rgb};

use crate::{Desktop, Role};

#[allow(unused_imports)]
pub(crate) use session::cursor_style_for;
#[allow(unused_imports)]
pub(crate) use theme::{Palette, palette};

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) const TITLEBAR_HEIGHT: f32 = theme::TITLEBAR_H;
#[allow(unused_imports)]
pub use theme::{
    APP_ICON_PNG_BYTES, APP_ICON_PNG_PATH, CUSTOM_ICONS, REFRESH_CW_SVG, REFRESH_ICON_PATH,
    ThemePreference, brand_dual_screen_icon, configure_theme, download_icon, os_icon, os_icon_path,
    power_icon, refresh_icon, set_theme_preference, sync_theme, theme_preference,
};
#[allow(unused_imports)]
pub(crate) use widgets::{PreviewCardProps, field, muted, screen_preview_card};
#[allow(unused_imports)]
pub(crate) use widgets::{format_bitrate_choice, quality_mode_label, quality_summary_label};

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_os = "linux")]
        session::sync_linux_video_atlas(self.active_viewer(), window);
        self.sync_native_video_layer(window, cx);
        self.sync_window_input_mode(window);
        self.sync_share_qr_cache(window);
        let p = theme::palette(window);
        let fullscreen = window.is_fullscreen();
        let active_session = self.active_session();
        let native_video = self.is_native_video_visible();
        let narrow = f32::from(window.viewport_size().width) < 915.0;
        let sidebar_width = if narrow { 196. } else { 224. };
        let has_sidebar = active_session.is_none();
        let root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .when(!native_video, |el| el.bg(rgb(p.canvas)))
            .text_color(rgb(p.ink))
            .on_key_down(
                cx.listener(|desktop, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape"
                        && let Some(req) = desktop.pending_approvals().into_iter().next()
                        && !desktop.is_approval_responding(&req.request_id)
                    {
                        cx.stop_propagation();
                        desktop.respond_to_approval(req.request_id, false, false, cx);
                        return;
                    }
                    if desktop.handle_kvm_edge_lock_keydown(&event.keystroke, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if desktop.handle_session_replay_keydown(&event.keystroke, window, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .when(has_sidebar || !fullscreen, |root| {
                root.child(self.title_bar(sidebar_width, has_sidebar, fullscreen, p, cx))
            });
        let approval_overlay = self.approval_modal_overlay(p, cx);

        if let Some(tab) = active_session {
            return root
                .child(self.session_panel(tab, window, fullscreen, p, cx))
                .children(approval_overlay);
        }

        let padding = if narrow { 20. } else { 32. };
        let content = if self.account.is_active_workspace() {
            self.render_account_workspace(narrow, p, cx).into_any_element()
        } else {
            match (self.role, self.is_sharing_active()) {
                (Role::Connect, _) => self.connect_panel(narrow, p, cx).into_any_element(),
                (Role::Share, true) => self.invitation(narrow, p, cx).into_any_element(),
                (Role::Share, false) => self.share_panel(narrow, p, cx).into_any_element(),
                (Role::KvmSidecar, _) => self.kvm_sidecar_panel(narrow, p, cx).into_any_element(),
            }
        };

        root.child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.sidebar(sidebar_width, p, cx))
                .child(
                    div()
                        .id("workspace")
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .bg(rgb(p.canvas))
                        .overflow_y_scroll()
                        .px(px(padding))
                        .py(px(32.))
                        .child(content),
                ),
        )
        .children(approval_overlay)
    }
}
