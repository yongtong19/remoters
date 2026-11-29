use std::collections::HashSet;
use std::time::Instant;

use gpui::{Context, KeyBinding, Keystroke, Modifiers, NoAction, Pixels, ScrollDelta, Window};
use remoters_core::{Button, Input, Point};

use crate::i18n;

use super::state::Desktop;

pub(crate) const REMOTE_SCREEN_KEY_CONTEXT: &str = "RemoteScreen";

const REMOTE_PASSTHROUGH_KEYS: [&str; 4] = ["tab", "shift-tab", "cmd-alt-i", "ctrl-shift-i"];

/// Keybindings in [`REMOTE_SCREEN_KEY_CONTEXT`] that shadow window-level focus
/// navigation (`Tab` / `Shift-Tab`) and inspector shortcuts with [`NoAction`] so
/// those keystrokes reach the remote desktop session handler untouched.
pub(crate) fn remote_screen_passthrough_bindings() -> Vec<KeyBinding> {
    REMOTE_PASSTHROUGH_KEYS
        .into_iter()
        .map(|keystroke| KeyBinding::new(keystroke, NoAction, Some(REMOTE_SCREEN_KEY_CONTEXT)))
        .collect()
}

impl Desktop {
    pub(crate) fn send(&mut self, input: Input, window: &mut Window, cx: &mut Context<Self>) {
        match input {
            Input::Move(at) => {
                if self.last_sent_move == Some(at) {
                    return;
                }
                self.last_sent_move = Some(at);
            }
            _ => {
                self.last_sent_move = None;
                if let Some(tab) = self.active_session_mut()
                    && tab.closed_notice.is_none()
                {
                    tab.viewer.static_overlay.note_local_input(Instant::now());
                }
            }
        }
        let delivery_failed = self
            .active_session()
            .is_some_and(|tab| tab.closed_notice.is_none() && !tab.viewer.connection.input(input));
        if delivery_failed {
            if let Some(tab) = self.active_session_mut() {
                tab.viewer.controlling = false;
                tab.viewer.session_menu_open = false;
                tab.viewer.menu_drag = None;
                tab.closed_notice = Some((i18n::tr().session_disconnected.into(), true));
            }
            self.pressed_buttons.clear();
            self.modifiers = [false; 4];
            self.platform_chord_keys.clear();
            self.last_sent_move = None;
            self.screen_bounds.set(None);
            self.sync_session_audio_mute();
            self.sync_window_input_mode(window);
            cx.notify();
        }
    }

    pub(crate) fn sync_window_input_mode(&self, window: &Window) {
        let preserve = self.active_viewer().is_some_and(|viewer| {
            should_preserve_ctrl_left_click(viewer.controlling, viewer.menu_drag.is_some())
        });
        window.set_preserve_ctrl_left_click(preserve);
    }

