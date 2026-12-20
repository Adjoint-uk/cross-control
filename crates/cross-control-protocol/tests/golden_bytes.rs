//! Golden-bytes tests pinning the wire encoding of every protocol message.
//!
//! ADR 0004 freezes the protocol before 1.0. Each case below encodes one
//! representative value with the real codec ([`encode_message`]) and compares
//! the full frame (4-byte big-endian length prefix + bincode v2 payload)
//! against a hex string checked in here.
//!
//! If one of these tests fails, the wire format changed. Do NOT just update
//! the golden value: changing a golden value needs a protocol version bump
//! (`PROTOCOL_VERSION` in `cross-control-types`) and a note in its history.
//!
//! Adding a message or input-event variant fails to compile until it is
//! added to `message_variant` / `control_variant` / `clipboard_variant` /
//! `input_event_variant`, and then fails the coverage test until it has a
//! golden case.

use std::collections::BTreeSet;

use cross_control_protocol::wire::{decode_message, encode_message};
use cross_control_types::message::{
    ClipboardMessage, ControlMessage, InputMessage, Message, ProtocolVersion, PROTOCOL_VERSION,
};
use cross_control_types::{
    ButtonState, ClipboardContent, ClipboardFormat, DeviceCapability, DeviceId, DeviceInfo,
    DisplayLayout, InputEvent, KeyCode, MachineId, MouseButton, ScreenEdge, ScreenGeometry,
    ScrollAxis, ScrollDirection,
};

/// Every variant that must have a golden case. Keep in sync with the
/// exhaustive `*_variant` functions below.
const ALL_VARIANTS: &[&str] = &[
    "Message::Control",
    "Message::Input",
    "Message::Clipboard",
    "Control::Hello",
    "Control::Welcome",
    "Control::DeviceAnnounce",
    "Control::DeviceGone",
    "Control::ScreenUpdate",
    "Control::Enter",
    "Control::EnterAck",
    "Control::Leave",
    "Control::Ping",
    "Control::Pong",
    "Control::Clipboard",
    "Control::Bye",
    "Control::EnterReject",
    "Clipboard::Offer",
    "Clipboard::Request",
    "Clipboard::Data",
    "InputEvent::Key",
    "InputEvent::MouseMove",
    "InputEvent::MouseMoveAbsolute",
    "InputEvent::MouseButton",
    "InputEvent::Scroll",
];

// No wildcard arms below: a new variant must break the build here.

fn message_variant(m: &Message) -> &'static str {
    match m {
        Message::Control(_) => "Message::Control",
        Message::Input(_) => "Message::Input",
        Message::Clipboard(_) => "Message::Clipboard",
    }
}

fn control_variant(m: &ControlMessage) -> &'static str {
    match m {
        ControlMessage::Hello { .. } => "Control::Hello",
        ControlMessage::Welcome { .. } => "Control::Welcome",
        ControlMessage::DeviceAnnounce(_) => "Control::DeviceAnnounce",
        ControlMessage::DeviceGone { .. } => "Control::DeviceGone",
        ControlMessage::ScreenUpdate(_) => "Control::ScreenUpdate",
        ControlMessage::Enter { .. } => "Control::Enter",
        ControlMessage::EnterAck => "Control::EnterAck",
        ControlMessage::Leave { .. } => "Control::Leave",
        ControlMessage::Ping { .. } => "Control::Ping",
        ControlMessage::Pong { .. } => "Control::Pong",
        ControlMessage::Clipboard(_) => "Control::Clipboard",
        ControlMessage::Bye => "Control::Bye",
        ControlMessage::EnterReject => "Control::EnterReject",
    }
}

fn clipboard_variant(m: &ClipboardMessage) -> &'static str {
    match m {
        ClipboardMessage::Offer { .. } => "Clipboard::Offer",
        ClipboardMessage::Request { .. } => "Clipboard::Request",
        ClipboardMessage::Data(_) => "Clipboard::Data",
    }
}

fn input_event_variant(e: &InputEvent) -> &'static str {
    match e {
        InputEvent::Key { .. } => "InputEvent::Key",
        InputEvent::MouseMove { .. } => "InputEvent::MouseMove",
        InputEvent::MouseMoveAbsolute { .. } => "InputEvent::MouseMoveAbsolute",
        InputEvent::MouseButton { .. } => "InputEvent::MouseButton",
        InputEvent::Scroll { .. } => "InputEvent::Scroll",
    }
}

