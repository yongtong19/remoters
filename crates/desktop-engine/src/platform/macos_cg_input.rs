#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use anyhow::{Result, anyhow};
use remoters_core::Button;

// CoreGraphics CGEventType values.
pub(crate) const CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
pub(crate) const CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
pub(crate) const CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
pub(crate) const CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
pub(crate) const CG_EVENT_MOUSE_MOVED: u32 = 5;
pub(crate) const CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
pub(crate) const CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
pub(crate) const CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
pub(crate) const CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
pub(crate) const CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;

// CoreGraphics CGMouseButton values.
pub(crate) const CG_MOUSE_BUTTON_LEFT: u32 = 0;
pub(crate) const CG_MOUSE_BUTTON_RIGHT: u32 = 1;
pub(crate) const CG_MOUSE_BUTTON_CENTER: u32 = 2;

// CoreGraphics CGEventFlags values (device-independent + IOLLEvent device-dependent masks).
pub(crate) const CG_EVENT_FLAG_NON_COALESCED: u64 = 0x0000_0100;
pub(crate) const CG_EVENT_FLAG_ALPHA_SHIFT: u64 = 0x0001_0000;
pub(crate) const CG_EVENT_FLAG_SHIFT: u64 = 0x0002_0000;
pub(crate) const CG_EVENT_FLAG_CONTROL: u64 = 0x0004_0000;
pub(crate) const CG_EVENT_FLAG_ALTERNATE: u64 = 0x0008_0000;
pub(crate) const CG_EVENT_FLAG_COMMAND: u64 = 0x0010_0000;
pub(crate) const CG_EVENT_FLAG_NUMERIC_PAD: u64 = 0x0020_0000;
pub(crate) const CG_EVENT_FLAG_HELP: u64 = 0x0040_0000;
pub(crate) const CG_EVENT_FLAG_SECONDARY_FN: u64 = 0x0080_0000;

pub(crate) const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
pub(crate) const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
pub(crate) const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
pub(crate) const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
pub(crate) const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
pub(crate) const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
pub(crate) const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
pub(crate) const NX_DEVICE_ALPHASHIFT_STATELESS_MASK: u64 = 0x0000_0080;
pub(crate) const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

// CoreGraphics CGEventField values.
#[cfg(target_os = "macos")]
const CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
#[cfg(target_os = "macos")]
const CG_MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;
#[cfg(target_os = "macos")]
const CG_MOUSE_EVENT_DELTA_X: u32 = 4;
#[cfg(target_os = "macos")]
const CG_MOUSE_EVENT_DELTA_Y: u32 = 5;

#[cfg(target_os = "macos")]
const CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
#[cfg(target_os = "macos")]
const CG_HID_EVENT_TAP: u32 = 0;
#[cfg(target_os = "macos")]
const CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

const DOUBLE_CLICK_TIMEOUT: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_MAX_DISTANCE: i32 = 5;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CgMouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl From<Button> for CgMouseButton {
    fn from(button: Button) -> Self {
        match button {
            Button::Left => Self::Left,
            Button::Right => Self::Right,
            Button::Middle => Self::Middle,
        }
    }
}

impl CgMouseButton {
    const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Middle => 2,
            Self::Back => 3,
            Self::Forward => 4,
        }
    }

    const fn mask(self) -> u8 {
        1 << self.index()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MouseEventSpec {
    pub event_type: u32,
    pub cg_button: u32,
    pub button_number: Option<i64>,
}

pub(crate) fn mouse_button_event_spec(button: CgMouseButton, down: bool) -> MouseEventSpec {
    match (button, down) {
        (CgMouseButton::Left, true) => MouseEventSpec {
            event_type: CG_EVENT_LEFT_MOUSE_DOWN,
            cg_button: CG_MOUSE_BUTTON_LEFT,
            button_number: None,
        },
        (CgMouseButton::Left, false) => MouseEventSpec {
            event_type: CG_EVENT_LEFT_MOUSE_UP,
            cg_button: CG_MOUSE_BUTTON_LEFT,
            button_number: None,
        },
        (CgMouseButton::Right, true) => MouseEventSpec {
            event_type: CG_EVENT_RIGHT_MOUSE_DOWN,
            cg_button: CG_MOUSE_BUTTON_RIGHT,
            button_number: None,
        },
        (CgMouseButton::Right, false) => MouseEventSpec {
            event_type: CG_EVENT_RIGHT_MOUSE_UP,
            cg_button: CG_MOUSE_BUTTON_RIGHT,
            button_number: None,
        },
        (CgMouseButton::Middle, true) => MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_DOWN,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(2),
        },
        (CgMouseButton::Middle, false) => MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_UP,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(2),
        },
        (CgMouseButton::Back, true) => MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_DOWN,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(3),
        },
        (CgMouseButton::Back, false) => MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_UP,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(3),
        },
        (CgMouseButton::Forward, true) => MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_DOWN,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(4),
        },
        (CgMouseButton::Forward, false) => MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_UP,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(4),
        },
    }
}

