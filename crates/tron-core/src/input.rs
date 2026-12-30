//! Window-system-agnostic keyboard input encoding: legacy xterm sequences,
//! `modifyOtherKeys`, and the kitty keyboard protocol.
//!
//! Kitty protocol: <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>

pub const DISAMBIGUATE: u8 = 1;
pub const REPORT_EVENT_TYPES: u8 = 2;
pub const REPORT_ALTERNATE_KEYS: u8 = 4;
pub const REPORT_ALL_KEYS: u8 = 8;
pub const REPORT_TEXT: u8 = 16;

/// Press or release state of a key event.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum KeyState {
    Pressed,
    Released,
}

/// Physical location of a key on the keyboard.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Default)]
pub enum KeyLocation {
    #[default]
    Standard,
    Left,
    Right,
    Numpad,
}

/// Named (non-character) logical keys recognized by terminal key encoding.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum NamedKey {
    Escape,
    Enter,
    Tab,
    Backspace,
    Insert,
    Delete,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    PageUp,
    PageDown,
    Home,
    End,
    Clear,
    CapsLock,
    ScrollLock,
    NumLock,
    PrintScreen,
    Pause,
    ContextMenu,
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
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    F25,
    F26,
    F27,
    F28,
    F29,
    F30,
    F31,
    F32,
    F33,
    F34,
    F35,
    Shift,
    Control,
    Alt,
    /// Logo key (Command / Super / Windows), matching winit's `NamedKey::Meta`.
    Meta,
    Hyper,
    AudioVolumeDown,
    AudioVolumeUp,
    AudioVolumeMute,
    MediaPlayPause,
    MediaStop,
    MediaTrackNext,
    MediaTrackPrevious,
    /// Any other named key (falls back to associated text, if any).
    Other,
}

/// Logical key produced by a keyboard event.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    Named(NamedKey),
    Character(String),
    Unidentified,
}

/// Physical key codes needed for numpad disambiguation and kitty base-layout reporting.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum KeyCode {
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
    NumpadDivide,
    NumpadMultiply,
    NumpadStar,
    NumpadSubtract,
    NumpadAdd,
    NumpadEnter,
    NumpadEqual,
    NumpadComma,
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
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    IntlBackslash,
    Semicolon,
    Quote,
    Backquote,
    Comma,
    Period,
    Slash,
    Space,
    /// Any other physical key code.
    Other,
}

/// Physical key identifier for a keyboard event.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug, Default)]
pub enum PhysicalKey {
    Code(KeyCode),
    #[default]
    Unidentified,
}

/// Window-system-agnostic keyboard event passed to [`encode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub physical_key: PhysicalKey,
    pub logical_key: Key,
    pub key_without_modifiers: Key,
    pub text: Option<String>,
    pub location: KeyLocation,
    pub state: KeyState,
    pub repeat: bool,
}

/// Whether Option, when it is not configured as Alt, composes a character with
/// `key` on macOS. Option only composes with character keys; non-composing
/// named keys (Backspace, Arrows, Enter, Tab, Escape, Delete, Home, End,
/// PageUp/Down, F-keys) act as Alt so tmux bindings like `M-Left` work by default.
pub fn option_composes(key: &Key) -> bool {
    matches!(key, Key::Character(_))
}

/// Modifier keys held during an input event, as the kitty protocol distinguishes them.
#[derive(Copy, Clone, Default, PartialEq, Eq, Debug)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    /// The logo key (Command / Super / Windows).
    pub super_key: bool,
    pub hyper: bool,
    pub meta: bool,
}

impl Mods {
    /// Kitty modifier bits: shift 1, alt 2, ctrl 4, super 8, hyper 16, meta 32.
    pub fn bits(self) -> u32 {
        u32::from(self.shift)
            | u32::from(self.alt) << 1
            | u32::from(self.ctrl) << 2
            | u32::from(self.super_key) << 3
            | u32::from(self.hyper) << 4
            | u32::from(self.meta) << 5
    }

    /// True if any non-shift command modifier is active.
    pub fn command(self) -> bool {
        self.ctrl || self.alt || self.super_key || self.hyper || self.meta
    }
}

/// Terminal modes that change how keys are encoded.
#[derive(Copy, Clone, Default, Debug)]
pub struct KeyModes {
    pub app_cursor: bool,
    /// DECKPAM: the numeric keypad sends SS3 sequences.
    pub app_keypad: bool,
    /// Application escape key mode (DECSET 7727 / tmux `appesc`): Escape sends `ESC O [`.
    pub app_escape: bool,
    /// Kitty progressive enhancement flags.
    pub kitty_flags: u8,
    /// xterm `modifyOtherKeys` level (`CSI > 4 ; level m`), 0 when off.
    pub modify_other_keys: u8,
}