/// Every variant name a message exercises, itself included.
fn variants_of(m: &Message) -> Vec<&'static str> {
    let mut v = vec![message_variant(m)];
    match m {
        Message::Control(c) => {
            v.push(control_variant(c));
            if let ControlMessage::Clipboard(cb) = c {
                v.push(clipboard_variant(cb));
            }
        }
        Message::Input(i) => v.extend(i.events.iter().map(input_event_variant)),
        Message::Clipboard(cb) => v.push(clipboard_variant(cb)),
    }
    v
}

/// A fixed machine id (`00 01 .. 0f`), built by decoding its wire form
/// (16-byte length prefix + 16 bytes) so the test needs no uuid dependency.
fn machine_id() -> MachineId {
    let mut bytes = vec![16u8];
    bytes.extend(0u8..16);
    decode_message(&bytes).expect("machine id decodes")
}

fn layout() -> DisplayLayout {
    DisplayLayout::new(vec![
        ScreenGeometry::new(1920, 1080),
        ScreenGeometry {
            width: 1280,
            height: 720,
            x: -1280,
            y: 100,
        },
    ])
}

fn input(events: Vec<InputEvent>) -> Message {
    Message::Input(InputMessage {
        device_id: DeviceId(3),
        timestamp_us: 1_000_000,
        events,
    })
}

/// (name, value, golden hex of the full length-prefixed frame).
#[allow(clippy::too_many_lines)]
fn cases() -> Vec<(&'static str, Message, &'static str)> {
    vec![
        (
            "hello",
            Message::Control(ControlMessage::Hello {
                version: PROTOCOL_VERSION,
                machine_id: machine_id(),
                name: "host".to_string(),
                layout: layout(),
            }),
            "0000002d0000000310000102030405060708090a0b0c0d0e0f04686f737402fb8007fb38040000fb0005fbd002fbff09c8",
        ),
        (
            "welcome",
            Message::Control(ControlMessage::Welcome {
                version: ProtocolVersion { major: 0, minor: 3 },
                machine_id: machine_id(),
                name: "peer".to_string(),
                layout: DisplayLayout::single(2560, 1440),
            }),
            "000000230001000310000102030405060708090a0b0c0d0e0f047065657201fb000afba0050000",
        ),
        (
            "device_announce",
            Message::Control(ControlMessage::DeviceAnnounce(DeviceInfo {
                id: DeviceId(7),
                name: "kbd".to_string(),
                capabilities: vec![
                    DeviceCapability::Keyboard,
                    DeviceCapability::RelativeMouse,
                    DeviceCapability::AbsoluteMouse,
                    DeviceCapability::Scroll,
                ],
            })),
            "0000000c000207036b62640400010203",
        ),
        (
            "device_gone",
            Message::Control(ControlMessage::DeviceGone {
                device_id: DeviceId(7),
            }),
            "00000003000307",
        ),
        (
            "screen_update",
            Message::Control(ControlMessage::ScreenUpdate(layout())),
            "00000015000402fb8007fb38040000fb0005fbd002fbff09c8",
        ),
        (
            "enter",
            Message::Control(ControlMessage::Enter {
                edge: ScreenEdge::Right,
                position: 540,
                exit_edges: vec![ScreenEdge::Left, ScreenEdge::Top, ScreenEdge::Bottom],
            }),
            "0000000a000501fb1c0203000203",
        ),
        ("enter_ack", Message::Control(ControlMessage::EnterAck), "000000020006"),
        (
            "leave",
            Message::Control(ControlMessage::Leave {
                edge: ScreenEdge::Left,
                position: 300,
            }),
            "00000006000700fb2c01",
        ),
        (
            "ping",
            Message::Control(ControlMessage::Ping { seq: 12345 }),
            "000000050008fb3930",
        ),
        (
            "pong",
            Message::Control(ControlMessage::Pong { seq: 12345 }),
            "000000050009fb3930",
        ),
        (
            "control_clipboard",
            Message::Control(ControlMessage::Clipboard(ClipboardMessage::Request {
                format: ClipboardFormat::Png,
            })),
            "00000004000a0102",
        ),
        ("bye", Message::Control(ControlMessage::Bye), "00000002000b"),
        (
            "enter_reject",
            Message::Control(ControlMessage::EnterReject),
            "00000002000c",
        ),
        (
            "input_key",
            input(vec![InputEvent::Key {
                code: KeyCode::KeyA,
                state: ButtonState::Pressed,
            }]),
            "0000000b0103fc40420f0001000000",
        ),
        (
            "input_key_unknown",
            input(vec![InputEvent::Key {
                code: KeyCode::Unknown(0xDEAD),
                state: ButtonState::Released,
            }]),
            "0000000e0103fc40420f0001006afbadde01",
        ),
        (
            "input_mouse_move",
            input(vec![InputEvent::MouseMove { dx: -3, dy: 9 }]),
            "0000000b0103fc40420f0001010512",
        ),
        (
            "input_mouse_move_absolute",
            input(vec![InputEvent::MouseMoveAbsolute { x: 0.5, y: 0.25 }]),
            "000000190103fc40420f000102000000000000e03f000000000000d03f",
        ),
        (
            "input_mouse_button",
            input(vec![
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    state: ButtonState::Pressed,
                },
                InputEvent::MouseButton {
                    button: MouseButton::Other(42),
                    state: ButtonState::Released,
                },
            ]),
            "0000000f0103fc40420f000203000003052a01",
        ),
        (
            "input_scroll",
            input(vec![InputEvent::Scroll {
                axis: ScrollAxis::Horizontal,
                direction: ScrollDirection::Negative,
                amount: 1.5,
            }]),
            "000000130103fc40420f0001040101000000000000f83f",
        ),
        (
            "clipboard_offer",
            Message::Clipboard(ClipboardMessage::Offer {
                formats: vec![
                    ClipboardFormat::PlainText,
                    ClipboardFormat::Html,
                    ClipboardFormat::Png,
                ],
                size_hint: 1024,
            }),
            "00000009020003000102fb0004",
        ),
        (
            "clipboard_request",
            Message::Clipboard(ClipboardMessage::Request {
                format: ClipboardFormat::Html,
            }),
            "00000003020101",
        ),
        (
            "clipboard_data",
            Message::Clipboard(ClipboardMessage::Data(ClipboardContent::text("hi"))),
            "00000006020200026869",
        ),
    ]
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}