    pub(crate) fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_with_reason(true, window, cx);
    }

    pub(crate) fn suspend_for_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_with_reason(false, window, cx);
    }

    fn release_with_reason(
        &mut self,
        paused_by_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(viewer) = self.active_viewer_mut() {
            viewer.auto_control_armed = false;
            if paused_by_user {
                viewer.paused_by_user = true;
                viewer.blur_suspended = false;
            } else {
                viewer.blur_suspended = true;
            }
        }
        self.send(Input::Release, window, cx);
        if let Some(viewer) = self.active_viewer_mut() {
            viewer.controlling = false;
            viewer.local_cursor_pos = None;
        }
        self.pressed_buttons.clear();
        self.modifiers = [false; 4];
        self.platform_chord_keys.clear();
        self.last_sent_move = None;
        self.sync_window_input_mode(window);
        cx.notify();
    }

    pub(crate) fn change_modifiers(
        &mut self,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_controlling() {
            return;
        }
        let inputs = collect_modifier_inputs(
            &mut self.modifiers,
            &mut self.platform_chord_keys,
            modifiers,
        );
        for input in inputs {
            if !self.is_controlling() {
                break;
            }
            self.send(input, window, cx);
        }
    }

    pub(crate) fn key(
        &mut self,
        key: &Keystroke,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(viewer) = self.active_viewer() else {
            return;
        };
        if !viewer.controlling || viewer.menu_drag.is_some() {
            return;
        }
        if down && key.key == "escape" && key.modifiers.control && key.modifiers.alt {
            self.release(window, cx);
            cx.stop_propagation();
            return;
        }
        if down && is_coherence_hotkey(key) {
            self.toggle_coherence_mode(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if down && self.handle_kvm_edge_lock_keydown(key, cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if down && self.handle_replay_hotkey(key, window, cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if down
            && key.key.eq_ignore_ascii_case("h")
            && key.modifiers.control
            && key.modifiers.alt
            && !key.modifiers.shift
            && !key.modifiers.platform
        {
            if let Some(viewer) = self.active_viewer_mut() {
                viewer.control_bar_hidden = !viewer.control_bar_hidden;
                if viewer.control_bar_hidden {
                    viewer.session_menu_open = false;
                    viewer.menu_drag = None;
                    viewer.pill_hovered = false;
                } else {
                    viewer.pill_active_at = Instant::now();
                    viewer.pill_dimmed = false;
                }
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let Some(mapped) = wire_key_info(&key.key) else {
            window.prevent_default();
            cx.stop_propagation();
            return;
        };
        let effective_modifiers = resolve_key_modifiers(key.modifiers, mapped);
        self.change_modifiers(effective_modifiers, window, cx);
        if self.is_controlling() {
            let code = mapped.code;
            let needs_release_before_press = track_platform_chord_key(
                &mut self.platform_chord_keys,
                code,
                down,
                effective_modifiers.platform || self.modifiers[3],
            );
            if needs_release_before_press {
                self.send(Input::Key { code, down: false }, window, cx);
                if !self.is_controlling() {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
            }
            self.send(Input::Key { code, down }, window, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(crate) fn normalized_coordinates(
        &self,
        pos: gpui::Point<Pixels>,
        clamp: bool,
    ) -> Option<(f32, f32)> {
        let area = self.screen_bounds.get()?;
        let frame = self.active_viewer()?.frame.as_ref()?;
        normalized_video_point(area, frame.width, frame.height, pos, clamp)
    }

    pub(crate) fn coordinates(&self, pos: gpui::Point<Pixels>, clamp: bool) -> Option<Point> {
        let (x, y) = self.normalized_coordinates(pos, clamp)?;
        Some(Point {
            x: (x * 65535.0).round() as u16,
            y: (y * 65535.0).round() as u16,
        })
    }

    pub(crate) fn mouse_button(
        &mut self,
        button: Button,
        down: bool,
        at: gpui::Point<Pixels>,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(viewer) = self.active_viewer() else {
            return;
        };
        if !viewer.controlling || viewer.menu_drag.is_some() {
            return;
        }
        let Some(at) = self.coordinates(at, !down) else {
            return;
        };
        if down {
            window.focus(&self.remote_focus);
        }
        let inputs = collect_mouse_button_inputs(
            &mut self.pressed_buttons,
            &mut self.modifiers,
            &mut self.platform_chord_keys,
            button,
            down,
            at,
            modifiers,
        );
        for input in inputs {
            if !self.is_controlling() {
                break;
            }
            self.send(input, window, cx);
        }
    }

    pub(crate) fn scroll(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(viewer) = self.active_viewer() else {
            return;
        };
        if !viewer.controlling || viewer.menu_drag.is_some() {
            return;
        }
        let Some(at) = self.coordinates(event.position, false) else {
            return;
        };
        let units = match event.delta {
            ScrollDelta::Pixels(delta) => delta.map(|v| f32::from(v) * 4.0),
            ScrollDelta::Lines(delta) => delta.map(|v| v * 120.0),
        };
        self.send(
            Input::Scroll {
                at,
                vertical: scroll_units(units.y),
                horizontal: scroll_units(-units.x),
            },
            window,
            cx,
        );
    }

    pub(crate) fn handle_replay_hotkey(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.active_session() else {
            return false;
        };
        if tab.closed_notice.is_some() || tab.reconnecting.is_some() {
            return false;
        }
        let is_save = is_save_replay_hotkey(key);
        let is_rewind = is_instant_rewind_hotkey(key);
        if is_save {
            self.save_instant_replay(window, cx);
            return true;
        }
        if is_rewind {
            self.toggle_instant_rewind(window, cx);
            return true;
        }
        false
    }

    pub(crate) fn handle_session_replay_keydown(
        &mut self,
        key: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if is_coherence_hotkey(key)
            && self
                .active_session()
                .is_some_and(|tab| tab.closed_notice.is_none() && tab.reconnecting.is_none())
        {
            self.toggle_coherence_mode(window, cx);
            return true;
        }
        if self.handle_replay_hotkey(key, window, cx) {
            return true;
        }
        let is_rewound = self
            .active_viewer()
            .is_some_and(|viewer| viewer.rewind.is_some());
        if !is_rewound {
            return false;
        }
        if !key.modifiers.control && !key.modifiers.alt && !key.modifiers.platform {
            match key.key.as_str() {
                "escape" => {
                    self.exit_instant_rewind(window, cx);
                    return true;
                }
                "space" | " " => {
                    self.rewind_toggle_playing(cx);
                    return true;
                }
                "left" => {
                    self.rewind_step_seconds(-5, cx);
                    return true;
                }
                "right" => {
                    self.rewind_step_seconds(5, cx);
                    return true;
                }
                _ => {}
            }
        }
        false
    }
    pub(crate) fn coherence_send_input(&mut self, tab_id: u64, input: Input) {
        if let Input::Move(at) = input {
            if self.last_sent_move == Some(at) {
                return;
            }
            self.last_sent_move = Some(at);
        } else {
            self.last_sent_move = None;
        }
        if let Some(tab) = self.sessions.iter_mut().find(|t| t.id == tab_id)
            && tab.closed_notice.is_none()
            && tab.viewer.can_control
        {
            let _ = tab.viewer.connection.input(input);
        }
    }

    pub(crate) fn coherence_forward_modifiers(
        &mut self,
        tab_id: u64,
        modifiers: Modifiers,
        host_os: crate::coherence::RemoteHostOs,
    ) {
        let translated = crate::coherence::translate_coherence_modifiers(
            modifiers,
            cfg!(target_os = "macos"),
            host_os,
        );
        let inputs = collect_modifier_inputs(
            &mut self.modifiers,
            &mut self.platform_chord_keys,
            translated,
        );
        for input in inputs {
            self.coherence_send_input(tab_id, input);
        }
    }

    pub(crate) fn coherence_forward_key(
        &mut self,
        tab_id: u64,
        key: &Keystroke,
        down: bool,
        host_os: crate::coherence::RemoteHostOs,
    ) {
        let Some(mapped) = wire_key_info(&key.key) else {
            return;
        };
        let translated_mods = crate::coherence::translate_coherence_modifiers(
            resolve_key_modifiers(key.modifiers, mapped),
            cfg!(target_os = "macos"),
            host_os,
        );
        let mod_inputs = collect_modifier_inputs(
            &mut self.modifiers,
            &mut self.platform_chord_keys,
            translated_mods,
        );
        for input in mod_inputs {
            self.coherence_send_input(tab_id, input);
        }
        let code = mapped.code;
        let needs_release_before_press = track_platform_chord_key(
            &mut self.platform_chord_keys,
            code,
            down,
            translated_mods.platform || self.modifiers[3],
        );
        if needs_release_before_press {
            self.coherence_send_input(tab_id, Input::Key { code, down: false });
        }
        self.coherence_send_input(tab_id, Input::Key { code, down });
    }

    pub(crate) fn coherence_forward_mouse_button(
        &mut self,
        tab_id: u64,
        button: Button,
        down: bool,
        at: Point,
        modifiers: Modifiers,
        host_os: crate::coherence::RemoteHostOs,
    ) {
        let translated = crate::coherence::translate_coherence_modifiers(
            modifiers,
            cfg!(target_os = "macos"),
            host_os,
        );
        let inputs = collect_mouse_button_inputs(
            &mut self.pressed_buttons,
            &mut self.modifiers,
            &mut self.platform_chord_keys,
            button,
            down,
            at,
            translated,
        );
        for input in inputs {
            self.coherence_send_input(tab_id, input);
        }
    }
}

pub(crate) fn is_coherence_hotkey(key: &Keystroke) -> bool {
    if !key.key.eq_ignore_ascii_case("c") {
        return false;
    }
    let ctrl_alt = key.modifiers.control
        && key.modifiers.alt
        && !key.modifiers.shift
        && !key.modifiers.platform;
    let cmd_shift = cfg!(target_os = "macos")
        && key.modifiers.platform
        && key.modifiers.shift
        && !key.modifiers.control
        && !key.modifiers.alt;
    ctrl_alt || cmd_shift
}

pub(crate) fn is_save_replay_hotkey(key: &Keystroke) -> bool {
    if !key.key.eq_ignore_ascii_case("s") {
        return false;
    }
    let ctrl_alt = key.modifiers.control
        && key.modifiers.alt
        && !key.modifiers.shift
        && !key.modifiers.platform;
    let cmd_shift = cfg!(target_os = "macos")
        && key.modifiers.platform
        && key.modifiers.shift
        && !key.modifiers.control
        && !key.modifiers.alt;
    ctrl_alt || cmd_shift
}

pub(crate) fn is_instant_rewind_hotkey(key: &Keystroke) -> bool {
    if !key.key.eq_ignore_ascii_case("r") {
        return false;
    }
    let ctrl_alt = key.modifiers.control
        && key.modifiers.alt
        && !key.modifiers.shift
        && !key.modifiers.platform;
    let cmd_shift = cfg!(target_os = "macos")
        && key.modifiers.platform
        && key.modifiers.shift
        && !key.modifiers.control
        && !key.modifiers.alt;
    ctrl_alt || cmd_shift
}

fn normalized_video_point(
    area: gpui::Bounds<Pixels>,
    frame_width: u32,
    frame_height: u32,
    pos: gpui::Point<Pixels>,
    clamp: bool,
) -> Option<(f32, f32)> {
    if frame_width == 0 || frame_height == 0 {
        return None;
    }
    let factor = (f32::from(area.size.width) / frame_width as f32)
        .min(f32::from(area.size.height) / frame_height as f32);
    if factor <= 0.0 {
        return None;
    }
    let w = frame_width as f32 * factor;
    let h = frame_height as f32 * factor;
    let x = (f32::from(pos.x - area.origin.x) - (f32::from(area.size.width) - w) / 2.0) / w;
    let y = (f32::from(pos.y - area.origin.y) - (f32::from(area.size.height) - h) / 2.0) / h;
    if !clamp && (!(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y)) {
        return None;
    }
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
}

fn should_preserve_ctrl_left_click(controlling: bool, menu_dragging: bool) -> bool {
    controlling && !menu_dragging
}

fn collect_modifier_inputs(
    state: &mut [bool; 4],
    platform_chord_keys: &mut HashSet<u16>,
    modifiers: Modifiers,
) -> Vec<Input> {
    let mut inputs = Vec::new();
    for (index, (down, code)) in [
        (modifiers.shift, 0xA0),
        (modifiers.control, 0xA2),
        (modifiers.alt, 0xA4),
        (modifiers.platform, 0x5B),
    ]
    .into_iter()
    .enumerate()
    {
        let prev = state[index];
        if prev != down {
            if index == 3 {
                for chord_code in
                    drain_released_platform_chord_keys(platform_chord_keys, prev, down)
                {
                    inputs.push(Input::Key {
                        code: chord_code,
                        down: false,
                    });
                }
            }
            state[index] = down;
            inputs.push(Input::Key { code, down });
        }
    }
    inputs
}

fn collect_mouse_button_inputs(
    pressed_buttons: &mut HashSet<Button>,
    modifiers_state: &mut [bool; 4],
    platform_chord_keys: &mut HashSet<u16>,
    button: Button,
    down: bool,
    at: Point,
    modifiers: Modifiers,
) -> Vec<Input> {
    let changed = if down {
        pressed_buttons.insert(button)
    } else {
        pressed_buttons.remove(&button)
    };
    if !changed {
        return Vec::new();
    }
    let mut inputs = collect_modifier_inputs(modifiers_state, platform_chord_keys, modifiers);
    inputs.push(Input::Button { at, button, down });
    inputs
}

pub(crate) fn scroll_units(amount: f32) -> i16 {
    amount.clamp(-1200.0, 1200.0).round() as i16
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WireKey {
    code: u16,
    implied_shift: bool,
}

fn wire_key_info(key: &str) -> Option<WireKey> {
    match key.as_bytes() {
        [ch @ b'a'..=b'z'] => {
            return Some(WireKey {
                code: u16::from(ch.to_ascii_uppercase()),
                implied_shift: false,
            });
        }
        [ch @ b'A'..=b'Z'] => {
            return Some(WireKey {
                code: u16::from(*ch),
                implied_shift: true,
            });
        }
        [ch @ b'0'..=b'9'] => {
            return Some(WireKey {
                code: u16::from(*ch),
                implied_shift: false,
            });
        }
        _ => {}
    }
    if let Some(number) = key
        .strip_prefix('f')
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|n| (1..=12).contains(n))
    {
        return Some(WireKey {
            code: 0x6F + number,
            implied_shift: false,
        });
    }
    let (code, implied_shift) = match key {
        "backspace" => (0x08, false),
        "tab" => (0x09, false),
        "enter" => (0x0D, false),
        "escape" => (0x1B, false),
        "space" => (0x20, false),
        "pageup" => (0x21, false),
        "pagedown" => (0x22, false),
        "end" => (0x23, false),
        "home" => (0x24, false),
        "left" => (0x25, false),
        "up" => (0x26, false),
        "right" => (0x27, false),
        "down" => (0x28, false),
        "insert" => (0x2D, false),
        "delete" => (0x2E, false),
        ";" => (0xBA, false),
        "=" => (0xBB, false),
        "," => (0xBC, false),
        "-" => (0xBD, false),
        "." => (0xBE, false),
        "/" => (0xBF, false),
        "`" => (0xC0, false),
        "[" => (0xDB, false),
        "\\" => (0xDC, false),
        "]" => (0xDD, false),
        "'" => (0xDE, false),
        "!" => (0x31, true),
        "@" => (0x32, true),
        "#" => (0x33, true),
        "$" => (0x34, true),
        "%" => (0x35, true),
        "^" => (0x36, true),
        "&" => (0x37, true),
        "*" => (0x38, true),
        "(" => (0x39, true),
        ")" => (0x30, true),
        ":" => (0xBA, true),
        "+" => (0xBB, true),
        "<" => (0xBC, true),
        "_" => (0xBD, true),
        ">" => (0xBE, true),
        "?" => (0xBF, true),
        "~" => (0xC0, true),
        "{" => (0xDB, true),
        "|" => (0xDC, true),
        "}" => (0xDD, true),
        "\"" => (0xDE, true),
        _ => return None,
    };
    Some(WireKey {
        code,
        implied_shift,
    })
}

#[cfg(test)]
fn wire_key(key: &str) -> Option<u16> {
    wire_key_info(key).map(|mapped| mapped.code)
}

fn resolve_key_modifiers(mut modifiers: Modifiers, key: WireKey) -> Modifiers {
    if key.implied_shift {
        modifiers.shift = true;
    }
    modifiers
}

fn track_platform_chord_key(
    chord_keys: &mut HashSet<u16>,
    code: u16,
    down: bool,
    platform_held: bool,
) -> bool {
    if down {
        let was_stuck = chord_keys.remove(&code);
        if platform_held {
            chord_keys.insert(code);
        }
        was_stuck
    } else {
        chord_keys.remove(&code);
        false
    }
}

fn drain_released_platform_chord_keys(
    chord_keys: &mut HashSet<u16>,
    prev_platform: bool,
    next_platform: bool,
) -> Vec<u16> {
    if !prev_platform || next_platform || chord_keys.is_empty() {
        return Vec::new();
    }
    let mut codes: Vec<u16> = chord_keys.drain().collect();
    codes.sort_unstable();
    codes
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui::Modifiers;
    use remoters_core::{Button, Input, Point};

    use super::{
        WireKey, collect_modifier_inputs, collect_mouse_button_inputs,
        drain_released_platform_chord_keys, resolve_key_modifiers, should_preserve_ctrl_left_click,
        track_platform_chord_key, wire_key, wire_key_info,
    };

    #[test]
    fn preserve_ctrl_left_click_only_during_active_remote_control() {
        assert!(should_preserve_ctrl_left_click(true, false));
        assert!(!should_preserve_ctrl_left_click(true, true));
        assert!(!should_preserve_ctrl_left_click(false, false));
        assert!(!should_preserve_ctrl_left_click(false, true));
    }

    #[test]
    fn ctrl_left_click_syncs_control_modifier_and_sends_left_button() {
        let mut pressed = HashSet::new();
        let mut modifiers = [false; 4];
        let mut chords = HashSet::new();
        let at = Point { x: 1200, y: 3400 };
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::none()
        };

        // Even if Control was held before remote_focus received ModifiersChanged,
        // Ctrl+Left-Down emits VK_LCONTROL press before Button::Left press.
        let down_inputs = collect_mouse_button_inputs(
            &mut pressed,
            &mut modifiers,
            &mut chords,
            Button::Left,
            true,
            at,
            ctrl,
        );
        assert_eq!(
            down_inputs,
            vec![
                Input::Key {
                    code: 0xA2,
                    down: true,
                },
                Input::Button {
                    at,
                    button: Button::Left,
                    down: true,
                },
            ]
        );
        assert!(modifiers[1]);
        assert!(pressed.contains(&Button::Left));

        // Releasing Left while Control stays held emits only Button::Left release.
        let up_inputs = collect_mouse_button_inputs(
            &mut pressed,
            &mut modifiers,
            &mut chords,
            Button::Left,
            false,
            at,
            ctrl,
        );
        assert_eq!(
            up_inputs,
            vec![Input::Button {
                at,
                button: Button::Left,
                down: false,
            }]
        );
        assert!(modifiers[1]);
        assert!(pressed.is_empty());

        // Releasing Control afterward emits VK_LCONTROL release.
        let mod_up = collect_modifier_inputs(&mut modifiers, &mut chords, Modifiers::none());
        assert_eq!(
            mod_up,
            vec![Input::Key {
                code: 0xA2,
                down: false,
            }]
        );
        assert!(!modifiers[1]);
    }

    #[test]
    fn ctrl_released_before_left_up_releases_both_without_sticking() {
        let mut pressed = HashSet::new();
        let mut modifiers = [false; 4];
        let mut chords = HashSet::new();
        let at = Point { x: 500, y: 600 };
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::none()
        };

        assert_eq!(
            collect_modifier_inputs(&mut modifiers, &mut chords, ctrl),
            vec![Input::Key {
                code: 0xA2,
                down: true,
            }]
        );
        // Control already down -> only Button::Left press is sent.
        assert_eq!(
            collect_mouse_button_inputs(
                &mut pressed,
                &mut modifiers,
                &mut chords,
                Button::Left,
                true,
                at,
                ctrl,
            ),
            vec![Input::Button {
                at,
                button: Button::Left,
                down: true,
            }]
        );
        // Control released before Left button up -> releases VK_LCONTROL then Button::Left.
        assert_eq!(
            collect_mouse_button_inputs(
                &mut pressed,
                &mut modifiers,
                &mut chords,
                Button::Left,
                false,
                at,
                Modifiers::none(),
            ),
            vec![
                Input::Key {
                    code: 0xA2,
                    down: false,
                },
                Input::Button {
                    at,
                    button: Button::Left,
                    down: false,
                },
            ]
        );
        assert!(pressed.is_empty());
        assert_eq!(modifiers, [false; 4]);
    }

    #[test]
    fn right_click_and_cmd_left_click_keep_distinct_buttons_and_modifiers() {
        let mut pressed = HashSet::new();
        let mut modifiers = [false; 4];
        let mut chords = HashSet::new();
        let at = Point { x: 800, y: 900 };

        // Normal Right-Click sends Button::Right without touching modifiers.
        assert_eq!(
            collect_mouse_button_inputs(
                &mut pressed,
                &mut modifiers,
                &mut chords,
                Button::Right,
                true,
                at,
                Modifiers::none(),
            ),
            vec![Input::Button {
                at,
                button: Button::Right,
                down: true,
            }]
        );
        assert_eq!(
            collect_mouse_button_inputs(
                &mut pressed,
                &mut modifiers,
                &mut chords,
                Button::Right,
                false,
                at,
                Modifiers::none(),
            ),
            vec![Input::Button {
                at,
                button: Button::Right,
                down: false,
            }]
        );

        // Cmd+Left-Click maps platform modifier to VK_LWIN (0x5B) + Button::Left.
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::none()
        };
        assert_eq!(
            collect_mouse_button_inputs(
                &mut pressed,
                &mut modifiers,
                &mut chords,
                Button::Left,
                true,
                at,
                cmd,
            ),
            vec![
                Input::Key {
                    code: 0x5B,
                    down: true,
                },
                Input::Button {
                    at,
                    button: Button::Left,
                    down: true,
                },
            ]
        );
        assert_eq!(
            collect_mouse_button_inputs(
                &mut pressed,
                &mut modifiers,
                &mut chords,
                Button::Left,
                false,
                at,
                cmd,
            ),
            vec![Input::Button {
                at,
                button: Button::Left,
                down: false,
            }]
        );

        // Unmatched mouse-up (e.g. mouse_up_out for an unpressed button) emits nothing.
        assert!(
            collect_mouse_button_inputs(
                &mut pressed,
                &mut modifiers,
                &mut chords,
                Button::Middle,
                false,
                at,
                Modifiers::none(),
            )
            .is_empty()
        );
        assert!(modifiers[3]);
    }

    #[test]
    fn platform_chord_keys_release_when_command_releases_and_before_repress() {
        let mut chord_keys = HashSet::new();
        let c = wire_key("c").expect("c maps to VK_C");
        let v = wire_key("v").expect("v maps to VK_V");

        // Cmd+C pressed without a keyUp: tracked in chord_keys.
        assert!(!track_platform_chord_key(&mut chord_keys, c, true, true));
        assert!(chord_keys.contains(&c));

        // Re-pressing Cmd+C before Command releases forces a synthetic release first.
        assert!(track_platform_chord_key(&mut chord_keys, c, true, true));
        assert!(chord_keys.contains(&c));

        // Pressing Cmd+V adds V alongside C.
        assert!(!track_platform_chord_key(&mut chord_keys, v, true, true));

        // While Command stays held, nothing is drained.
        assert!(drain_released_platform_chord_keys(&mut chord_keys, true, true).is_empty());

        // Releasing Command drains all stuck chord keys deterministically.
        let released = drain_released_platform_chord_keys(&mut chord_keys, true, false);
        assert_eq!(released, vec![c, v]);
        assert!(chord_keys.is_empty());

        // Normal keyUp clears tracking cleanly.
        assert!(!track_platform_chord_key(&mut chord_keys, c, true, true));
        assert!(!track_platform_chord_key(&mut chord_keys, c, false, true));
        assert!(drain_released_platform_chord_keys(&mut chord_keys, true, false).is_empty());
    }

    #[test]
    fn wire_key_maps_h_and_escape_shortcuts() {
        assert_eq!(wire_key("h"), Some(0x48));
        assert_eq!(wire_key("H"), Some(0x48));
        assert_eq!(wire_key("escape"), Some(0x1B));
    }

    #[test]
    fn shifted_symbols_map_to_base_vk_with_implied_shift() {
        let shifted = [
            ("!", 0x31),
            ("@", 0x32),
            ("#", 0x33),
            ("$", 0x34),
            ("%", 0x35),
            ("^", 0x36),
            ("&", 0x37),
            ("*", 0x38),
            ("(", 0x39),
            (")", 0x30),
            (":", 0xBA),
            ("+", 0xBB),
            ("<", 0xBC),
            ("_", 0xBD),
            (">", 0xBE),
            ("?", 0xBF),
            ("~", 0xC0),
            ("{", 0xDB),
            ("|", 0xDC),
            ("}", 0xDD),
            ("\"", 0xDE),
        ];
        for (sym, expected_vk) in shifted {
            assert_eq!(
                wire_key_info(sym),
                Some(WireKey {
                    code: expected_vk,
                    implied_shift: true,
                }),
                "shifted symbol {sym}"
            );
        }

        for (unshifted, expected_vk) in [
            ("2", 0x32),
            ("-", 0xBD),
            ("a", 0x41),
            (";", 0xBA),
            ("/", 0xBF),
        ] {
            assert_eq!(
                wire_key_info(unshifted),
                Some(WireKey {
                    code: expected_vk,
                    implied_shift: false,
                }),
                "unshifted key {unshifted}"
            );
        }
    }

    #[test]
    fn resolve_key_modifiers_restores_gpui_stripped_shift_for_symbols() {
        let at = wire_key_info("@").unwrap();
        let resolved_at = resolve_key_modifiers(Modifiers::none(), at);
        assert!(resolved_at.shift);

        let underscore = wire_key_info("_").unwrap();
        let ctrl_only = Modifiers {
            control: true,
            ..Modifiers::none()
        };
        let resolved_ctrl_shift = resolve_key_modifiers(ctrl_only, underscore);
        assert!(resolved_ctrl_shift.control);
        assert!(resolved_ctrl_shift.shift);

        let dash = wire_key_info("-").unwrap();
        assert!(!resolve_key_modifiers(Modifiers::none(), dash).shift);
    }

    #[test]
    fn remote_screen_context_unbinds_root_tab_and_inspector_shortcuts() {
        gpui::actions!(test_root, [Tab, TabPrev, ToggleInspector]);

        let mut keymap = gpui::Keymap::default();
        keymap.add_bindings([
            gpui::KeyBinding::new("tab", Tab, Some("Root")),
            gpui::KeyBinding::new("shift-tab", TabPrev, Some("Root")),
            gpui::KeyBinding::new("cmd-alt-i", ToggleInspector, None),
            gpui::KeyBinding::new("ctrl-shift-i", ToggleInspector, None),
        ]);
        keymap.add_bindings(super::remote_screen_passthrough_bindings());

        let root_ctx = gpui::KeyContext::parse("Root").unwrap();
        let mut remote_ctx = gpui::KeyContext::default();
        remote_ctx.add(super::REMOTE_SCREEN_KEY_CONTEXT);

        let root_stack = [root_ctx.clone()];
        let remote_stack = [root_ctx, remote_ctx];

        for stroke in ["tab", "shift-tab", "cmd-alt-i", "ctrl-shift-i"] {
            let keystroke = gpui::Keystroke::parse(stroke).unwrap();
            let (root_matches, _) = keymap.bindings_for_input(&[keystroke.clone()], &root_stack);
            assert!(
                !root_matches.is_empty(),
                "{stroke} should remain bound in Root context"
            );

            let (remote_matches, _) = keymap.bindings_for_input(&[keystroke], &remote_stack);
            assert!(
                remote_matches.is_empty(),
                "{stroke} must resolve to NoAction inside RemoteScreen context"
            );
        }
        assert_eq!(wire_key_info("tab").unwrap().code, 0x09);
    }

    #[test]
    fn normalized_video_point_accounts_for_letterboxing_and_pillarboxing() {
        use gpui::{Bounds, point, px, size};

        // 16:9 frame (1920x1080) inside a taller 1000x800 viewport -> letterboxed vertically.
        // Fitted video is 1000x562.5 at y offset (800 - 562.5)/2 = 118.75..681.25.
        let area = Bounds::new(point(px(20.0), px(40.0)), size(px(1000.0), px(800.0)));
        // Exact center of viewport maps to (0.5, 0.5).
        let center =
            super::normalized_video_point(area, 1920, 1080, point(px(520.0), px(440.0)), false)
                .unwrap();
        assert!((center.0 - 0.5).abs() < 0.001);
        assert!((center.1 - 0.5).abs() < 0.001);

        // Drop in top black letterbox bar returns None when clamp=false.
        assert!(
            super::normalized_video_point(area, 1920, 1080, point(px(520.0), px(60.0)), false)
                .is_none()
        );
        // Same point clamps to y=0.0 when clamp=true.
        let clamped =
            super::normalized_video_point(area, 1920, 1080, point(px(520.0), px(60.0)), true)
                .unwrap();
        assert!((clamped.0 - 0.5).abs() < 0.001);
        assert_eq!(clamped.1, 0.0);

        // 4:3 frame (1600x1200) inside wide 1000x600 viewport -> pillarboxed horizontally.
        // Fitted video is 800x600 at x offset 100..900.
        let wide = Bounds::new(point(px(0.0), px(0.0)), size(px(1000.0), px(600.0)));
        assert!(
            super::normalized_video_point(wide, 1600, 1200, point(px(50.0), px(300.0)), false)
                .is_none()
        );
        let top_left =
            super::normalized_video_point(wide, 1600, 1200, point(px(100.0), px(0.0)), false)
                .unwrap();
        assert!((top_left.0 - 0.0).abs() < 0.001);
        assert!((top_left.1 - 0.0).abs() < 0.001);
    }
}