pub(crate) fn mouse_move_event_spec(pressed_buttons_mask: u8) -> MouseEventSpec {
    if pressed_buttons_mask & CgMouseButton::Left.mask() != 0 {
        MouseEventSpec {
            event_type: CG_EVENT_LEFT_MOUSE_DRAGGED,
            cg_button: CG_MOUSE_BUTTON_LEFT,
            button_number: None,
        }
    } else if pressed_buttons_mask & CgMouseButton::Right.mask() != 0 {
        MouseEventSpec {
            event_type: CG_EVENT_RIGHT_MOUSE_DRAGGED,
            cg_button: CG_MOUSE_BUTTON_RIGHT,
            button_number: None,
        }
    } else if pressed_buttons_mask & CgMouseButton::Middle.mask() != 0 {
        MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_DRAGGED,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(2),
        }
    } else if pressed_buttons_mask & CgMouseButton::Back.mask() != 0 {
        MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_DRAGGED,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(3),
        }
    } else if pressed_buttons_mask & CgMouseButton::Forward.mask() != 0 {
        MouseEventSpec {
            event_type: CG_EVENT_OTHER_MOUSE_DRAGGED,
            cg_button: CG_MOUSE_BUTTON_CENTER,
            button_number: Some(4),
        }
    } else {
        MouseEventSpec {
            event_type: CG_EVENT_MOUSE_MOVED,
            cg_button: CG_MOUSE_BUTTON_LEFT,
            button_number: None,
        }
    }
}

/// Maps Windows `VK_*` virtual key codes (the remote desktop wire format) to
/// macOS ANSI `CGKeyCode` values.
pub fn vk_to_macos_keycode(code: u16) -> Option<u16> {
    Some(match code {
        // Letters A-Z
        0x41 => 0,  // A
        0x53 => 1,  // S
        0x44 => 2,  // D
        0x46 => 3,  // F
        0x48 => 4,  // H
        0x47 => 5,  // G
        0x5A => 6,  // Z
        0x58 => 7,  // X
        0x43 => 8,  // C
        0x56 => 9,  // V
        0x42 => 11, // B
        0x51 => 12, // Q
        0x57 => 13, // W
        0x45 => 14, // E
        0x52 => 15, // R
        0x59 => 16, // Y
        0x54 => 17, // T
        // Top-row digits and OEM symbols
        0x31 => 18, // 1
        0x32 => 19, // 2
        0x33 => 20, // 3
        0x34 => 21, // 4
        0x36 => 22, // 6
        0x35 => 23, // 5
        0xBB => 24, // = / +
        0x39 => 25, // 9
        0x37 => 26, // 7
        0xBD => 27, // - / _
        0x38 => 28, // 8
        0x30 => 29, // 0
        0xDD => 30, // ] / }
        0x4F => 31, // O
        0x55 => 32, // U
        0xDB => 33, // [ / {
        0x49 => 34, // I
        0x50 => 35, // P
        0x0D => 36, // Return
        0x4C => 37, // L
        0x4A => 38, // J
        0xDE => 39, // ' / "
        0x4B => 40, // K
        0xBA => 41, // ; / :
        0xDC => 42, // \ / |
        0xBC => 43, // , / <
        0xBF => 44, // / / ?
        0x4E => 45, // N
        0x4D => 46, // M
        0xBE => 47, // . / >
        0x09 => 48, // Tab
        0x20 => 49, // Space
        0xC0 => 50, // ` / ~
        0x08 => 51, // Backspace (macOS Delete)
        0x1B => 53, // Escape
        // Modifiers
        0x5C => 54,        // Right Command
        0x5B => 55,        // Left Command
        0x10 | 0xA0 => 56, // Left Shift
        0x14 => 57,        // Caps Lock
        0x12 | 0xA4 => 58, // Left Option
        0x11 | 0xA2 => 59, // Left Control
        0xA1 => 60,        // Right Shift
        0xA5 => 61,        // Right Option
        0xA3 => 62,        // Right Control
        // Numpad
        0x6E => 65, // Keypad Decimal
        0x6A => 67, // Keypad Multiply
        0x6B => 69, // Keypad Plus
        0x90 => 71, // NumLock / Keypad Clear
        0x6F => 75, // Keypad Divide
        0x6D => 78, // Keypad Minus
        0x60 => 82, // Keypad 0
        0x61 => 83, // Keypad 1
        0x62 => 84, // Keypad 2
        0x63 => 85, // Keypad 3
        0x64 => 86, // Keypad 4
        0x65 => 87, // Keypad 5
        0x66 => 88, // Keypad 6
        0x67 => 89, // Keypad 7
        0x68 => 91, // Keypad 8
        0x69 => 92, // Keypad 9
        // Function keys & Navigation
        0x74 => 96,  // F5
        0x75 => 97,  // F6
        0x76 => 98,  // F7
        0x72 => 99,  // F3
        0x77 => 100, // F8
        0x78 => 101, // F9
        0x7A => 103, // F11
        0x79 => 109, // F10
        0x7B => 111, // F12
        0x2D => 114, // Insert / Help
        0x24 => 115, // Home
        0x21 => 116, // Page Up
        0x2E => 117, // Forward Delete
        0x73 => 118, // F4
        0x23 => 119, // End
        0x71 => 120, // F2
        0x22 => 121, // Page Down
        0x70 => 122, // F1
        0x25 => 123, // Left Arrow
        0x27 => 124, // Right Arrow
        0x28 => 125, // Down Arrow
        0x26 => 126, // Up Arrow
        _ => return None,
    })
}

