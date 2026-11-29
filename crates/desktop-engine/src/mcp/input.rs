//! Input coordinate mapping, element-center resolution, and keyboard/hotkey translation for MCP.

use anyhow::{Result, bail, ensure};
use remoters_core::{Button, Point, UiNode};

/// Virtual-key codes matching `crates/desktop/src/app/input.rs` and `platform/macos_cg_input.rs`.
pub const VK_SHIFT: u16 = 0xA0;
pub const VK_CONTROL: u16 = 0xA2;
pub const VK_ALT: u16 = 0xA4;
pub const VK_COMMAND: u16 = 0x5B;

/// Converts `(x, y)` coordinates into wire [`Point`] (`0..=65535`).
///
/// When `normalized` is `Some(true)`, or when `normalized` is `None` and both `x` and `y` lie
/// within `0.0..=1.0`, coordinates are interpreted as normalized screen fractions. Otherwise they
/// are interpreted as pixel coordinates relative to `(frame_width, frame_height)`.
pub fn resolve_point(
    x: f64,
    y: f64,
    frame_width: u32,
    frame_height: u32,
    normalized: Option<bool>,
) -> Result<Point> {
    ensure!(
        x.is_finite() && y.is_finite(),
        "Mouse coordinates ({x}, {y}) must be finite."
    );
    let is_norm = normalized.unwrap_or((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y));
    let (nx, ny) = if is_norm {
        ensure!(
            (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
            "Normalized coordinates ({x}, {y}) must be within 0.0..=1.0."
        );
        (x, y)
    } else {
        ensure!(
            frame_width > 0 && frame_height > 0,
            "Pixel coordinates require known frame dimensions."
        );
        let denom_x = f64::from(frame_width.saturating_sub(1).max(1));
        let denom_y = f64::from(frame_height.saturating_sub(1).max(1));
        ((x / denom_x).clamp(0.0, 1.0), (y / denom_y).clamp(0.0, 1.0))
    };
    Ok(Point {
        x: (nx * 65535.0).round().clamp(0.0, 65535.0) as u16,
        y: (ny * 65535.0).round().clamp(0.0, 65535.0) as u16,
    })
}

/// Computes the normalized wire [`Point`] for the center of a [`UiNode`].
pub fn element_center_point(node: &UiNode, screen_width: u32, screen_height: u32) -> Result<Point> {
    ensure!(
        node.bounds.is_valid(),
        "Element {} ({:?}) has invalid bounding box.",
        node.id,
        node.name
    );
    ensure!(
        screen_width > 0 && screen_height > 0,
        "Screen dimensions unavailable for element coordinate mapping."
    );
    let (cx, cy) = node.bounds.center();
    resolve_point(
        f64::from(cx),
        f64::from(cy),
        screen_width,
        screen_height,
        Some(false),
    )
}

/// Parses a mouse button name (`"left"`, `"right"`, `"middle"`).
pub fn parse_button(raw: Option<&str>) -> Result<Button> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("left") => Ok(Button::Left),
        Some("right") => Ok(Button::Right),
        Some("middle") => Ok(Button::Middle),
        Some(other) => {
            bail!("Unsupported mouse button `{other}`; expected left, right, or middle.")
        }
    }
}

/// Parses a hotkey chord like `["Ctrl", "C"]`, `["Cmd", "Space"]`, `["Alt", "Tab"]` into
/// Remote.rs Windows-style virtual key codes (press order = forward, release order = reverse).
pub fn parse_hotkey(keys: &[String]) -> Result<Vec<u16>> {
    ensure!(!keys.is_empty(), "Hotkey key list cannot be empty.");
    ensure!(
        keys.len() <= 8,
        "Hotkey key list exceeds maximum length (8)."
    );
    let mut codes = Vec::with_capacity(keys.len());
    for raw in keys {
        let code = key_name_to_vk(raw)
            .ok_or_else(|| anyhow::anyhow!("Unsupported hotkey name `{raw}`."))?;
        codes.push(code);
    }
    Ok(codes)
}

/// Maps a single key name (case-insensitive) to its Remote.rs wire virtual key code.
pub fn key_name_to_vk(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        return match b {
            b'a'..=b'z' => Some(u16::from(b.to_ascii_uppercase())),
            b'0'..=b'9' => Some(u16::from(b)),
            b';' => Some(0xBA),
            b'=' => Some(0xBB),
            b',' => Some(0xBC),
            b'-' => Some(0xBD),
            b'.' => Some(0xBE),
            b'/' => Some(0xBF),
            b'`' => Some(0xC0),
            b'[' => Some(0xDB),
            b'\\' => Some(0xDC),
            b']' => Some(0xDD),
            b'\'' => Some(0xDE),
            b' ' => Some(0x20),
            _ => None,
        };
    }
    if let Some(num) = lower
        .strip_prefix('f')
        .and_then(|n| n.parse::<u16>().ok())
        .filter(|n| (1..=12).contains(n))
    {
        return Some(0x6F + num);
    }
    match lower.as_str() {
        "ctrl" | "control" | "lctrl" | "leftcontrol" => Some(VK_CONTROL),
        "rctrl" | "rightcontrol" => Some(0xA3),
        "shift" | "lshift" | "leftshift" => Some(VK_SHIFT),
        "rshift" | "rightshift" => Some(0xA1),
        "alt" | "option" | "opt" | "lalt" | "leftalt" => Some(VK_ALT),
        "ralt" | "rightalt" => Some(0xA5),
        "cmd" | "command" | "meta" | "super" | "win" | "windows" | "gui" | "lwin" => {
            Some(VK_COMMAND)
        }
        "rcmd" | "rwin" => Some(0x5C),
        "enter" | "return" => Some(0x0D),
        "tab" => Some(0x09),
        "esc" | "escape" => Some(0x1B),
        "space" | "spacebar" => Some(0x20),
        "backspace" | "bs" => Some(0x08),
        "delete" | "del" => Some(0x2E),
        "insert" | "ins" => Some(0x2D),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "left" | "arrowleft" => Some(0x25),
        "up" | "arrowup" => Some(0x26),
        "right" | "arrowright" => Some(0x27),
        "down" | "arrowdown" => Some(0x28),
        "capslock" => Some(0x14),
        _ => None,
    }
}

