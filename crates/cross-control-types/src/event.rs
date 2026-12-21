//! Input event types.
//!
//! Platform-agnostic representations of keyboard, mouse, and scroll events.

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use crate::device::DeviceId;

/// A captured input event with metadata.
#[derive(Debug, Clone, Serialize, Deserialize, Encode, Decode)]
pub struct CapturedEvent {
    /// Which device produced this event.
    pub device_id: DeviceId,
    /// Microsecond timestamp (monotonic, relative to session start).
    pub timestamp_us: u64,
    /// The event itself.
    pub event: InputEvent,
}

/// A platform-agnostic input event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub enum InputEvent {
    /// Key press or release.
    Key { code: KeyCode, state: ButtonState },

    /// Relative mouse motion.
    MouseMove { dx: i32, dy: i32 },

    /// Absolute mouse position (normalised 0.0..1.0).
    MouseMoveAbsolute { x: f64, y: f64 },

    /// Mouse button press or release.
    MouseButton {
        button: MouseButton,
        state: ButtonState,
    },

    /// Scroll wheel.
    Scroll {
        axis: ScrollAxis,
        direction: ScrollDirection,
        /// Scroll amount (positive = forward/right, negative = backward/left).
        /// For discrete scrolls this is typically 1; for smooth scrolling it
        /// may be fractional.
        amount: f64,
    },
}

/// Button/key state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum ButtonState {
    Pressed,
    Released,
}

/// Keyboard key code.
///
/// Uses a subset of USB HID usage codes for cross-platform compatibility.
/// Platform backends translate native scancodes to/from these codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum KeyCode {
    // Letters
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,

    // Numbers
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,

    // Function keys
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,

    // Modifiers
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
    LeftMeta,
    RightMeta,

    // Navigation
    Enter,
    Escape,
    Backspace,
    Tab,
    Space,
    CapsLock,
    PrintScreen,
    ScrollLock,
    Pause,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,

    // Punctuation
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Backquote,
    Comma,
    Period,
    Slash,

    // Numpad
    NumLock,
    NumpadDivide,
    NumpadMultiply,
    NumpadSubtract,
    NumpadAdd,
    NumpadEnter,
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadDecimal,

    // Media
    Mute,
    VolumeUp,
    VolumeDown,

    /// Fallback for unmapped keys. The value is the raw platform scancode.
    Unknown(u32),
}

impl KeyCode {
    /// Every named key, i.e. every variant except [`KeyCode::Unknown`].
    ///
    /// Platform key maps use this to check that no named key is left
    /// without a mapping.
    #[must_use]
    pub fn named() -> &'static [KeyCode] {
        Self::NAMED
    }

    /// Every named key, i.e. every variant except [`KeyCode::Unknown`].
    const NAMED: &'static [KeyCode] = &[
        KeyCode::KeyA,
        KeyCode::KeyB,
        KeyCode::KeyC,
        KeyCode::KeyD,
        KeyCode::KeyE,
        KeyCode::KeyF,
        KeyCode::KeyG,
        KeyCode::KeyH,
        KeyCode::KeyI,
        KeyCode::KeyJ,
        KeyCode::KeyK,
        KeyCode::KeyL,
        KeyCode::KeyM,
        KeyCode::KeyN,
        KeyCode::KeyO,
        KeyCode::KeyP,
        KeyCode::KeyQ,
        KeyCode::KeyR,
        KeyCode::KeyS,
        KeyCode::KeyT,
        KeyCode::KeyU,
        KeyCode::KeyV,
        KeyCode::KeyW,
        KeyCode::KeyX,
        KeyCode::KeyY,
        KeyCode::KeyZ,
        KeyCode::Digit0,
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
        KeyCode::Digit7,
        KeyCode::Digit8,
        KeyCode::Digit9,
        KeyCode::F1,
        KeyCode::F2,
        KeyCode::F3,
        KeyCode::F4,
        KeyCode::F5,
        KeyCode::F6,
        KeyCode::F7,
        KeyCode::F8,
        KeyCode::F9,
        KeyCode::F10,
        KeyCode::F11,
        KeyCode::F12,
        KeyCode::LeftShift,
        KeyCode::RightShift,
        KeyCode::LeftCtrl,
        KeyCode::RightCtrl,
        KeyCode::LeftAlt,
        KeyCode::RightAlt,
        KeyCode::LeftMeta,
        KeyCode::RightMeta,
        KeyCode::Enter,
        KeyCode::Escape,
        KeyCode::Backspace,
        KeyCode::Tab,
        KeyCode::Space,
        KeyCode::CapsLock,
        KeyCode::PrintScreen,
        KeyCode::ScrollLock,
        KeyCode::Pause,
        KeyCode::Insert,
        KeyCode::Delete,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::ArrowUp,
        KeyCode::ArrowDown,
        KeyCode::ArrowLeft,
        KeyCode::ArrowRight,
        KeyCode::Minus,
        KeyCode::Equal,
        KeyCode::BracketLeft,
        KeyCode::BracketRight,
        KeyCode::Backslash,
        KeyCode::Semicolon,
        KeyCode::Quote,
        KeyCode::Backquote,
        KeyCode::Comma,
        KeyCode::Period,
        KeyCode::Slash,
        KeyCode::NumLock,
        KeyCode::NumpadDivide,
        KeyCode::NumpadMultiply,
        KeyCode::NumpadSubtract,
        KeyCode::NumpadAdd,
        KeyCode::NumpadEnter,
        KeyCode::Numpad0,
        KeyCode::Numpad1,
        KeyCode::Numpad2,
        KeyCode::Numpad3,
        KeyCode::Numpad4,
        KeyCode::Numpad5,
        KeyCode::Numpad6,
        KeyCode::Numpad7,
        KeyCode::Numpad8,
        KeyCode::Numpad9,
        KeyCode::NumpadDecimal,
        KeyCode::Mute,
        KeyCode::VolumeUp,
        KeyCode::VolumeDown,
    ];

    /// Looks up a key by its variant name, e.g. `"LeftCtrl"` or `"F12"`.
    ///
    /// These are the names used in `[input] release_hotkey`. Returns `None`
    /// for anything else, including `Unknown`, which has no name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<KeyCode> {
        Self::NAMED
            .iter()
            .copied()
            .find(|k| format!("{k:?}") == name)
    }
}