/// Strips bracketed-paste delimiters (`CSI 200~` / `CSI 201~` in 7-bit and 8-bit
/// C1 forms) iteratively so nested sequences like `\x1b[20\x1b[201~1~` cannot
/// recombine into an end-of-paste breakout sequence.
pub fn sanitize_bracketed_paste(text: &str) -> String {
    const FORBIDDEN: &[&str] = &["\x1b[200~", "\x1b[201~", "\u{009b}200~", "\u{009b}201~"];
    let mut out = text.to_owned();
    loop {
        let before = out.len();
        for seq in FORBIDDEN {
            if out.contains(seq) {
                out = out.replace(seq, "");
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// Bytes to send to the pty for a key event, if any.
pub fn encode(event: &KeyEvent, mods: Mods, modes: KeyModes) -> Option<Vec<u8>> {
    if modes.kitty_flags == 0 {
        if event.state != KeyState::Pressed {
            return None;
        }
        if modes.modify_other_keys > 0
            && let Some(bytes) = modify_other_keys(event, mods, modes.modify_other_keys)
        {
            return Some(bytes);
        }
        return legacy(event, mods, modes);
    }
    kitty(event, mods, modes)
}

/// How a functional key is written in CSI form.
#[derive(Copy, Clone)]
struct Functional {
    number: u32,
    terminator: u8,
}

fn functional(key: NamedKey, location: KeyLocation) -> Option<Functional> {
    let right = location == KeyLocation::Right;
    let (number, terminator) = match key {
        NamedKey::Escape => (27, b'u'),
        NamedKey::Enter => (13, b'u'),
        NamedKey::Tab => (9, b'u'),
        NamedKey::Backspace => (127, b'u'),
        NamedKey::Insert => (2, b'~'),
        NamedKey::Delete => (3, b'~'),
        NamedKey::ArrowLeft => (1, b'D'),
        NamedKey::ArrowRight => (1, b'C'),
        NamedKey::ArrowUp => (1, b'A'),
        NamedKey::ArrowDown => (1, b'B'),
        NamedKey::PageUp => (5, b'~'),
        NamedKey::PageDown => (6, b'~'),
        NamedKey::Home => (1, b'H'),
        NamedKey::End => (1, b'F'),
        NamedKey::CapsLock => (57358, b'u'),
        NamedKey::ScrollLock => (57359, b'u'),
        NamedKey::NumLock => (57360, b'u'),
        NamedKey::PrintScreen => (57361, b'u'),
        NamedKey::Pause => (57362, b'u'),
        NamedKey::ContextMenu => (57363, b'u'),
        NamedKey::F1 => (1, b'P'),
        NamedKey::F2 => (1, b'Q'),
        NamedKey::F3 => (13, b'~'),
        NamedKey::F4 => (1, b'S'),
        NamedKey::F5 => (15, b'~'),
        NamedKey::F6 => (17, b'~'),
        NamedKey::F7 => (18, b'~'),
        NamedKey::F8 => (19, b'~'),
        NamedKey::F9 => (20, b'~'),
        NamedKey::F10 => (21, b'~'),
        NamedKey::F11 => (23, b'~'),
        NamedKey::F12 => (24, b'~'),
        NamedKey::F13 => (57376, b'u'),
        NamedKey::F14 => (57377, b'u'),
        NamedKey::F15 => (57378, b'u'),
        NamedKey::F16 => (57379, b'u'),
        NamedKey::F17 => (57380, b'u'),
        NamedKey::F18 => (57381, b'u'),
        NamedKey::F19 => (57382, b'u'),
        NamedKey::F20 => (57383, b'u'),
        NamedKey::F21 => (57384, b'u'),
        NamedKey::F22 => (57385, b'u'),
        NamedKey::F23 => (57386, b'u'),
        NamedKey::F24 => (57387, b'u'),
        NamedKey::F25 => (57388, b'u'),
        NamedKey::F26 => (57389, b'u'),
        NamedKey::F27 => (57390, b'u'),
        NamedKey::F28 => (57391, b'u'),
        NamedKey::F29 => (57392, b'u'),
        NamedKey::F30 => (57393, b'u'),
        NamedKey::F31 => (57394, b'u'),
        NamedKey::F32 => (57395, b'u'),
        NamedKey::F33 => (57396, b'u'),
        NamedKey::F34 => (57397, b'u'),
        NamedKey::F35 => (57398, b'u'),
        NamedKey::Shift => (if right { 57447 } else { 57441 }, b'u'),
        NamedKey::Control => (if right { 57448 } else { 57442 }, b'u'),
        NamedKey::Alt => (if right { 57449 } else { 57443 }, b'u'),
        NamedKey::Meta => (if right { 57450 } else { 57444 }, b'u'),
        NamedKey::Hyper => (if right { 57451 } else { 57445 }, b'u'),
        NamedKey::AudioVolumeDown => (57438, b'u'),
        NamedKey::AudioVolumeUp => (57439, b'u'),
        NamedKey::AudioVolumeMute => (57440, b'u'),
        NamedKey::MediaPlayPause => (57430, b'u'),
        NamedKey::MediaStop => (57432, b'u'),
        NamedKey::MediaTrackNext => (57435, b'u'),
        NamedKey::MediaTrackPrevious => (57436, b'u'),
        NamedKey::Clear | NamedKey::Other => return None,
    };
    Some(Functional { number, terminator })
}

fn is_modifier_key(key: NamedKey) -> bool {
    matches!(key, NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Meta | NamedKey::Hyper)
}

/// A key on the numeric keypad, as the kitty protocol numbers it.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
struct Keypad {
    number: u32,
    /// The key types text (digits and operators), as opposed to navigation keys.
    text: bool,
}

/// Kitty KP_* code of a numpad key event.
fn keypad(event: &KeyEvent) -> Option<Keypad> {
    if event.location != KeyLocation::Numpad {
        return None;
    }
    let navigation = match &event.logical_key {
        Key::Named(NamedKey::Enter) => Some(57414),
        Key::Named(NamedKey::ArrowLeft) => Some(57417),
        Key::Named(NamedKey::ArrowRight) => Some(57418),
        Key::Named(NamedKey::ArrowUp) => Some(57419),
        Key::Named(NamedKey::ArrowDown) => Some(57420),
        Key::Named(NamedKey::PageUp) => Some(57421),
        Key::Named(NamedKey::PageDown) => Some(57422),
        Key::Named(NamedKey::Home) => Some(57423),
        Key::Named(NamedKey::End) => Some(57424),
        Key::Named(NamedKey::Insert) => Some(57425),
        Key::Named(NamedKey::Delete) => Some(57426),
        Key::Named(NamedKey::Clear) => Some(57427),
        _ => None,
    };
    if let Some(number) = navigation {
        return Some(Keypad { number, text: false });
    }
    let PhysicalKey::Code(code) = event.physical_key else { return None };
    let number = match code {
        KeyCode::Numpad0 => 57399,
        KeyCode::Numpad1 => 57400,
        KeyCode::Numpad2 => 57401,
        KeyCode::Numpad3 => 57402,
        KeyCode::Numpad4 => 57403,
        KeyCode::Numpad5 => 57404,
        KeyCode::Numpad6 => 57405,
        KeyCode::Numpad7 => 57406,
        KeyCode::Numpad8 => 57407,
        KeyCode::Numpad9 => 57408,
        KeyCode::NumpadDecimal => 57409,
        KeyCode::NumpadDivide => 57410,
        KeyCode::NumpadMultiply | KeyCode::NumpadStar => 57411,
        KeyCode::NumpadSubtract => 57412,
        KeyCode::NumpadAdd => 57413,
        KeyCode::NumpadEnter => 57414,
        KeyCode::NumpadEqual => 57415,
        KeyCode::NumpadComma => 57416,
        _ => return None,
    };
    // Numpad 5 without Num Lock types nothing: it is KP_BEGIN.
    let text = matches!(event.logical_key, Key::Character(_));
    Some(Keypad { number: if text || code != KeyCode::Numpad5 { number } else { 57427 }, text })
}

/// The character of a physical key in the US PC-101 layout, for the kitty base layout key.
fn base_layout_key(key: PhysicalKey) -> Option<char> {
    let PhysicalKey::Code(code) = key else { return None };
    Some(match code {
        KeyCode::KeyA => 'a',
        KeyCode::KeyB => 'b',
        KeyCode::KeyC => 'c',
        KeyCode::KeyD => 'd',
        KeyCode::KeyE => 'e',
        KeyCode::KeyF => 'f',
        KeyCode::KeyG => 'g',
        KeyCode::KeyH => 'h',
        KeyCode::KeyI => 'i',
        KeyCode::KeyJ => 'j',
        KeyCode::KeyK => 'k',
        KeyCode::KeyL => 'l',
        KeyCode::KeyM => 'm',
        KeyCode::KeyN => 'n',
        KeyCode::KeyO => 'o',
        KeyCode::KeyP => 'p',
        KeyCode::KeyQ => 'q',
        KeyCode::KeyR => 'r',
        KeyCode::KeyS => 's',
        KeyCode::KeyT => 't',
        KeyCode::KeyU => 'u',
        KeyCode::KeyV => 'v',
        KeyCode::KeyW => 'w',
        KeyCode::KeyX => 'x',
        KeyCode::KeyY => 'y',
        KeyCode::KeyZ => 'z',
        KeyCode::Digit0 => '0',
        KeyCode::Digit1 => '1',
        KeyCode::Digit2 => '2',
        KeyCode::Digit3 => '3',
        KeyCode::Digit4 => '4',
        KeyCode::Digit5 => '5',
        KeyCode::Digit6 => '6',
        KeyCode::Digit7 => '7',
        KeyCode::Digit8 => '8',
        KeyCode::Digit9 => '9',
        KeyCode::Minus => '-',
        KeyCode::Equal => '=',
        KeyCode::BracketLeft => '[',
        KeyCode::BracketRight => ']',
        KeyCode::Backslash | KeyCode::IntlBackslash => '\\',
        KeyCode::Semicolon => ';',
        KeyCode::Quote => '\'',
        KeyCode::Backquote => '`',
        KeyCode::Comma => ',',
        KeyCode::Period => '.',
        KeyCode::Slash => '/',
        KeyCode::Space => ' ',
        _ => return None,
    })
}

fn kitty(event: &KeyEvent, mods: Mods, modes: KeyModes) -> Option<Vec<u8>> {
    let flags = modes.kitty_flags;
    let released = event.state == KeyState::Released;
    let event_type = if released {
        3
    } else if event.repeat {
        2
    } else {
        1
    };
    if released && flags & REPORT_EVENT_TYPES == 0 {
        return None;
    }
    if flags & (DISAMBIGUATE | REPORT_ALL_KEYS) == 0 && !released && !event.repeat {
        // Only event types or alternate keys were requested: presses stay legacy.
        return legacy(event, mods, modes);
    }
    let all_keys = flags & REPORT_ALL_KEYS != 0;
    let bits = mods.bits();
    let reported_type = if flags & REPORT_EVENT_TYPES != 0 { event_type } else { 1 };
    let associated_text = || {
        (all_keys && flags & REPORT_TEXT != 0 && !released)
            .then_some(event.text.as_deref())
            .flatten()
            .filter(|t| t.chars().all(|c| !c.is_control()))
            .map(|t| t.chars().map(|c| (c as u32).to_string()).collect::<Vec<_>>().join(":"))
    };

    // Keypad keys have their own numbers. Keys that type text stay text unless
    // every key is reported or a command modifier is held.
    if let Some(key) = keypad(event) {
        if key.text && !all_keys {
            if released {
                return None;
            }
            if !mods.command() {
                return event.text.as_ref().map(|t| t.as_bytes().to_vec());
            }
        }
        let text = if key.text { associated_text() } else { None };
        return Some(csi(key.number, None, None, bits, reported_type, text, b'u'));
    }

    match &event.logical_key {
        Key::Named(named) => {
            let named = *named;
            if is_modifier_key(named) && !all_keys {
                return None;
            }
            let Some(key) = functional(named, event.location) else {
                // Unmapped named keys that type text (such as Space) behave like text keys.
                return event.text.as_ref().filter(|_| !released).map(|t| t.as_bytes().to_vec());
            };
            let legacy_text = matches!(named, NamedKey::Enter | NamedKey::Tab | NamedKey::Backspace);
            if legacy_text && !all_keys && bits == 0 {
                return (!released).then(|| legacy(event, mods, modes)).flatten();
            }
            if !released && !all_keys && bits == 0 && key.terminator != b'u' && reported_type == 1 {
                return legacy(event, mods, modes);
            }
            if released && legacy_text && !all_keys {
                return None;
            }
            Some(csi(key.number, None, None, bits, reported_type, None, key.terminator))
        }
        Key::Character(text) => {
            let base = match &event.key_without_modifiers {
                Key::Character(base) => base.chars().next(),
                _ => text.chars().next(),
            }?;
            let code = base.to_lowercase().next().unwrap_or(base) as u32;
            if !all_keys {
                if released {
                    return None;
                }
                if !mods.command() {
                    return event.text.as_ref().map(|t| t.as_bytes().to_vec());
                }
            }
            let alternates = flags & REPORT_ALTERNATE_KEYS != 0;
            let shifted = (alternates && mods.shift)
                .then(|| text.chars().next())
                .flatten()
                .map(|c| c as u32)
                .filter(|&c| c != code);
            let base_layout =
                base_layout_key(event.physical_key).map(|c| c as u32).filter(|&c| alternates && c != code);
            Some(csi(code, shifted, base_layout, bits, reported_type, associated_text(), b'u'))
        }
        Key::Unidentified => event.text.as_ref().filter(|_| !released).map(|t| t.as_bytes().to_vec()),
    }
}

fn csi(
    number: u32,
    shifted: Option<u32>,
    base_layout: Option<u32>,
    bits: u32,
    event_type: u32,
    text: Option<String>,
    terminator: u8,
) -> Vec<u8> {
    let mut out = format!("\x1b[{number}");
    if number == 1 && terminator != b'u' && bits == 0 && event_type == 1 && text.is_none() {
        // `CSI A` rather than `CSI 1A`.
        out.truncate(2);
    }
    if shifted.is_some() || base_layout.is_some() {
        out.push(':');
        if let Some(shifted) = shifted {
            out.push_str(&shifted.to_string());
        }
    }
    if let Some(base) = base_layout {
        out.push_str(&format!(":{base}"));
    }
    if bits != 0 || event_type != 1 || text.is_some() {
        out.push_str(&format!(";{}", bits + 1));
        if event_type != 1 {
            out.push_str(&format!(":{event_type}"));
        }
    }
    if let Some(text) = text {
        out.push(';');
        out.push_str(&text);
    }
    out.push(terminator as char);
    out.into_bytes()
}

/// SS3 sequence of a numpad key in application keypad mode (xterm).
fn app_keypad_key(event: &KeyEvent) -> Option<Vec<u8>> {
    if event.location != KeyLocation::Numpad || !matches!(event.logical_key, Key::Character(_)) {
        return None;
    }
    let PhysicalKey::Code(code) = event.physical_key else { return None };
    let final_byte = match code {
        KeyCode::Numpad0 => b'p',
        KeyCode::Numpad1 => b'q',
        KeyCode::Numpad2 => b'r',
        KeyCode::Numpad3 => b's',
        KeyCode::Numpad4 => b't',
        KeyCode::Numpad5 => b'u',
        KeyCode::Numpad6 => b'v',
        KeyCode::Numpad7 => b'w',
        KeyCode::Numpad8 => b'x',
        KeyCode::Numpad9 => b'y',
        KeyCode::NumpadMultiply | KeyCode::NumpadStar => b'j',
        KeyCode::NumpadAdd => b'k',
        KeyCode::NumpadComma => b'l',
        KeyCode::NumpadSubtract => b'm',
        KeyCode::NumpadDecimal => b'n',
        KeyCode::NumpadDivide => b'o',
        KeyCode::NumpadEqual => b'X',
        _ => return None,
    };
    Some(vec![0x1b, b'O', final_byte])
}

/// xterm `modifyOtherKeys` encoding (`CSI 27 ; modifier ; code ~`).
fn modify_other_keys(event: &KeyEvent, mods: Mods, level: u8) -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    if mods.super_key {
        return None;
    }
    let (ctrl, alt, shift) = (mods.ctrl, mods.alt, mods.shift);
    let meta = mods.meta || (!cfg!(target_os = "macos") && mods.super_key);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl) + 8 * u8::from(meta);
    if modifier == 1 {
        return None;
    }
    match &event.logical_key {
        Key::Named(named) => {
            let (code, level1) = match named {
                NamedKey::Enter => (13u32, ctrl || shift),
                NamedKey::Tab => {
                    // Keep Shift+Tab as CSI Z (kcbt), matching xterm and TUIs.
                    if modifier == 2 {
                        return None;
                    }
                    (9, ctrl || (alt && shift))
                }
                NamedKey::Backspace => (127, ctrl || shift),
                NamedKey::Escape => (27, ctrl || shift),
                _ => return None,
            };
            (level >= 2 || level1).then(|| format!("\x1b[27;{modifier};{code}~").into_bytes())
        }
        Key::Character(text) => {
            // Prefer key_without_modifiers under Ctrl/Alt/Meta so platform-composed
            // characters do not replace the base key codepoint.
            let source = if ctrl || alt || meta {
                match &event.key_without_modifiers {
                    Key::Character(base) => base.as_str(),
                    _ => text.as_str(),
                }
            } else {
                text.as_str()
            };
            let mut chars = source.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            // Shift+Space is preserved by tmux (`tty-keys.c:1089`); other Shift-only
            // characters stay plain text so uppercase typing works normally.
            if !ctrl && !alt && !meta {
                if c == ' ' && shift {
                    return Some(format!("\x1b[27;{modifier};32~").into_bytes());
                }
                return None;
            }
            let code = if shift && c.is_ascii_lowercase() { c.to_ascii_uppercase() as u32 } else { c as u32 };
            if level >= 2 || meta || (ctrl && (shift || control_byte(c).is_none())) {
                return Some(format!("\x1b[27;{modifier};{code}~").into_bytes());
            }
            None
        }
        Key::Unidentified => None,
    }
}

/// xterm style encoding.
fn legacy(event: &KeyEvent, mods: Mods, modes: KeyModes) -> Option<Vec<u8>> {
    // Command combinations are shortcuts on macOS. Unbound ones type nothing
    // rather than the plain key.
    #[cfg(target_os = "macos")]
    if mods.super_key {
        return None;
    }
    let (ctrl, alt, shift) = (mods.ctrl, mods.alt, mods.shift);
    let meta = mods.meta || (!cfg!(target_os = "macos") && mods.super_key);
    let app_cursor = modes.app_cursor;
    if modes.app_keypad
        && !mods.command()
        && !shift
        && let Some(bytes) = app_keypad_key(event)
    {
        return Some(bytes);
    }
    if modes.app_keypad
        && !mods.command()
        && !shift
        && event.location == KeyLocation::Numpad
        && event.logical_key == Key::Named(NamedKey::Enter)
    {
        return Some(b"\x1bOM".to_vec());
    }
    // xterm modifier parameter: 1 + shift + 2*alt + 4*ctrl + 8*meta.
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl) + 8 * u8::from(meta);

    match &event.logical_key {
        Key::Named(named) => {
            let bytes = match named {
                NamedKey::Enter => with_alt(alt, b"\r"),
                NamedKey::Backspace => with_alt(alt, if ctrl { b"\x08" } else { b"\x7f" }),
                NamedKey::Tab if shift => {
                    if ctrl {
                        format!("\x1b[1;{}Z", if alt { 7 } else { 5 }).into_bytes()
                    } else {
                        with_alt(alt, b"\x1b[Z")
                    }
                }
                NamedKey::Tab => with_alt(alt, b"\t"),
                NamedKey::Escape if modes.app_escape && modifier == 1 => b"\x1bO[".to_vec(),
                NamedKey::Escape => with_alt(alt, b"\x1b"),
                NamedKey::Clear => cursor_key(b'E', modifier, true),
                NamedKey::ArrowUp => cursor_key(b'A', modifier, app_cursor),
                NamedKey::ArrowDown => cursor_key(b'B', modifier, app_cursor),
                NamedKey::ArrowRight => cursor_key(b'C', modifier, app_cursor),
                NamedKey::ArrowLeft => cursor_key(b'D', modifier, app_cursor),
                NamedKey::Home => cursor_key(b'H', modifier, app_cursor),
                NamedKey::End => cursor_key(b'F', modifier, app_cursor),
                NamedKey::Insert => tilde(2, modifier),
                NamedKey::Delete => tilde(3, modifier),
                NamedKey::PageUp => tilde(5, modifier),
                NamedKey::PageDown => tilde(6, modifier),
                NamedKey::F1 => ss3(b'P', modifier),
                NamedKey::F2 => ss3(b'Q', modifier),
                NamedKey::F3 => ss3(b'R', modifier),
                NamedKey::F4 => ss3(b'S', modifier),
                NamedKey::F5 => tilde(15, modifier),
                NamedKey::F6 => tilde(17, modifier),
                NamedKey::F7 => tilde(18, modifier),
                NamedKey::F8 => tilde(19, modifier),
                NamedKey::F9 => tilde(20, modifier),
                NamedKey::F10 => tilde(21, modifier),
                NamedKey::F11 => tilde(23, modifier),
                NamedKey::F12 => tilde(24, modifier),
                // Physical F13..F35 mapped to xterm's standard kf13..kf35 sequences.
                NamedKey::F13 => ss3(b'P', combine_shift(modifier)),
                NamedKey::F14 => ss3(b'Q', combine_shift(modifier)),
                NamedKey::F15 => ss3(b'R', combine_shift(modifier)),
                NamedKey::F16 => ss3(b'S', combine_shift(modifier)),
                NamedKey::F17 => tilde(15, combine_shift(modifier)),
                NamedKey::F18 => tilde(17, combine_shift(modifier)),
                NamedKey::F19 => tilde(18, combine_shift(modifier)),
                NamedKey::F20 => tilde(19, combine_shift(modifier)),
                NamedKey::F21 => tilde(20, combine_shift(modifier)),
                NamedKey::F22 => tilde(21, combine_shift(modifier)),
                NamedKey::F23 => tilde(23, combine_shift(modifier)),
                NamedKey::F24 => tilde(24, combine_shift(modifier)),
                NamedKey::F25 => ss3(b'P', combine_ctrl(modifier)),
                NamedKey::F26 => ss3(b'Q', combine_ctrl(modifier)),
                NamedKey::F27 => ss3(b'R', combine_ctrl(modifier)),
                NamedKey::F28 => ss3(b'S', combine_ctrl(modifier)),
                NamedKey::F29 => tilde(15, combine_ctrl(modifier)),
                NamedKey::F30 => tilde(17, combine_ctrl(modifier)),
                NamedKey::F31 => tilde(18, combine_ctrl(modifier)),
                NamedKey::F32 => tilde(19, combine_ctrl(modifier)),
                NamedKey::F33 => tilde(20, combine_ctrl(modifier)),
                NamedKey::F34 => tilde(21, combine_ctrl(modifier)),
                NamedKey::F35 => tilde(23, combine_ctrl(modifier)),
                _ => return event.text.as_ref().map(|t| with_alt(alt, t.as_bytes())),
            };
            Some(bytes)
        }
        Key::Character(text) => {
            if ctrl {
                let mut chars = text.chars();
                if let (Some(c), None) = (chars.next(), chars.next())
                    && let Some(byte) = control_byte(c)
                {
                    return Some(with_alt(alt, &[byte]));
                }
            }
            let text = event.text.as_deref().unwrap_or(text);
            Some(with_alt(alt, text.as_bytes()))
        }
        Key::Unidentified => event.text.as_ref().map(|t| t.as_bytes().to_vec()),
    }
}

fn combine_shift(modifier: u8) -> u8 {
    ((modifier - 1) | 1) + 1
}

fn combine_ctrl(modifier: u8) -> u8 {
    ((modifier - 1) | 4) + 1
}

fn with_alt(alt: bool, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1);
    if alt {
        out.push(0x1b);
    }
    out.extend_from_slice(bytes);
    out
}