#[test]
fn golden_encodings_are_stable() {
    for (name, msg, golden) in cases() {
        let frame = encode_message(&msg).unwrap();
        assert_eq!(
            to_hex(&frame),
            golden,
            "wire encoding of `{name}` changed: this needs a protocol version bump"
        );
    }
}

#[test]
fn golden_values_decode_to_the_original() {
    for (name, msg, golden) in cases() {
        let frame: Vec<u8> = (0..golden.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&golden[i..i + 2], 16).unwrap())
            .collect();
        let len = u32::from_be_bytes(frame[..4].try_into().unwrap());
        assert_eq!(len as usize, frame.len() - 4, "`{name}` length prefix");

        let decoded: Message = decode_message(&frame[4..]).unwrap();
        // `Message` has no `PartialEq`; compare structure via `Debug`, and
        // the encoding again so nothing is lost to a lossy `Debug`.
        assert_eq!(format!("{decoded:?}"), format!("{msg:?}"), "`{name}`");
        assert_eq!(encode_message(&decoded).unwrap(), frame, "`{name}`");
    }
}

#[test]
fn every_variant_has_a_golden_case() {
    let covered: BTreeSet<&str> = cases()
        .iter()
        .flat_map(|(_, m, _)| variants_of(m))
        .collect();
    let all: BTreeSet<&str> = ALL_VARIANTS.iter().copied().collect();
    let missing: Vec<_> = all.difference(&covered).collect();
    assert!(
        missing.is_empty(),
        "variants without a golden case: {missing:?}"
    );
    let unknown: Vec<_> = covered.difference(&all).collect();
    assert!(
        unknown.is_empty(),
        "variants missing from ALL_VARIANTS: {unknown:?}"
    );
}