/// Tracks active macOS modifier flags across keyboard and pointer events so
/// shifted characters, symbols, shortcuts, and CapsLock work reliably even
/// when posting through a `NULL` `CGEventSource` on macOS LoginWindow.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ModifierState {
    left_shift: bool,
    right_shift: bool,
    left_control: bool,
    right_control: bool,
    left_option: bool,
    right_option: bool,
    left_command: bool,
    right_command: bool,
    caps_lock: bool,
}

impl ModifierState {
    /// Updates modifier state for a macOS `CGKeyCode` press/release.
    /// Returns `true` if the keycode is a modifier key.
    pub fn update_for_keycode(&mut self, keycode: u16, down: bool) -> bool {
        match keycode {
            56 => self.left_shift = down,
            60 => self.right_shift = down,
            59 => self.left_control = down,
            62 => self.right_control = down,
            58 => self.left_option = down,
            61 => self.right_option = down,
            55 => self.left_command = down,
            54 => self.right_command = down,
            57 => {
                if down {
                    self.caps_lock = !self.caps_lock;
                }
            }
            _ => return false,
        }
        true
    }

    /// Clears all non-latching held modifier keys (used on session release).
    pub fn clear_held(&mut self) {
        self.left_shift = false;
        self.right_shift = false;
        self.left_control = false;
        self.right_control = false;
        self.left_option = false;
        self.right_option = false;
        self.left_command = false;
        self.right_command = false;
    }

    /// Returns the current `CGEventFlags` bitmask for pointer/scroll/regular events.
    pub fn flags(&self) -> u64 {
        let mut flags = CG_EVENT_FLAG_NON_COALESCED;
        if self.left_shift || self.right_shift {
            flags |= CG_EVENT_FLAG_SHIFT;
            if self.left_shift {
                flags |= NX_DEVICELSHIFTKEYMASK;
            }
            if self.right_shift {
                flags |= NX_DEVICERSHIFTKEYMASK;
            }
        }
        if self.left_control || self.right_control {
            flags |= CG_EVENT_FLAG_CONTROL;
            if self.left_control {
                flags |= NX_DEVICELCTLKEYMASK;
            }
            if self.right_control {
                flags |= NX_DEVICERCTLKEYMASK;
            }
        }
        if self.left_option || self.right_option {
            flags |= CG_EVENT_FLAG_ALTERNATE;
            if self.left_option {
                flags |= NX_DEVICELALTKEYMASK;
            }
            if self.right_option {
                flags |= NX_DEVICERALTKEYMASK;
            }
        }
        if self.left_command || self.right_command {
            flags |= CG_EVENT_FLAG_COMMAND;
            if self.left_command {
                flags |= NX_DEVICELCMDKEYMASK;
            }
            if self.right_command {
                flags |= NX_DEVICERCMDKEYMASK;
            }
        }
        if self.caps_lock {
            flags |= CG_EVENT_FLAG_ALPHA_SHIFT | NX_DEVICE_ALPHASHIFT_STATELESS_MASK;
        }
        flags
    }

    /// Returns `CGEventFlags` for a keyboard event of `keycode`, including
    /// keypad/arrow/function-key auxiliary flags expected by macOS HIToolbox.
    pub fn flags_for_keycode(&self, keycode: u16) -> u64 {
        let mut flags = self.flags();
        match keycode {
            // Numeric keypad keys
            65 | 67 | 69 | 75 | 76 | 78 | 81..=89 | 91 | 92 => {
                flags |= CG_EVENT_FLAG_NUMERIC_PAD;
            }
            // Keypad Clear / NumLock
            71 => {
                flags |= CG_EVENT_FLAG_SECONDARY_FN;
            }
            // F-keys & navigation cluster
            96..=101 | 103 | 109 | 111 | 115..=122 => {
                flags |= CG_EVENT_FLAG_SECONDARY_FN;
            }
            // Help / Insert
            114 => {
                flags |= CG_EVENT_FLAG_SECONDARY_FN | CG_EVENT_FLAG_HELP;
            }
            // Arrow keys
            123..=126 => {
                flags |= CG_EVENT_FLAG_SECONDARY_FN | CG_EVENT_FLAG_NUMERIC_PAD;
            }
            _ => {}
        }
        flags
    }
}

#[derive(Clone, Copy, Debug)]
struct ClickEntry {
    count: i64,
    at: Option<Instant>,
    position: (i32, i32),
}

impl Default for ClickEntry {
    fn default() -> Self {
        Self {
            count: 1,
            at: None,
            position: (0, 0),
        }
    }
}

