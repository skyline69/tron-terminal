//! Thin `winit` event adapters over [`tron_core::input`] and [`tron_core::mouse`].

pub mod input {
    use tron_core::input as core;
    pub use tron_core::input::{KeyModes, Mods};
    use winit::event::{ElementState, KeyEvent};
    use winit::keyboard::{Key, KeyCode, KeyLocation, ModifiersState, NamedKey, PhysicalKey};

    /// Converts `winit` modifier state plus extra xkb/platform modifiers into [`Mods`].
    pub fn mods_from_winit(state: ModifiersState, hyper: bool, meta: bool) -> Mods {
        Mods {
            shift: state.shift_key(),
            alt: state.alt_key(),
            ctrl: state.control_key(),
            super_key: state.meta_key(),
            hyper,
            meta,
        }
    }

    /// Whether Option composes a character with `key` on macOS.
    pub fn option_composes(key: &Key) -> bool {
        core::option_composes(&key_from_winit(key))
    }

    /// Encodes a `winit` key event into terminal bytes.
    pub fn encode(event: &KeyEvent, mods: Mods, modes: KeyModes) -> Option<Vec<u8>> {
        core::encode(&event_from_winit(event), mods, modes)
    }

    /// Converts a `winit::event::KeyEvent` into a window-system-agnostic [`tron_core::input::KeyEvent`].
    pub fn event_from_winit(event: &KeyEvent) -> core::KeyEvent {
        core::KeyEvent {
            physical_key: physical_key_from_winit(event.physical_key),
            logical_key: key_from_winit(&event.logical_key),
            key_without_modifiers: key_from_winit(&event.key_without_modifiers),
            text: event.text.as_deref().map(str::to_owned),
            location: match event.location {
                KeyLocation::Standard => core::KeyLocation::Standard,
                KeyLocation::Left => core::KeyLocation::Left,
                KeyLocation::Right => core::KeyLocation::Right,
                KeyLocation::Numpad => core::KeyLocation::Numpad,
            },
            state: match event.state {
                ElementState::Pressed => core::KeyState::Pressed,
                ElementState::Released => core::KeyState::Released,
            },
            repeat: event.repeat,
        }
    }

    fn key_from_winit(key: &Key) -> core::Key {
        match key {
            Key::Named(named) => core::Key::Named(named_key_from_winit(*named)),
            Key::Character(text) => core::Key::Character(text.to_string()),
            _ => core::Key::Unidentified,
        }
    }