fn cursor_key(key: u8, modifier: u8, app_cursor: bool) -> Vec<u8> {
    if modifier > 1 {
        format!("\x1b[1;{modifier}{}", key as char).into_bytes()
    } else if app_cursor {
        vec![0x1b, b'O', key]
    } else {
        vec![0x1b, b'[', key]
    }
}

fn ss3(key: u8, modifier: u8) -> Vec<u8> {
    if modifier > 1 { format!("\x1b[1;{modifier}{}", key as char).into_bytes() } else { vec![0x1b, b'O', key] }
}

fn tilde(number: u8, modifier: u8) -> Vec<u8> {
    if modifier > 1 {
        format!("\x1b[{number};{modifier}~").into_bytes()
    } else {
        format!("\x1b[{number}~").into_bytes()
    }
}

fn control_byte(c: char) -> Option<u8> {
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        '@' | ' ' | '2' | '`' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '7' | '-' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_backspace_acts_as_alt() {
        assert!(!option_composes(&Key::Named(NamedKey::Backspace)));
        assert!(!option_composes(&Key::Named(NamedKey::ArrowLeft)));
        assert!(!option_composes(&Key::Named(NamedKey::Enter)));
        assert!(option_composes(&Key::Character("e".into())));
        // With Alt kept, shells, readline and tmux see a delete-word key.
        let backspace = key(Key::Named(NamedKey::Backspace), KeyCode::Other, KeyLocation::Standard, None);
        let alt = Mods { alt: true, ..Mods::default() };
        assert_eq!(encode(&backspace, alt, KeyModes::default()).as_deref(), Some(&b"\x1b\x7f"[..]));
        assert_eq!(encode(&backspace, alt, kitty_modes(DISAMBIGUATE)).as_deref(), Some(&b"\x1b[127;3u"[..]));
    }

    #[test]
    fn tmux_extended_and_special_keys() {
        let shift = Mods { shift: true, ..Mods::default() };
        let alt_shift = Mods { alt: true, shift: true, ..Mods::default() };
        let ctrl_shift = Mods { ctrl: true, shift: true, ..Mods::default() };
        let mok1 = KeyModes { modify_other_keys: 1, ..KeyModes::default() };
        let mok2 = KeyModes { modify_other_keys: 2, ..KeyModes::default() };
        let space = key(Key::Character(" ".into()), KeyCode::Space, KeyLocation::Standard, Some(" "));
        let tab = key(Key::Named(NamedKey::Tab), KeyCode::Other, KeyLocation::Standard, Some("\t"));
        let esc = key(Key::Named(NamedKey::Escape), KeyCode::Other, KeyLocation::Standard, None);
        let f13 = key(Key::Named(NamedKey::F13), KeyCode::Other, KeyLocation::Standard, None);
        let clear = key(Key::Named(NamedKey::Clear), KeyCode::Numpad5, KeyLocation::Numpad, None);

        // Shift+Space encoded in modifyOtherKeys 1 and 2 (tmux S-Space).
        assert_eq!(encode(&space, shift, mok1).as_deref(), Some(&b"\x1b[27;2;32~"[..]));
        assert_eq!(encode(&space, shift, mok2).as_deref(), Some(&b"\x1b[27;2;32~"[..]));
        // Alt+Shift+Tab and Ctrl+Shift+Tab preserve modifiers.
        assert_eq!(encode(&tab, alt_shift, mok1).as_deref(), Some(&b"\x1b[27;4;9~"[..]));
        assert_eq!(encode(&tab, alt_shift, KeyModes::default()).as_deref(), Some(&b"\x1b\x1b[Z"[..]));
        assert_eq!(encode(&tab, ctrl_shift, KeyModes::default()).as_deref(), Some(&b"\x1b[1;5Z"[..]));
        // appesc (DECSET 7727).
        let appesc = KeyModes { app_escape: true, ..KeyModes::default() };
        assert_eq!(encode(&esc, Mods::default(), appesc).as_deref(), Some(&b"\x1bO["[..]));
        // Physical F13 and Numpad Clear (kb2) and Ctrl+- (0x1f).
        assert_eq!(encode(&f13, Mods::default(), KeyModes::default()).as_deref(), Some(&b"\x1b[1;2P"[..]));
        assert_eq!(encode(&f13, Mods::default(), kitty_modes(DISAMBIGUATE)).as_deref(), Some(&b"\x1b[57376u"[..]));
        assert_eq!(encode(&clear, Mods::default(), KeyModes::default()).as_deref(), Some(&b"\x1bOE"[..]));
        assert_eq!(control_byte('-'), Some(0x1f));
        assert_eq!(control_byte('`'), Some(0x00));
    }

    #[test]
    fn control_bytes() {
        assert_eq!(control_byte('c'), Some(3));
        assert_eq!(control_byte('C'), Some(3));
        assert_eq!(control_byte('['), Some(0x1b));
        assert_eq!(control_byte('1'), None);
    }

    #[test]
    fn modified_keys() {
        assert_eq!(cursor_key(b'A', 1, false), b"\x1b[A");
        assert_eq!(cursor_key(b'A', 1, true), b"\x1bOA");
        assert_eq!(cursor_key(b'C', 5, true), b"\x1b[1;5C");
        assert_eq!(tilde(5, 3), b"\x1b[5;3~");
    }

    #[test]
    fn kitty_csi_forms() {
        assert_eq!(csi(97, None, None, 4, 1, None, b'u'), b"\x1b[97;5u");
        assert_eq!(csi(27, None, None, 0, 1, None, b'u'), b"\x1b[27u");
        assert_eq!(csi(1, None, None, 0, 1, None, b'A'), b"\x1b[A");
        assert_eq!(csi(1, None, None, 1, 3, None, b'A'), b"\x1b[1;2:3A");
        assert_eq!(csi(97, Some(65), None, 1, 1, Some("65".into()), b'u'), b"\x1b[97:65;2;65u");
        assert_eq!(csi(13, None, None, 0, 2, None, b'~'), b"\x1b[13;1:2~");
    }

    #[test]
    fn base_layout_key_forms() {
        // ctrl+С on a Cyrillic layout: code 1089, base layout c.
        assert_eq!(csi(1089, None, Some(99), 4, 1, None, b'u'), b"\x1b[1089::99;5u");
        assert_eq!(csi(1089, Some(1057), Some(99), 5, 1, None, b'u'), b"\x1b[1089:1057:99;6u");
        assert_eq!(base_layout_key(PhysicalKey::Code(KeyCode::KeyC)), Some('c'));
        assert_eq!(base_layout_key(PhysicalKey::Code(KeyCode::Slash)), Some('/'));
        assert_eq!(base_layout_key(PhysicalKey::Code(KeyCode::Other)), None);
    }

    fn key(logical: Key, physical: KeyCode, location: KeyLocation, text: Option<&str>) -> KeyEvent {
        KeyEvent {
            physical_key: PhysicalKey::Code(physical),
            logical_key: logical.clone(),
            text: text.map(Into::into),
            location,
            state: KeyState::Pressed,
            repeat: false,
            key_without_modifiers: logical,
        }
    }

    fn kitty_modes(flags: u8) -> KeyModes {
        KeyModes { kitty_flags: flags, ..KeyModes::default() }
    }

    #[test]
    fn keypad_keys_under_kitty_flags() {
        let one = key(Key::Character("1".into()), KeyCode::Numpad1, KeyLocation::Numpad, Some("1"));
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(encode(&one, Mods::default(), kitty_modes(DISAMBIGUATE)).as_deref(), Some(&b"1"[..]));
        assert_eq!(encode(&one, ctrl, kitty_modes(DISAMBIGUATE)).as_deref(), Some(&b"\x1b[57400;5u"[..]));
        assert_eq!(encode(&one, Mods::default(), kitty_modes(REPORT_ALL_KEYS)).as_deref(), Some(&b"\x1b[57400u"[..]));
        let left = key(Key::Named(NamedKey::ArrowLeft), KeyCode::Numpad4, KeyLocation::Numpad, None);
        assert_eq!(encode(&left, Mods::default(), kitty_modes(DISAMBIGUATE)).as_deref(), Some(&b"\x1b[57417u"[..]));
        let enter = key(Key::Named(NamedKey::Enter), KeyCode::NumpadEnter, KeyLocation::Numpad, Some("\r"));
        assert_eq!(encode(&enter, Mods::default(), kitty_modes(DISAMBIGUATE)).as_deref(), Some(&b"\x1b[57414u"[..]));
    }

    #[test]
    fn application_keypad_sends_ss3() {
        let modes = KeyModes { app_keypad: true, ..KeyModes::default() };
        let one = key(Key::Character("1".into()), KeyCode::Numpad1, KeyLocation::Numpad, Some("1"));
        assert_eq!(encode(&one, Mods::default(), modes).as_deref(), Some(&b"\x1bOq"[..]));
        let enter = key(Key::Named(NamedKey::Enter), KeyCode::NumpadEnter, KeyLocation::Numpad, Some("\r"));
        assert_eq!(encode(&enter, Mods::default(), modes).as_deref(), Some(&b"\x1bOM"[..]));
        assert_eq!(encode(&one, Mods::default(), KeyModes::default()).as_deref(), Some(&b"1"[..]));
    }

    #[test]
    fn alternate_keys_include_base_layout() {
        let cyrillic = key(Key::Character("с".into()), KeyCode::KeyC, KeyLocation::Standard, Some("с"));
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let bytes = encode(&cyrillic, ctrl, kitty_modes(DISAMBIGUATE | REPORT_ALTERNATE_KEYS));
        assert_eq!(bytes.as_deref(), Some(&b"\x1b[1089::99;5u"[..]));
        let latin = key(Key::Character("c".into()), KeyCode::KeyC, KeyLocation::Standard, Some("c"));
        assert_eq!(
            encode(&latin, ctrl, kitty_modes(DISAMBIGUATE | REPORT_ALTERNATE_KEYS)).as_deref(),
            Some(&b"\x1b[99;5u"[..])
        );
    }

    #[test]
    fn modifier_bits_keep_hyper_and_meta_apart() {
        let mods = Mods { ctrl: true, super_key: true, hyper: true, meta: true, ..Mods::default() };
        assert_eq!(mods.bits(), 4 | 8 | 16 | 32);
        assert!(Mods { hyper: true, ..Mods::default() }.command());
        assert_eq!(Mods::default().bits(), 0);
    }

    #[test]
    fn modify_other_keys_encodes_modified_keys_by_level() {
        let mok = |level| KeyModes { modify_other_keys: level, ..KeyModes::default() };
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let alt = Mods { alt: true, ..Mods::default() };
        let shift = Mods { shift: true, ..Mods::default() };
        let ctrl_shift = Mods { ctrl: true, shift: true, ..Mods::default() };
        let enter = key(Key::Named(NamedKey::Enter), KeyCode::Other, KeyLocation::Standard, Some("\r"));
        let tab = key(Key::Named(NamedKey::Tab), KeyCode::Other, KeyLocation::Standard, Some("\t"));
        let bs = key(Key::Named(NamedKey::Backspace), KeyCode::Other, KeyLocation::Standard, None);
        let a = key(Key::Character("a".into()), KeyCode::KeyA, KeyLocation::Standard, Some("a"));
        let upper_a = key(Key::Character("A".into()), KeyCode::KeyA, KeyLocation::Standard, Some("A"));
        let semi = key(Key::Character(";".into()), KeyCode::Semicolon, KeyLocation::Standard, Some(";"));
        let space = key(Key::Character(" ".into()), KeyCode::Space, KeyLocation::Standard, Some(" "));
        let i = key(Key::Character("i".into()), KeyCode::KeyI, KeyLocation::Standard, Some("i"));

        // Level 1: ambiguous keys only; standard C0 and Shift+Tab keep legacy forms.
        assert_eq!(encode(&enter, ctrl, mok(1)).as_deref(), Some(&b"\x1b[27;5;13~"[..]));
        assert_eq!(encode(&enter, shift, mok(1)).as_deref(), Some(&b"\x1b[27;2;13~"[..]));
        assert_eq!(encode(&enter, alt, mok(1)).as_deref(), Some(&b"\x1b\r"[..]));
        assert_eq!(encode(&tab, shift, mok(1)).as_deref(), Some(&b"\x1b[Z"[..]));
        assert_eq!(encode(&tab, ctrl, mok(1)).as_deref(), Some(&b"\x1b[27;5;9~"[..]));
        assert_eq!(encode(&a, ctrl, mok(1)).as_deref(), Some(&b"\x01"[..]));
        assert_eq!(encode(&a, ctrl_shift, mok(1)).as_deref(), Some(&b"\x1b[27;6;65~"[..]));
        assert_eq!(encode(&semi, ctrl, mok(1)).as_deref(), Some(&b"\x1b[27;5;59~"[..]));
        assert_eq!(encode(&upper_a, shift, mok(1)).as_deref(), Some(&b"A"[..]));

        // Level 2: encodes Ctrl/Alt combinations, preserves Shift+Tab and Shift+char.
        assert_eq!(encode(&enter, alt, mok(2)).as_deref(), Some(&b"\x1b[27;3;13~"[..]));
        assert_eq!(encode(&tab, shift, mok(2)).as_deref(), Some(&b"\x1b[Z"[..]));
        assert_eq!(encode(&tab, ctrl_shift, mok(2)).as_deref(), Some(&b"\x1b[27;6;9~"[..]));
        assert_eq!(encode(&bs, alt, mok(2)).as_deref(), Some(&b"\x1b[27;3;127~"[..]));
        assert_eq!(encode(&a, alt, mok(2)).as_deref(), Some(&b"\x1b[27;3;97~"[..]));
        assert_eq!(encode(&space, ctrl, mok(2)).as_deref(), Some(&b"\x1b[27;5;32~"[..]));
        assert_eq!(encode(&i, ctrl, mok(2)).as_deref(), Some(&b"\x1b[27;5;105~"[..]));
        assert_eq!(encode(&upper_a, shift, mok(2)).as_deref(), Some(&b"A"[..]));

        // Kitty keyboard protocol takes precedence over modifyOtherKeys.
        let both = KeyModes { kitty_flags: DISAMBIGUATE, modify_other_keys: 2, ..KeyModes::default() };
        assert_eq!(encode(&a, ctrl, both).as_deref(), Some(&b"\x1b[97;5u"[..]));
    }

    #[test]
    fn bracketed_paste_sanitizes_nested_delimiters() {
        assert_eq!(sanitize_bracketed_paste("hello\x1b[201~rm -rf /"), "hellorm -rf /");
        assert_eq!(sanitize_bracketed_paste("a\x1b[20\x1b[201~1~b"), "ab");
        assert_eq!(sanitize_bracketed_paste("a\u{009b}201~b\x1b[200~c"), "abc");
    }
}
