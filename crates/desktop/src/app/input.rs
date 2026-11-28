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
            let _ = window;
            cx.notify();
        }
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
        cx.notify();
    }

    pub(crate) fn change_modifiers(
        &mut self,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (index, (down, code)) in [
            (modifiers.shift, 0xA0),
            (modifiers.control, 0xA2),
            (modifiers.alt, 0xA4),
            (modifiers.platform, 0x5B),
        ]
        .into_iter()
        .enumerate()
        {
            if !self.is_controlling() {
                break;
            }
            let prev = self.modifiers[index];
            if prev != down {
                if index == 3 {
                    for chord_code in drain_released_platform_chord_keys(
                        &mut self.platform_chord_keys,
                        prev,
                        down,
                    ) {
                        self.send(
                            Input::Key {
                                code: chord_code,
                                down: false,
                            },
                            window,
                            cx,
                        );
                        if !self.is_controlling() {
                            return;
                        }
                    }
                }
                self.modifiers[index] = down;
                self.send(Input::Key { code, down }, window, cx);
            }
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

    pub(crate) fn coordinates(&self, pos: gpui::Point<Pixels>, clamp: bool) -> Option<Point> {
        let area = self.screen_bounds.get()?;
        let frame = self.active_viewer()?.frame.as_ref()?;
        let factor = (f32::from(area.size.width) / frame.width as f32)
            .min(f32::from(area.size.height) / frame.height as f32);
        if factor <= 0.0 {
            return None;
        }
        let w = frame.width as f32 * factor;
        let h = frame.height as f32 * factor;
        let x = (f32::from(pos.x - area.origin.x) - (f32::from(area.size.width) - w) / 2.0) / w;
        let y = (f32::from(pos.y - area.origin.y) - (f32::from(area.size.height) - h) / 2.0) / h;
        if !clamp && (!(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y)) {
            return None;
        }
        Some(Point {
            x: (x.clamp(0.0, 1.0) * 65535.0).round() as u16,
            y: (y.clamp(0.0, 1.0) * 65535.0).round() as u16,
        })
    }

    pub(crate) fn mouse_button(
        &mut self,
        button: Button,
        down: bool,
        at: gpui::Point<Pixels>,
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
        let changed = if down {
            self.pressed_buttons.insert(button)
        } else {
            self.pressed_buttons.remove(&button)
        };
        if changed {
            self.send(Input::Button { at, button, down }, window, cx);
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
}

fn scroll_units(amount: f32) -> i16 {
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

    use super::{
        WireKey, drain_released_platform_chord_keys, resolve_key_modifiers,
        track_platform_chord_key, wire_key, wire_key_info,
    };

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
}