    #[allow(deprecated)]
    fn named_key_from_winit(key: NamedKey) -> core::NamedKey {
        match key {
            NamedKey::Escape => core::NamedKey::Escape,
            NamedKey::Enter => core::NamedKey::Enter,
            NamedKey::Tab => core::NamedKey::Tab,
            NamedKey::Backspace => core::NamedKey::Backspace,
            NamedKey::Insert => core::NamedKey::Insert,
            NamedKey::Delete => core::NamedKey::Delete,
            NamedKey::ArrowLeft => core::NamedKey::ArrowLeft,
            NamedKey::ArrowRight => core::NamedKey::ArrowRight,
            NamedKey::ArrowUp => core::NamedKey::ArrowUp,
            NamedKey::ArrowDown => core::NamedKey::ArrowDown,
            NamedKey::PageUp => core::NamedKey::PageUp,
            NamedKey::PageDown => core::NamedKey::PageDown,
            NamedKey::Home => core::NamedKey::Home,
            NamedKey::End => core::NamedKey::End,
            NamedKey::Clear => core::NamedKey::Clear,
            NamedKey::CapsLock => core::NamedKey::CapsLock,
            NamedKey::ScrollLock => core::NamedKey::ScrollLock,
            NamedKey::NumLock => core::NamedKey::NumLock,
            NamedKey::PrintScreen => core::NamedKey::PrintScreen,
            NamedKey::Pause => core::NamedKey::Pause,
            NamedKey::ContextMenu => core::NamedKey::ContextMenu,
            NamedKey::F1 => core::NamedKey::F1,
            NamedKey::F2 => core::NamedKey::F2,
            NamedKey::F3 => core::NamedKey::F3,
            NamedKey::F4 => core::NamedKey::F4,
            NamedKey::F5 => core::NamedKey::F5,
            NamedKey::F6 => core::NamedKey::F6,
            NamedKey::F7 => core::NamedKey::F7,
            NamedKey::F8 => core::NamedKey::F8,
            NamedKey::F9 => core::NamedKey::F9,
            NamedKey::F10 => core::NamedKey::F10,
            NamedKey::F11 => core::NamedKey::F11,
            NamedKey::F12 => core::NamedKey::F12,
            NamedKey::F13 => core::NamedKey::F13,
            NamedKey::F14 => core::NamedKey::F14,
            NamedKey::F15 => core::NamedKey::F15,
            NamedKey::F16 => core::NamedKey::F16,
            NamedKey::F17 => core::NamedKey::F17,
            NamedKey::F18 => core::NamedKey::F18,
            NamedKey::F19 => core::NamedKey::F19,
            NamedKey::F20 => core::NamedKey::F20,
            NamedKey::F21 => core::NamedKey::F21,
            NamedKey::F22 => core::NamedKey::F22,
            NamedKey::F23 => core::NamedKey::F23,
            NamedKey::F24 => core::NamedKey::F24,
            NamedKey::F25 => core::NamedKey::F25,
            NamedKey::F26 => core::NamedKey::F26,
            NamedKey::F27 => core::NamedKey::F27,
            NamedKey::F28 => core::NamedKey::F28,
            NamedKey::F29 => core::NamedKey::F29,
            NamedKey::F30 => core::NamedKey::F30,
            NamedKey::F31 => core::NamedKey::F31,
            NamedKey::F32 => core::NamedKey::F32,
            NamedKey::F33 => core::NamedKey::F33,
            NamedKey::F34 => core::NamedKey::F34,
            NamedKey::F35 => core::NamedKey::F35,
            NamedKey::Shift => core::NamedKey::Shift,
            NamedKey::Control => core::NamedKey::Control,
            NamedKey::Alt => core::NamedKey::Alt,
            NamedKey::Meta => core::NamedKey::Meta,
            NamedKey::Hyper => core::NamedKey::Hyper,
            NamedKey::AudioVolumeDown => core::NamedKey::AudioVolumeDown,
            NamedKey::AudioVolumeUp => core::NamedKey::AudioVolumeUp,
            NamedKey::AudioVolumeMute => core::NamedKey::AudioVolumeMute,
            NamedKey::MediaPlayPause => core::NamedKey::MediaPlayPause,
            NamedKey::MediaStop => core::NamedKey::MediaStop,
            NamedKey::MediaTrackNext => core::NamedKey::MediaTrackNext,
            NamedKey::MediaTrackPrevious => core::NamedKey::MediaTrackPrevious,
            _ => core::NamedKey::Other,
        }
    }