#[derive(Debug, Default)]
struct ClickTracker {
    entries: [ClickEntry; 5],
}

impl ClickTracker {
    fn record(
        &mut self,
        button: CgMouseButton,
        down: bool,
        position: (i32, i32),
        now: Instant,
    ) -> i64 {
        let entry = &mut self.entries[button.index()];
        if down {
            let is_multi_click = entry.at.is_some_and(|prev| {
                now.saturating_duration_since(prev) <= DOUBLE_CLICK_TIMEOUT
                    && (position.0 - entry.position.0).abs() <= DOUBLE_CLICK_MAX_DISTANCE
                    && (position.1 - entry.position.1).abs() <= DOUBLE_CLICK_MAX_DISTANCE
            });
            entry.count = if is_multi_click { entry.count + 1 } else { 1 };
            entry.at = Some(now);
            entry.position = position;
        }
        entry.count.max(1)
    }
}

#[cfg(target_os = "macos")]
type CGEventSourceRef = *const c_void;
#[cfg(target_os = "macos")]
type CGEventRef = *mut c_void;

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: CGEventRef);
    #[cfg(test)]
    fn CGEventGetType(event: CGEventRef) -> u32;
    #[cfg(test)]
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    #[cfg(test)]
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
}

#[cfg(target_os = "macos")]
pub fn current_cursor_location() -> Option<(f32, f32)> {
    let event = unsafe { CGEventCreate(std::ptr::null_mut()) };
    if event.is_null() {
        return None;
    }
    let loc = unsafe { CGEventGetLocation(event) };
    unsafe { CFRelease(event as *const c_void) };
    Some((loc.x as f32, loc.y as f32))
}

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn geteuid() -> u32;
}

#[cfg(target_os = "macos")]
pub fn is_running_as_root() -> bool {
    unsafe { geteuid() == 0 }
}

#[cfg(target_os = "macos")]
struct OwnedCgEventSource(Option<CGEventSourceRef>);

#[cfg(target_os = "macos")]
// SAFETY: CoreGraphics event sources are thread-safe CFType objects owned exclusively
// by this wrapper and released once on drop.
unsafe impl Send for OwnedCgEventSource {}

#[cfg(target_os = "macos")]
impl OwnedCgEventSource {
    fn as_ptr(&self) -> CGEventSourceRef {
        self.0.unwrap_or(std::ptr::null())
    }

    fn kind(&self) -> &'static str {
        if self.0.is_some() { "private" } else { "null" }
    }
}

#[cfg(target_os = "macos")]
impl Drop for OwnedCgEventSource {
    fn drop(&mut self) {
        if let Some(ptr) = self.0.take() {
            unsafe { CFRelease(ptr) };
        }
    }
}

#[cfg(target_os = "macos")]
struct OwnedCgEvent(CGEventRef);

#[cfg(target_os = "macos")]
impl OwnedCgEvent {
    fn from_raw(raw: CGEventRef, context: &'static str) -> Result<Self> {
        if raw.is_null() {
            Err(anyhow!("CoreGraphics returned NULL for {context}"))
        } else {
            Ok(Self(raw))
        }
    }

    fn set_flags(&self, flags: u64) {
        unsafe { CGEventSetFlags(self.0, flags) };
    }

    fn set_integer_field(&self, field: u32, value: i64) {
        unsafe { CGEventSetIntegerValueField(self.0, field, value) };
    }

    fn post_hid(&self) {
        unsafe { CGEventPost(CG_HID_EVENT_TAP, self.0) };
    }
}

#[cfg(target_os = "macos")]
impl Drop for OwnedCgEvent {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0.cast()) };
    }
}

/// CoreGraphics HID input injector for macOS environments where `Enigo` cannot
/// construct a `CombinedSessionState` event source (notably the macOS
/// LoginWindow `CONSOLE=root` LaunchAgent domain).
///
/// Tries `CGEventSourceCreate(kCGEventSourceStatePrivate)` first and falls back
/// to a `NULL` event source, posting events directly to `kCGHIDEventTap`.
#[cfg(target_os = "macos")]
pub struct MacosCgInput {
    source: OwnedCgEventSource,
    position: (i32, i32),
    has_position: bool,
    pressed_buttons_mask: u8,
    modifiers: ModifierState,
    clicks: ClickTracker,
}

#[cfg(target_os = "macos")]
impl MacosCgInput {
    pub fn new() -> Result<Self> {
        let private = unsafe { CGEventSourceCreate(CG_EVENT_SOURCE_STATE_PRIVATE) };
        let source = if !private.is_null() {
            let candidate = OwnedCgEventSource(Some(private));
            let probe = unsafe { CGEventCreateKeyboardEvent(candidate.as_ptr(), 0, true) };
            if !probe.is_null() {
                unsafe { CFRelease(probe.cast()) };
                candidate
            } else {
                drop(candidate);
                Self::probe_null_source()?
            }
        } else {
            Self::probe_null_source()?
        };

        Ok(Self {
            source,
            position: (0, 0),
            has_position: false,
            pressed_buttons_mask: 0,
            modifiers: ModifierState::default(),
            clicks: ClickTracker::default(),
        })
    }

