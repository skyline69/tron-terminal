//! Window-system-agnostic mouse reporting (X10, SGR, and SGR-Pixels encodings).

use crate::input::Mods;

pub const WHEEL_UP: u8 = 64;
pub const WHEEL_DOWN: u8 = 65;
pub const WHEEL_LEFT: u8 = 66;
pub const WHEEL_RIGHT: u8 = 67;
/// Motion without a pressed button.
pub const NO_BUTTON: u8 = 3;

/// Window-system-agnostic mouse button identifier.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
    Other(u16),
}

pub fn button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::Back => Some(128),
        MouseButton::Forward => Some(129),
        MouseButton::Other(index) => extra_button_code(index),
    }
}

/// Maps extra/unknown mouse button indices (e.g. buttons 8..=11) to SGR codes 128..=131.
pub fn extra_button_code(index: u16) -> Option<u8> {
    match index {
        8..=11 => Some(128 + (index - 8) as u8),
        _ => None,
    }
}

/// Encodes a mouse event at a zero-based cell position.
pub fn encode(code: u8, pressed: bool, motion: bool, row: usize, col: usize, mods: Mods, sgr: bool) -> Option<Vec<u8>> {
    let mut value = u32::from(code);
    if mods.shift {
        value |= 4;
    }
    if mods.alt {
        value |= 8;
    }
    if mods.ctrl {
        value |= 16;
    }
    if motion {
        value |= 32;
    }
    if sgr {
        let suffix = if pressed { 'M' } else { 'm' };
        return Some(format!("\x1b[<{value};{};{}{suffix}", col + 1, row + 1).into_bytes());
    }
    if !pressed {
        value = (value & !3) | 3;
    }
    if code >= 128 || value + 32 > 255 {
        return None;
    }
    // Clamp legacy X10/normal coordinates to 255 (col/row <= 222), matching tmux.
    let x = (col + 33).min(255) as u8;
    let y = (row + 33).min(255) as u8;
    Some(vec![0x1b, b'[', b'M', (value + 32) as u8, x, y])
}

/// Encodes an SGR-Pixels report (mode 1016). `x` and `y` are zero-based pixels
/// from the top left of the cell grid; like xterm, the report is one-based.
pub fn encode_pixels(code: u8, pressed: bool, motion: bool, x: u32, y: u32, mods: Mods) -> Option<Vec<u8>> {
    encode(code, pressed, motion, y as usize, x as usize, mods, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_and_x10() {
        let none = Mods::default();
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(encode(0, true, false, 4, 9, none, true).as_deref(), Some(&b"\x1b[<0;10;5M"[..]));
        assert_eq!(encode(0, false, false, 4, 9, ctrl, true).as_deref(), Some(&b"\x1b[<16;10;5m"[..]));
        assert_eq!(encode(WHEEL_UP, true, false, 0, 0, none, false).as_deref(), Some(&b"\x1b[M`!!"[..]));
        assert_eq!(encode(WHEEL_LEFT, true, false, 0, 0, none, true).as_deref(), Some(&b"\x1b[<66;1;1M"[..]));
        assert_eq!(encode(WHEEL_RIGHT, true, false, 0, 0, none, true).as_deref(), Some(&b"\x1b[<67;1;1M"[..]));
        assert_eq!(encode(128, true, false, 0, 0, none, true).as_deref(), Some(&b"\x1b[<128;1;1M"[..]));
        assert!(encode(128, true, false, 0, 0, none, false).is_none());
        assert_eq!(encode(2, false, false, 0, 0, none, false).as_deref(), Some(&b"\x1b[M#!!"[..]));
        assert_eq!(encode(0, true, false, 0, 300, none, false).as_deref(), Some(&[0x1b, b'[', b'M', 32, 255, 33][..]));
        assert_eq!(encode_pixels(0, true, false, 0, 0, none).as_deref(), Some(&b"\x1b[<0;1;1M"[..]));
        assert_eq!(encode_pixels(NO_BUTTON, true, true, 1234, 567, none).as_deref(), Some(&b"\x1b[<35;1235;568M"[..]));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// Proves legacy X10 `mouse::encode` never overflows `u8` for ANY button code
    /// or coordinates and rejects codes `>= 128` that cannot fit X10 framing.
    #[kani::proof]
    fn legacy_mouse_encode_never_overflows() {
        let code: u8 = kani::any();
        let pressed: bool = kani::any();
        let motion: bool = kani::any();
        let row: usize = kani::any();
        let col: usize = kani::any();
        kani::assume(row <= 10_000 && col <= 10_000);
        let out = encode(code, pressed, motion, row, col, Mods::default(), false);
        if code >= 128 {
            assert!(out.is_none());
        } else if let Some(bytes) = out {
            assert_eq!(bytes.len(), 6);
            assert!(bytes[3] >= 32);
            assert!(bytes[4] >= 33);
            assert!(bytes[5] >= 33);
        }
    }
}
