//! Zwift Click V2 protocol: pure parsing, no I/O.
//!
//! Unofficial reverse engineering of Zwift's proprietary protocol.
//! After a plain `RideOn` handshake the keypad notifications are unencrypted protobuf
//! (the ECDH/AES-CCM layer only applies to Zwift Play). The left unit is locked to
//! Zwift and goes silent after ~1 min; the right unit is not.

use crate::errors::AppError;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;

/// Zwift, Inc. Bluetooth company id (0x094A).
pub const ZWIFT_COMPANY_ID: u16 = 2378;
/// Handshake written (without response) to the sync-RX characteristic.
pub const RIDE_ON: [u8; 6] = *b"RideOn";

const DEVICE_TYPE_CLICK_V2_RIGHT: u8 = 0x0A;
const DEVICE_TYPE_CLICK_V2_LEFT: u8 = 0x0B;
const OPCODE_CONTROLLER_NOTIFICATION: u8 = 0x23;
const FIELD_BUTTON_MAP: u64 = 1;

/// Which physical unit of the Click V2 a peripheral is.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Type)]
pub enum ControllerSide {
    Left,
    Right,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Type)]
pub enum ControllerButton {
    Up,
    Down,
    Left,
    Right,
    Y,
    Z,
    A,
    B,
    Minus,
    Plus,
}

/// Bit in the keypad button map for each button, per unit. A bit is *clear* while
/// the button is pressed. Verified on a real Click V2 (all ten buttons, on Linux);
/// community sources disagree on the Z and shift bits, so recheck them if firmware changes.
const LEFT_UNIT: [(ControllerButton, u32); 5] = [
    (ControllerButton::Left, 0x0001),
    (ControllerButton::Up, 0x0002),
    (ControllerButton::Right, 0x0004),
    (ControllerButton::Down, 0x0008),
    (ControllerButton::Minus, 0x0100),
];
const RIGHT_UNIT: [(ControllerButton, u32); 5] = [
    (ControllerButton::A, 0x0010),
    (ControllerButton::B, 0x0020),
    (ControllerButton::Y, 0x0040),
    (ControllerButton::Z, 0x0080),
    (ControllerButton::Plus, 0x1000),
];

/// Identify a Click V2 unit from its advertised manufacturer data. `None` for any
/// other device (including the single-unit Click V1, which is not supported).
pub fn side_from_manufacturer_data(data: &HashMap<u16, Vec<u8>>) -> Option<ControllerSide> {
    match *data.get(&ZWIFT_COMPANY_ID)?.first()? {
        DEVICE_TYPE_CLICK_V2_RIGHT => Some(ControllerSide::Right),
        DEVICE_TYPE_CLICK_V2_LEFT => Some(ControllerSide::Left),
        _ => None,
    }
}

/// Decode one notification. `Ok(Some(buttons))` is the full set currently pressed
/// (the device repeats it while held); `Ok(None)` is any other message (idle,
/// battery, handshake echo) that carries no button state.
pub fn parse_controller_message(
    side: ControllerSide,
    packet: &[u8],
) -> Result<Option<Vec<ControllerButton>>, AppError> {
    let Some((&OPCODE_CONTROLLER_NOTIFICATION, body)) = packet.split_first() else {
        return Ok(None);
    };
    let button_map = read_button_map(body)?;
    let unit = match side {
        ControllerSide::Left => &LEFT_UNIT,
        ControllerSide::Right => &RIGHT_UNIT,
    };
    // Active-low: a clear bit means pressed. Bits owned by the other unit are ignored.
    Ok(Some(
        unit.iter()
            .filter(|(_, bit)| button_map & bit == 0)
            .map(|(button, _)| *button)
            .collect(),
    ))
}

fn parse_error(msg: &str) -> AppError {
    AppError::ZwiftParseError(msg.to_string())
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, AppError> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *buf
            .get(*pos)
            .ok_or_else(|| parse_error("truncated varint"))?;
        *pos += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(parse_error("varint too long"))
}