/// Maps a printable ASCII character to `(vk_code, needs_shift)` for direct keystroke injection.
/// Returns `None` for non-ASCII / Unicode / CJK characters (which should use clipboard+paste).
pub fn ascii_char_to_vk(ch: char) -> Option<(u16, bool)> {
    match ch {
        'a'..='z' => Some((u16::from(ch.to_ascii_uppercase() as u8), false)),
        'A'..='Z' => Some((u16::from(ch as u8), true)),
        '0'..='9' => Some((u16::from(ch as u8), false)),
        ' ' => Some((0x20, false)),
        '\n' => Some((0x0D, false)),
        '\t' => Some((0x09, false)),
        ';' => Some((0xBA, false)),
        ':' => Some((0xBA, true)),
        '=' => Some((0xBB, false)),
        '+' => Some((0xBB, true)),
        ',' => Some((0xBC, false)),
        '<' => Some((0xBC, true)),
        '-' => Some((0xBD, false)),
        '_' => Some((0xBD, true)),
        '.' => Some((0xBE, false)),
        '>' => Some((0xBE, true)),
        '/' => Some((0xBF, false)),
        '?' => Some((0xBF, true)),
        '`' => Some((0xC0, false)),
        '~' => Some((0xC0, true)),
        '[' => Some((0xDB, false)),
        '{' => Some((0xDB, true)),
        '\\' => Some((0xDC, false)),
        '|' => Some((0xDC, true)),
        ']' => Some((0xDD, false)),
        '}' => Some((0xDD, true)),
        '\'' => Some((0xDE, false)),
        '"' => Some((0xDE, true)),
        '!' => Some((0x31, true)),
        '@' => Some((0x32, true)),
        '#' => Some((0x33, true)),
        '$' => Some((0x34, true)),
        '%' => Some((0x35, true)),
        '^' => Some((0x36, true)),
        '&' => Some((0x37, true)),
        '*' => Some((0x38, true)),
        '(' => Some((0x39, true)),
        ')' => Some((0x30, true)),
        _ => None,
    }
}

/// Returns `true` if `text` should be delivered via clipboard+paste rather than direct keystrokes
/// (for Unicode/CJK safety or large multiline pastes).
pub fn should_use_clipboard_paste(text: &str) -> bool {
    text.len() > 64 || !text.chars().all(|c| ascii_char_to_vk(c).is_some())
}

#[cfg(test)]
mod tests {
    use remoters_core::UiRect;

    use super::*;

    #[test]
    fn resolves_pixel_normalized_and_element_center_coordinates() {
        let p_norm = resolve_point(0.5, 0.25, 1920, 1080, None).expect("normalized");
        assert_eq!(p_norm.x, 32768);
        assert_eq!(p_norm.y, 16384);

        let p_px = resolve_point(960.0, 540.0, 1920, 1080, None).expect("pixels");
        assert!((i32::from(p_px.x) - 32785).abs() <= 20);
        assert!((i32::from(p_px.y) - 32798).abs() <= 40);

        let node = UiNode {
            id: 7,
            role: "button".into(),
            name: "OK".into(),
            value: None,
            bounds: UiRect {
                x: 100.0,
                y: 200.0,
                width: 200.0,
                height: 100.0,
            },
            enabled: true,
            focused: false,
            interactive: true,
        };
        let center = element_center_point(&node, 1001, 1001).expect("center");
        // Center is (200, 250) on 1001x1001 -> normalized (0.2, 0.25)
        assert_eq!(center.x, (0.2 * 65535.0_f64).round() as u16);
        assert_eq!(center.y, (0.25 * 65535.0_f64).round() as u16);

        assert!(resolve_point(f64::NAN, 0.5, 1920, 1080, None).is_err());
        assert!(resolve_point(1.5, 0.5, 1920, 1080, Some(true)).is_err());
    }

    #[test]
    fn parses_hotkeys_and_detects_unicode_paste() {
        assert_eq!(
            parse_hotkey(&["Ctrl".into(), "C".into()]).unwrap(),
            vec![VK_CONTROL, 0x43]
        );
        assert_eq!(
            parse_hotkey(&["Cmd".into(), "Space".into()]).unwrap(),
            vec![VK_COMMAND, 0x20]
        );
        assert_eq!(
            parse_hotkey(&["Alt".into(), "Tab".into()]).unwrap(),
            vec![VK_ALT, 0x09]
        );
        assert!(parse_hotkey(&[]).is_err());
        assert!(parse_hotkey(&["UnknownKeyXYZ".into()]).is_err());

        assert!(!should_use_clipboard_paste("hello world 123!"));
        assert!(should_use_clipboard_paste("你好世界"));
        assert!(should_use_clipboard_paste("🚀 launch"));
    }
}