    fn probe_null_source() -> Result<OwnedCgEventSource> {
        let probe = unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 0, true) };
        if probe.is_null() {
            return Err(anyhow!(
                "CoreGraphics could not create a keyboard event with Private or NULL source."
            ));
        }
        unsafe { CFRelease(probe.cast()) };
        Ok(OwnedCgEventSource(None))
    }

    pub fn source_kind(&self) -> &'static str {
        self.source.kind()
    }

    fn build_mouse_move_event(&self, x: i32, y: i32) -> Result<OwnedCgEvent> {
        let spec = mouse_move_event_spec(self.pressed_buttons_mask);
        let (dx, dy) = if self.has_position {
            (
                i64::from(x) - i64::from(self.position.0),
                i64::from(y) - i64::from(self.position.1),
            )
        } else {
            (0, 0)
        };
        let event = OwnedCgEvent::from_raw(
            unsafe {
                CGEventCreateMouseEvent(
                    self.source.as_ptr(),
                    spec.event_type,
                    CGPoint {
                        x: f64::from(x),
                        y: f64::from(y),
                    },
                    spec.cg_button,
                )
            },
            "mouse move/drag event",
        )?;
        event.set_integer_field(CG_MOUSE_EVENT_DELTA_X, dx);
        event.set_integer_field(CG_MOUSE_EVENT_DELTA_Y, dy);
        if let Some(button_number) = spec.button_number {
            event.set_integer_field(CG_MOUSE_EVENT_BUTTON_NUMBER, button_number);
        }
        event.set_flags(self.modifiers.flags());
        Ok(event)
    }

    pub fn move_mouse(&mut self, x: i32, y: i32) -> Result<()> {
        let event = self.build_mouse_move_event(x, y)?;
        event.post_hid();
        self.position = (x, y);
        self.has_position = true;
        Ok(())
    }

    fn build_mouse_button_event(
        &mut self,
        button: CgMouseButton,
        down: bool,
    ) -> Result<OwnedCgEvent> {
        if down {
            self.pressed_buttons_mask |= button.mask();
        } else {
            self.pressed_buttons_mask &= !button.mask();
        }
        let click_state = self
            .clicks
            .record(button, down, self.position, Instant::now());
        let spec = mouse_button_event_spec(button, down);
        let event = OwnedCgEvent::from_raw(
            unsafe {
                CGEventCreateMouseEvent(
                    self.source.as_ptr(),
                    spec.event_type,
                    CGPoint {
                        x: f64::from(self.position.0),
                        y: f64::from(self.position.1),
                    },
                    spec.cg_button,
                )
            },
            "mouse button event",
        )?;
        event.set_integer_field(CG_MOUSE_EVENT_CLICK_STATE, click_state);
        if let Some(button_number) = spec.button_number {
            event.set_integer_field(CG_MOUSE_EVENT_BUTTON_NUMBER, button_number);
        }
        event.set_flags(self.modifiers.flags());
        Ok(event)
    }

    pub fn button(&mut self, button: CgMouseButton, down: bool) -> Result<()> {
        let event = self.build_mouse_button_event(button, down)?;
        event.post_hid();
        Ok(())
    }

    fn build_scroll_event(&self, length: i32, horizontal: bool) -> Result<OwnedCgEvent> {
        let (wheel_count, wheel1, wheel2) = if horizontal {
            (2, 0, -length)
        } else {
            (1, -length, 0)
        };
        let event = OwnedCgEvent::from_raw(
            unsafe {
                CGEventCreateScrollWheelEvent2(
                    self.source.as_ptr(),
                    CG_SCROLL_EVENT_UNIT_LINE,
                    wheel_count,
                    wheel1,
                    wheel2,
                    0,
                )
            },
            "scroll wheel event",
        )?;
        event.set_flags(self.modifiers.flags());
        Ok(event)
    }

    pub fn scroll(&mut self, length: i32, horizontal: bool) -> Result<()> {
        if length == 0 {
            return Ok(());
        }
        let event = self.build_scroll_event(length, horizontal)?;
        event.post_hid();
        Ok(())
    }

    fn build_key_event(&mut self, keycode: u16, down: bool) -> Result<OwnedCgEvent> {
        self.modifiers.update_for_keycode(keycode, down);
        let flags = self.modifiers.flags_for_keycode(keycode);
        let event = OwnedCgEvent::from_raw(
            unsafe { CGEventCreateKeyboardEvent(self.source.as_ptr(), keycode, down) },
            "keyboard event",
        )?;
        event.set_flags(flags);
        Ok(event)
    }

    pub fn key_vk(&mut self, code: u16, down: bool) -> Result<bool> {
        let Some(keycode) = vk_to_macos_keycode(code) else {
            return Ok(false);
        };
        let event = self.build_key_event(keycode, down)?;
        event.post_hid();
        Ok(true)
    }

    pub fn clear_held_state(&mut self) {
        self.modifiers.clear_held();
        self.pressed_buttons_mask = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vk_to_macos_keycode_maps_letters_digits_symbols_navigation_and_modifiers() {
        // Letters
        assert_eq!(vk_to_macos_keycode(0x41), Some(0)); // A
        assert_eq!(vk_to_macos_keycode(0x5A), Some(6)); // Z
        assert_eq!(vk_to_macos_keycode(0x50), Some(35)); // P
        assert_eq!(vk_to_macos_keycode(0x4D), Some(46)); // M

        // Digits 0..9
        assert_eq!(vk_to_macos_keycode(0x30), Some(29)); // 0
        assert_eq!(vk_to_macos_keycode(0x31), Some(18)); // 1
        assert_eq!(vk_to_macos_keycode(0x35), Some(23)); // 5
        assert_eq!(vk_to_macos_keycode(0x39), Some(25)); // 9

        // Symbols / OEM keys
        assert_eq!(vk_to_macos_keycode(0xBA), Some(41)); // ;:
        assert_eq!(vk_to_macos_keycode(0xBB), Some(24)); // =+
        assert_eq!(vk_to_macos_keycode(0xBC), Some(43)); // ,<
        assert_eq!(vk_to_macos_keycode(0xBD), Some(27)); // -_
        assert_eq!(vk_to_macos_keycode(0xBE), Some(47)); // .>
        assert_eq!(vk_to_macos_keycode(0xBF), Some(44)); // /?
        assert_eq!(vk_to_macos_keycode(0xC0), Some(50)); // `~
        assert_eq!(vk_to_macos_keycode(0xDB), Some(33)); // [{
        assert_eq!(vk_to_macos_keycode(0xDC), Some(42)); // \|
        assert_eq!(vk_to_macos_keycode(0xDD), Some(30)); // ]}
        assert_eq!(vk_to_macos_keycode(0xDE), Some(39)); // '"

        // Password-critical editing / control keys
        assert_eq!(vk_to_macos_keycode(0x0D), Some(36)); // Return / Enter
        assert_eq!(vk_to_macos_keycode(0x08), Some(51)); // Backspace
        assert_eq!(vk_to_macos_keycode(0x09), Some(48)); // Tab
        assert_eq!(vk_to_macos_keycode(0x1B), Some(53)); // Escape
        assert_eq!(vk_to_macos_keycode(0x20), Some(49)); // Space
        assert_eq!(vk_to_macos_keycode(0x2E), Some(117)); // Forward Delete

        // Arrows & navigation
        assert_eq!(vk_to_macos_keycode(0x25), Some(123)); // Left
        assert_eq!(vk_to_macos_keycode(0x27), Some(124)); // Right
        assert_eq!(vk_to_macos_keycode(0x28), Some(125)); // Down
        assert_eq!(vk_to_macos_keycode(0x26), Some(126)); // Up
        assert_eq!(vk_to_macos_keycode(0x24), Some(115)); // Home
        assert_eq!(vk_to_macos_keycode(0x23), Some(119)); // End
        assert_eq!(vk_to_macos_keycode(0x21), Some(116)); // Page Up
        assert_eq!(vk_to_macos_keycode(0x22), Some(121)); // Page Down

        // Modifiers
        assert_eq!(vk_to_macos_keycode(0x10), Some(56)); // Shift -> Left Shift
        assert_eq!(vk_to_macos_keycode(0xA0), Some(56)); // Left Shift
        assert_eq!(vk_to_macos_keycode(0xA1), Some(60)); // Right Shift
        assert_eq!(vk_to_macos_keycode(0x11), Some(59)); // Control -> Left Control
        assert_eq!(vk_to_macos_keycode(0xA2), Some(59)); // Left Control
        assert_eq!(vk_to_macos_keycode(0xA3), Some(62)); // Right Control
        assert_eq!(vk_to_macos_keycode(0x12), Some(58)); // Alt -> Left Option
        assert_eq!(vk_to_macos_keycode(0xA4), Some(58)); // Left Option
        assert_eq!(vk_to_macos_keycode(0xA5), Some(61)); // Right Option
        assert_eq!(vk_to_macos_keycode(0x5B), Some(55)); // Left Command
        assert_eq!(vk_to_macos_keycode(0x5C), Some(54)); // Right Command
        assert_eq!(vk_to_macos_keycode(0x14), Some(57)); // Caps Lock

        // Unmapped VK returns None
        assert_eq!(vk_to_macos_keycode(0x00), None);
        assert_eq!(vk_to_macos_keycode(0xFF), None);
    }

    #[test]
    fn modifier_state_tracks_left_right_chords_and_capslock_toggle() {
        let mut state = ModifierState::default();
        assert_eq!(state.flags(), CG_EVENT_FLAG_NON_COALESCED);

        // Press Left Shift + Right Shift, release Right Shift -> Shift stays active via Left Shift.
        assert!(state.update_for_keycode(56, true));
        assert!(state.update_for_keycode(60, true));
        assert_ne!(state.flags() & CG_EVENT_FLAG_SHIFT, 0);
        assert_ne!(state.flags() & NX_DEVICELSHIFTKEYMASK, 0);
        assert_ne!(state.flags() & NX_DEVICERSHIFTKEYMASK, 0);

        assert!(state.update_for_keycode(60, false));
        assert_ne!(state.flags() & CG_EVENT_FLAG_SHIFT, 0);
        assert_ne!(state.flags() & NX_DEVICELSHIFTKEYMASK, 0);
        assert_eq!(state.flags() & NX_DEVICERSHIFTKEYMASK, 0);

        assert!(state.update_for_keycode(56, false));
        assert_eq!(state.flags() & CG_EVENT_FLAG_SHIFT, 0);

        // Control, Option, Command chords
        assert!(state.update_for_keycode(59, true)); // Left Control
        assert!(state.update_for_keycode(61, true)); // Right Option
        assert!(state.update_for_keycode(55, true)); // Left Command
        let chord = state.flags();
        assert_ne!(chord & CG_EVENT_FLAG_CONTROL, 0);
        assert_ne!(chord & NX_DEVICELCTLKEYMASK, 0);
        assert_ne!(chord & CG_EVENT_FLAG_ALTERNATE, 0);
        assert_ne!(chord & NX_DEVICERALTKEYMASK, 0);
        assert_ne!(chord & CG_EVENT_FLAG_COMMAND, 0);
        assert_ne!(chord & NX_DEVICELCMDKEYMASK, 0);

        // CapsLock toggles on press only, not on release.
        assert!(state.update_for_keycode(57, true));
        assert_ne!(state.flags() & CG_EVENT_FLAG_ALPHA_SHIFT, 0);
        assert!(state.update_for_keycode(57, false));
        assert_ne!(state.flags() & CG_EVENT_FLAG_ALPHA_SHIFT, 0);

        // clear_held releases held modifiers while preserving CapsLock state.
        state.clear_held();
        assert_eq!(state.flags() & CG_EVENT_FLAG_CONTROL, 0);
        assert_eq!(state.flags() & CG_EVENT_FLAG_ALTERNATE, 0);
        assert_eq!(state.flags() & CG_EVENT_FLAG_COMMAND, 0);
        assert_ne!(state.flags() & CG_EVENT_FLAG_ALPHA_SHIFT, 0);

        // Pressing CapsLock again turns it off.
        assert!(state.update_for_keycode(57, true));
        assert_eq!(state.flags() & CG_EVENT_FLAG_ALPHA_SHIFT, 0);

        // Regular key does not alter modifier state, while arrow adds auxiliary flags.
        assert!(!state.update_for_keycode(0, true)); // 'A'
        let arrow_flags = state.flags_for_keycode(123); // Left Arrow
        assert_ne!(arrow_flags & CG_EVENT_FLAG_SECONDARY_FN, 0);
        assert_ne!(arrow_flags & CG_EVENT_FLAG_NUMERIC_PAD, 0);
    }

    #[test]
    fn mouse_drag_and_button_specs_cover_all_five_buttons() {
        assert_eq!(
            mouse_move_event_spec(0),
            MouseEventSpec {
                event_type: CG_EVENT_MOUSE_MOVED,
                cg_button: CG_MOUSE_BUTTON_LEFT,
                button_number: None,
            }
        );
        assert_eq!(
            mouse_move_event_spec(CgMouseButton::Left.mask()),
            MouseEventSpec {
                event_type: CG_EVENT_LEFT_MOUSE_DRAGGED,
                cg_button: CG_MOUSE_BUTTON_LEFT,
                button_number: None,
            }
        );
        assert_eq!(
            mouse_move_event_spec(CgMouseButton::Right.mask()),
            MouseEventSpec {
                event_type: CG_EVENT_RIGHT_MOUSE_DRAGGED,
                cg_button: CG_MOUSE_BUTTON_RIGHT,
                button_number: None,
            }
        );
        assert_eq!(
            mouse_move_event_spec(CgMouseButton::Middle.mask()),
            MouseEventSpec {
                event_type: CG_EVENT_OTHER_MOUSE_DRAGGED,
                cg_button: CG_MOUSE_BUTTON_CENTER,
                button_number: Some(2),
            }
        );
        assert_eq!(
            mouse_move_event_spec(CgMouseButton::Back.mask()),
            MouseEventSpec {
                event_type: CG_EVENT_OTHER_MOUSE_DRAGGED,
                cg_button: CG_MOUSE_BUTTON_CENTER,
                button_number: Some(3),
            }
        );
        assert_eq!(
            mouse_move_event_spec(CgMouseButton::Forward.mask()),
            MouseEventSpec {
                event_type: CG_EVENT_OTHER_MOUSE_DRAGGED,
                cg_button: CG_MOUSE_BUTTON_CENTER,
                button_number: Some(4),
            }
        );
        // Priority: Left takes precedence over Right/Middle if simultaneously held.
        assert_eq!(
            mouse_move_event_spec(CgMouseButton::Left.mask() | CgMouseButton::Right.mask())
                .event_type,
            CG_EVENT_LEFT_MOUSE_DRAGGED
        );

        // Button press/release specs
        assert_eq!(
            mouse_button_event_spec(CgMouseButton::Left, true).event_type,
            CG_EVENT_LEFT_MOUSE_DOWN
        );
        assert_eq!(
            mouse_button_event_spec(CgMouseButton::Left, false).event_type,
            CG_EVENT_LEFT_MOUSE_UP
        );
        assert_eq!(
            mouse_button_event_spec(CgMouseButton::Right, true).event_type,
            CG_EVENT_RIGHT_MOUSE_DOWN
        );
        assert_eq!(
            mouse_button_event_spec(CgMouseButton::Right, false).event_type,
            CG_EVENT_RIGHT_MOUSE_UP
        );
        assert_eq!(
            mouse_button_event_spec(CgMouseButton::Middle, true),
            MouseEventSpec {
                event_type: CG_EVENT_OTHER_MOUSE_DOWN,
                cg_button: CG_MOUSE_BUTTON_CENTER,
                button_number: Some(2),
            }
        );
        assert_eq!(
            mouse_button_event_spec(CgMouseButton::Back, true).button_number,
            Some(3)
        );
        assert_eq!(
            mouse_button_event_spec(CgMouseButton::Forward, false),
            MouseEventSpec {
                event_type: CG_EVENT_OTHER_MOUSE_UP,
                cg_button: CG_MOUSE_BUTTON_CENTER,
                button_number: Some(4),
            }
        );
    }

    #[test]
    fn click_tracker_increments_within_timeout_and_resets_when_moved_or_expired() {
        let mut tracker = ClickTracker::default();
        let t0 = Instant::now();
        assert_eq!(tracker.record(CgMouseButton::Left, true, (100, 100), t0), 1);
        assert_eq!(
            tracker.record(
                CgMouseButton::Left,
                false,
                (100, 100),
                t0 + Duration::from_millis(20)
            ),
            1
        );
        assert_eq!(
            tracker.record(
                CgMouseButton::Left,
                true,
                (102, 101),
                t0 + Duration::from_millis(120)
            ),
            2
        );
        // Moved too far -> resets to single click.
        assert_eq!(
            tracker.record(
                CgMouseButton::Left,
                true,
                (200, 200),
                t0 + Duration::from_millis(180)
            ),
            1
        );
        // Expired timeout -> resets to single click.
        assert_eq!(
            tracker.record(
                CgMouseButton::Left,
                true,
                (200, 200),
                t0 + Duration::from_millis(800)
            ),
            1
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cg_input_builds_valid_events_with_null_source_without_posting() -> Result<()> {
        let mut cg = MacosCgInput {
            source: OwnedCgEventSource(None),
            position: (120, 240),
            has_position: true,
            pressed_buttons_mask: 0,
            modifiers: ModifierState::default(),
            clicks: ClickTracker::default(),
        };
        assert_eq!(cg.source_kind(), "null");

        // Shift + 'A' carries Shift flag on the generated CGEvent.
        let shift_down = cg.build_key_event(56, true)?;
        assert_ne!(
            unsafe { CGEventGetFlags(shift_down.0) } & CG_EVENT_FLAG_SHIFT,
            0
        );
        let a_down = cg.build_key_event(0, true)?;
        assert_ne!(
            unsafe { CGEventGetFlags(a_down.0) } & CG_EVENT_FLAG_SHIFT,
            0
        );
        let shift_up = cg.build_key_event(56, false)?;
        assert_eq!(
            unsafe { CGEventGetFlags(shift_up.0) } & CG_EVENT_FLAG_SHIFT,
            0
        );

        // Middle button press + drag sets OtherMouseDragged & button number 2 & delta.
        let mid_down = cg.build_mouse_button_event(CgMouseButton::Middle, true)?;
        assert_eq!(
            unsafe { CGEventGetType(mid_down.0) },
            CG_EVENT_OTHER_MOUSE_DOWN
        );
        assert_eq!(
            unsafe { CGEventGetIntegerValueField(mid_down.0, CG_MOUSE_EVENT_BUTTON_NUMBER) },
            2
        );
        let drag = cg.build_mouse_move_event(150, 260)?;
        assert_eq!(
            unsafe { CGEventGetType(drag.0) },
            CG_EVENT_OTHER_MOUSE_DRAGGED
        );
        let loc = unsafe { CGEventGetLocation(drag.0) };
        assert_eq!((loc.x, loc.y), (150.0, 260.0));
        assert_eq!(
            unsafe { CGEventGetIntegerValueField(drag.0, CG_MOUSE_EVENT_DELTA_X) },
            30
        );
        assert_eq!(
            unsafe { CGEventGetIntegerValueField(drag.0, CG_MOUSE_EVENT_DELTA_Y) },
            20
        );

        // Scroll wheel event constructs cleanly with NULL source.
        let scroll = cg.build_scroll_event(-2, false)?;
        assert_eq!(unsafe { CGEventGetType(scroll.0) }, 22); // kCGEventScrollWheel
        Ok(())
    }
}