// Minimal protobuf walk: only field 1 (the button map) matters; every other field,
// including the repeated analog paddles in field 3, is skipped by wire type.
fn read_button_map(body: &[u8]) -> Result<u32, AppError> {
    let mut pos = 0;
    let mut button_map = None;
    while pos < body.len() {
        let tag = read_varint(body, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (FIELD_BUTTON_MAP, 0) => button_map = Some(read_varint(body, &mut pos)? as u32),
            (_, 0) => {
                read_varint(body, &mut pos)?;
            }
            (_, 1) => pos += 8,
            (_, 2) => {
                let len = read_varint(body, &mut pos)? as usize;
                pos = pos.saturating_add(len);
            }
            (_, 5) => pos += 4,
            _ => return Err(parse_error("unsupported wire type")),
        }
        if pos > body.len() {
            return Err(parse_error("truncated field"));
        }
    }
    // An absent map would decode as "everything pressed" (active-low), so reject it.
    button_map.ok_or_else(|| parse_error("keypad message without button map"))
}

/// Turns the repeated "currently pressed" snapshots into press/release edges.
#[derive(Default)]
pub struct ButtonTracker {
    held: Vec<ControllerButton>,
}

impl ButtonTracker {
    /// Returns `(button, pressed)` for every change since the previous snapshot,
    /// releases first.
    pub fn update(&mut self, now: &[ControllerButton]) -> Vec<(ControllerButton, bool)> {
        let released = self.held.iter().filter(|b| !now.contains(b));
        let pressed = now.iter().filter(|b| !self.held.contains(b));
        let edges = released
            .map(|b| (*b, false))
            .chain(pressed.map(|b| (*b, true)))
            .collect();
        self.held = now.to_vec();
        edges
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ControllerButton::*;

    // Active-low: the device sends the complement of the pressed bits.
    fn keypad(pressed_mask: u32) -> Vec<u8> {
        let mut packet = vec![OPCODE_CONTROLLER_NOTIFICATION, 0x08];
        let mut value = !pressed_mask;
        loop {
            let byte = (value & 0x7F) as u8;
            value >>= 7;
            if value == 0 {
                packet.push(byte);
                break;
            }
            packet.push(byte | 0x80);
        }
        packet
    }

    fn advert(first_byte: u8) -> HashMap<u16, Vec<u8>> {
        HashMap::from([(ZWIFT_COMPANY_ID, vec![first_byte, 0x01])])
    }

    #[test]
    fn side_given_click_v2_right_type_should_be_right() {
        assert_eq!(
            side_from_manufacturer_data(&advert(0x0A)),
            Some(ControllerSide::Right)
        );
    }

    #[test]
    fn side_given_click_v2_left_type_should_be_left() {
        assert_eq!(
            side_from_manufacturer_data(&advert(0x0B)),
            Some(ControllerSide::Left)
        );
    }

    #[test]
    fn side_given_click_v1_or_play_type_should_be_none() {
        assert_eq!(side_from_manufacturer_data(&advert(0x09)), None);
        assert_eq!(side_from_manufacturer_data(&advert(0x02)), None);
    }

    #[test]
    fn side_given_other_company_or_empty_payload_should_be_none() {
        let other = HashMap::from([(0x004C_u16, vec![0x0A])]);
        assert_eq!(side_from_manufacturer_data(&other), None);
        let empty = HashMap::from([(ZWIFT_COMPANY_ID, vec![])]);
        assert_eq!(side_from_manufacturer_data(&empty), None);
    }

    #[test]
    fn parse_given_no_button_down_should_return_empty_set() {
        let got = parse_controller_message(ControllerSide::Right, &keypad(0)).unwrap();
        assert_eq!(got, Some(vec![]));
    }

    #[test]
    fn parse_given_right_unit_buttons_should_map_each_one() {
        let cases = [(0x10, A), (0x20, B), (0x40, Y), (0x80, Z), (0x1000, Plus)];
        for (mask, button) in cases {
            let got = parse_controller_message(ControllerSide::Right, &keypad(mask)).unwrap();
            assert_eq!(got, Some(vec![button]), "mask {mask:#x}");
        }
    }

    #[test]
    fn parse_given_left_unit_buttons_should_map_each_one() {
        let cases = [
            (0x1, Left),
            (0x2, Up),
            (0x4, Right),
            (0x8, Down),
            (0x100, Minus),
        ];
        for (mask, button) in cases {
            let got = parse_controller_message(ControllerSide::Left, &keypad(mask)).unwrap();
            assert_eq!(got, Some(vec![button]), "mask {mask:#x}");
        }
    }

    #[test]
    fn parse_given_two_buttons_should_report_both() {
        let got = parse_controller_message(ControllerSide::Right, &keypad(0x10 | 0x20)).unwrap();
        assert_eq!(got, Some(vec![A, B]));
    }

    #[test]
    fn parse_given_bit_of_the_other_unit_should_ignore_it() {
        // A left unit never owns the A button bit, so it must not surface as a press.
        let got = parse_controller_message(ControllerSide::Left, &keypad(0x10)).unwrap();
        assert_eq!(got, Some(vec![]));
    }

    #[test]
    fn parse_given_unknown_and_analog_fields_should_still_find_button_map() {
        // field 3 (length-delimited analog paddle) before and field 5 (varint) after.
        let mut packet = vec![OPCODE_CONTROLLER_NOTIFICATION, 0x1A, 0x02, 0x08, 0x01];
        packet.extend_from_slice(&keypad(0x40)[1..]);
        packet.extend_from_slice(&[0x28, 0x07]);
        let got = parse_controller_message(ControllerSide::Right, &packet).unwrap();
        assert_eq!(got, Some(vec![Y]));
    }

    #[test]
    fn parse_given_non_keypad_messages_should_return_none() {
        let idle: &[u8] = &[0x15];
        let ride_on_echo: &[u8] = &[0x52, 0x69, 0x64, 0x65, 0x4F, 0x6E, 0x02, 0x03];
        let battery: &[u8] = &[0x19, 0x08, 0x50];
        for packet in [idle, ride_on_echo, battery, &[]] {
            assert_eq!(
                parse_controller_message(ControllerSide::Right, packet).unwrap(),
                None
            );
        }
    }

    #[test]
    fn parse_given_keypad_without_button_map_should_error() {
        // An absent map would decode as "everything pressed": reject it instead.
        let packet: &[u8] = &[OPCODE_CONTROLLER_NOTIFICATION, 0x28, 0x07];
        assert!(parse_controller_message(ControllerSide::Right, packet).is_err());
    }

    #[test]
    fn parse_given_truncated_varint_or_field_should_error() {
        let cut_varint: &[u8] = &[OPCODE_CONTROLLER_NOTIFICATION, 0x08, 0xFF];
        assert!(parse_controller_message(ControllerSide::Right, cut_varint).is_err());
        let cut_field: &[u8] = &[OPCODE_CONTROLLER_NOTIFICATION, 0x1A, 0x05, 0x00];
        assert!(parse_controller_message(ControllerSide::Right, cut_field).is_err());
    }

    #[test]
    fn tracker_given_press_hold_release_should_emit_each_edge_once() {
        let mut tracker = ButtonTracker::default();
        assert_eq!(tracker.update(&[A]), vec![(A, true)]);
        // The device repeats the same snapshot while the button is held.
        assert_eq!(tracker.update(&[A]), vec![]);
        assert_eq!(tracker.update(&[]), vec![(A, false)]);
        assert_eq!(tracker.update(&[]), vec![]);
    }

    #[test]
    fn tracker_given_button_swap_should_release_before_press() {
        let mut tracker = ButtonTracker::default();
        tracker.update(&[A]);
        assert_eq!(tracker.update(&[B]), vec![(A, false), (B, true)]);
    }
}