/// Mouse button identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    /// Extra buttons beyond the standard five.
    Other(u16),
}

/// Scroll axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum ScrollAxis {
    Vertical,
    Horizontal,
}

/// Scroll direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum ScrollDirection {
    /// Forward (scroll up) or right.
    Positive,
    /// Backward (scroll down) or left.
    Negative,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_code_from_name_round_trips() {
        let keys = [
            KeyCode::KeyA,
            KeyCode::KeyZ,
            KeyCode::Digit0,
            KeyCode::F1,
            KeyCode::F12,
            KeyCode::LeftShift,
            KeyCode::RightCtrl,
            KeyCode::LeftAlt,
            KeyCode::RightMeta,
            KeyCode::Escape,
            KeyCode::Space,
            KeyCode::ArrowRight,
            KeyCode::Backquote,
            KeyCode::NumpadDecimal,
            KeyCode::VolumeDown,
        ];
        for k in keys {
            assert_eq!(KeyCode::from_name(&format!("{k:?}")), Some(k));
        }
        for &k in KeyCode::NAMED {
            assert_eq!(KeyCode::from_name(&format!("{k:?}")), Some(k));
        }
        assert_eq!(KeyCode::from_name("LeftCtrl"), Some(KeyCode::LeftCtrl));
        assert_eq!(KeyCode::from_name("F12"), Some(KeyCode::F12));
    }

    #[test]
    fn key_code_from_name_rejects_unknown_names() {
        for bad in [
            "Ctrl",
            "",
            "F-12",
            "LeftControl",
            "leftctrl",
            "Unknown",
            "Unknown(5)",
        ] {
            assert_eq!(KeyCode::from_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn input_event_key_roundtrip() {
        let event = InputEvent::Key {
            code: KeyCode::KeyA,
            state: ButtonState::Pressed,
        };
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(&event, config).unwrap();
        let (decoded, _): (InputEvent, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn input_event_mouse_move_roundtrip() {
        let event = InputEvent::MouseMove { dx: -42, dy: 100 };
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(&event, config).unwrap();
        let (decoded, _): (InputEvent, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn input_event_scroll_roundtrip() {
        let event = InputEvent::Scroll {
            axis: ScrollAxis::Vertical,
            direction: ScrollDirection::Negative,
            amount: 1.5,
        };
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(&event, config).unwrap();
        let (decoded, _): (InputEvent, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn input_event_mouse_button_roundtrip() {
        let event = InputEvent::MouseButton {
            button: MouseButton::Left,
            state: ButtonState::Released,
        };
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(&event, config).unwrap();
        let (decoded, _): (InputEvent, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn captured_event_roundtrip() {
        let event = CapturedEvent {
            device_id: DeviceId(1),
            timestamp_us: 123_456_789,
            event: InputEvent::Key {
                code: KeyCode::LeftCtrl,
                state: ButtonState::Pressed,
            },
        };
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(&event, config).unwrap();
        let (decoded, _): (CapturedEvent, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(event.device_id, decoded.device_id);
        assert_eq!(event.timestamp_us, decoded.timestamp_us);
        assert_eq!(event.event, decoded.event);
    }

    #[test]
    fn unknown_keycode_roundtrip() {
        let event = InputEvent::Key {
            code: KeyCode::Unknown(0xDEAD),
            state: ButtonState::Pressed,
        };
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(&event, config).unwrap();
        let (decoded, _): (InputEvent, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn mouse_button_other_roundtrip() {
        let event = InputEvent::MouseButton {
            button: MouseButton::Other(42),
            state: ButtonState::Pressed,
        };
        let config = bincode::config::standard();
        let bytes = bincode::encode_to_vec(&event, config).unwrap();
        let (decoded, _): (InputEvent, _) = bincode::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(event, decoded);
    }
}