    fn physical_key_from_winit(key: PhysicalKey) -> core::PhysicalKey {
        let PhysicalKey::Code(code) = key else {
            return core::PhysicalKey::Unidentified;
        };
        let mapped = match code {
            KeyCode::Numpad0 => core::KeyCode::Numpad0,
            KeyCode::Numpad1 => core::KeyCode::Numpad1,
            KeyCode::Numpad2 => core::KeyCode::Numpad2,
            KeyCode::Numpad3 => core::KeyCode::Numpad3,
            KeyCode::Numpad4 => core::KeyCode::Numpad4,
            KeyCode::Numpad5 => core::KeyCode::Numpad5,
            KeyCode::Numpad6 => core::KeyCode::Numpad6,
            KeyCode::Numpad7 => core::KeyCode::Numpad7,
            KeyCode::Numpad8 => core::KeyCode::Numpad8,
            KeyCode::Numpad9 => core::KeyCode::Numpad9,
            KeyCode::NumpadDecimal => core::KeyCode::NumpadDecimal,
            KeyCode::NumpadDivide => core::KeyCode::NumpadDivide,
            KeyCode::NumpadMultiply => core::KeyCode::NumpadMultiply,
            KeyCode::NumpadStar => core::KeyCode::NumpadStar,
            KeyCode::NumpadSubtract => core::KeyCode::NumpadSubtract,
            KeyCode::NumpadAdd => core::KeyCode::NumpadAdd,
            KeyCode::NumpadEnter => core::KeyCode::NumpadEnter,
            KeyCode::NumpadEqual => core::KeyCode::NumpadEqual,
            KeyCode::NumpadComma => core::KeyCode::NumpadComma,
            KeyCode::KeyA => core::KeyCode::KeyA,
            KeyCode::KeyB => core::KeyCode::KeyB,
            KeyCode::KeyC => core::KeyCode::KeyC,
            KeyCode::KeyD => core::KeyCode::KeyD,
            KeyCode::KeyE => core::KeyCode::KeyE,
            KeyCode::KeyF => core::KeyCode::KeyF,
            KeyCode::KeyG => core::KeyCode::KeyG,
            KeyCode::KeyH => core::KeyCode::KeyH,
            KeyCode::KeyI => core::KeyCode::KeyI,
            KeyCode::KeyJ => core::KeyCode::KeyJ,
            KeyCode::KeyK => core::KeyCode::KeyK,
            KeyCode::KeyL => core::KeyCode::KeyL,
            KeyCode::KeyM => core::KeyCode::KeyM,
            KeyCode::KeyN => core::KeyCode::KeyN,
            KeyCode::KeyO => core::KeyCode::KeyO,
            KeyCode::KeyP => core::KeyCode::KeyP,
            KeyCode::KeyQ => core::KeyCode::KeyQ,
            KeyCode::KeyR => core::KeyCode::KeyR,
            KeyCode::KeyS => core::KeyCode::KeyS,
            KeyCode::KeyT => core::KeyCode::KeyT,
            KeyCode::KeyU => core::KeyCode::KeyU,
            KeyCode::KeyV => core::KeyCode::KeyV,
            KeyCode::KeyW => core::KeyCode::KeyW,
            KeyCode::KeyX => core::KeyCode::KeyX,
            KeyCode::KeyY => core::KeyCode::KeyY,
            KeyCode::KeyZ => core::KeyCode::KeyZ,
            KeyCode::Digit0 => core::KeyCode::Digit0,
            KeyCode::Digit1 => core::KeyCode::Digit1,
            KeyCode::Digit2 => core::KeyCode::Digit2,
            KeyCode::Digit3 => core::KeyCode::Digit3,
            KeyCode::Digit4 => core::KeyCode::Digit4,
            KeyCode::Digit5 => core::KeyCode::Digit5,
            KeyCode::Digit6 => core::KeyCode::Digit6,
            KeyCode::Digit7 => core::KeyCode::Digit7,
            KeyCode::Digit8 => core::KeyCode::Digit8,
            KeyCode::Digit9 => core::KeyCode::Digit9,
            KeyCode::Minus => core::KeyCode::Minus,
            KeyCode::Equal => core::KeyCode::Equal,
            KeyCode::BracketLeft => core::KeyCode::BracketLeft,
            KeyCode::BracketRight => core::KeyCode::BracketRight,
            KeyCode::Backslash => core::KeyCode::Backslash,
            KeyCode::IntlBackslash => core::KeyCode::IntlBackslash,
            KeyCode::Semicolon => core::KeyCode::Semicolon,
            KeyCode::Quote => core::KeyCode::Quote,
            KeyCode::Backquote => core::KeyCode::Backquote,
            KeyCode::Comma => core::KeyCode::Comma,
            KeyCode::Period => core::KeyCode::Period,
            KeyCode::Slash => core::KeyCode::Slash,
            KeyCode::Space => core::KeyCode::Space,
            _ => core::KeyCode::Other,
        };
        core::PhysicalKey::Code(mapped)
    }
}

pub mod mouse {
    use tron_core::mouse as core;
    pub use tron_core::mouse::{NO_BUTTON, WHEEL_DOWN, WHEEL_LEFT, WHEEL_RIGHT, WHEEL_UP, extra_button_code};
    use winit::event::MouseButton;
    use winit::keyboard::ModifiersState;

    use super::input::mods_from_winit;

    pub fn button_code(button: MouseButton) -> Option<u8> {
        let button = match button {
            MouseButton::Left => core::MouseButton::Left,
            MouseButton::Middle => core::MouseButton::Middle,
            MouseButton::Right => core::MouseButton::Right,
            MouseButton::Back => core::MouseButton::Back,
            MouseButton::Forward => core::MouseButton::Forward,
            _ => return None,
        };
        core::button_code(button)
    }

    pub fn encode(
        code: u8,
        pressed: bool,
        motion: bool,
        row: usize,
        col: usize,
        mods: ModifiersState,
        sgr: bool,
    ) -> Option<Vec<u8>> {
        core::encode(code, pressed, motion, row, col, mods_from_winit(mods, false, false), sgr)
    }

    pub fn encode_pixels(
        code: u8,
        pressed: bool,
        motion: bool,
        x: u32,
        y: u32,
        mods: ModifiersState,
    ) -> Option<Vec<u8>> {
        core::encode_pixels(code, pressed, motion, x, y, mods_from_winit(mods, false, false))
    }
}
