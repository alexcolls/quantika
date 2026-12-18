//! Keys and the mouse as the bytes quantika-cli reads: the kitty keyboard protocol's, which it
//! asks for, so it can tell Shift+Enter from Enter, and SGR mouse reports.

use winit::event::MouseButton;
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// What closes a project's tab, and what quits: Ctrl+Shift+W and Ctrl+Q.
pub const CLOSE: &[u8] = b"\x1b[119;6u";
pub const QUIT: &[u8] = b"\x1b[113;5u";

/// 1 + Shift + 2 Alt + 4 Ctrl, as terminals count modifiers.
fn modifier(mods: ModifiersState) -> u8 {
    1 + mods.shift_key() as u8 + 2 * mods.alt_key() as u8 + 4 * mods.control_key() as u8
}

/// `key` as pressed: `base` is the key without its modifiers, and `text` what it types. Empty
/// for a key that does nothing by itself, such as Shift.
pub fn encode(key: &Key, base: &Key, text: Option<&str>, mods: ModifiersState) -> Vec<u8> {
    let modifier = modifier(mods);
    let csi = |number: u32, end: char| match (modifier, end) {
        (1, '~') => format!("\x1b[{number}~").into_bytes(),
        _ => format!("\x1b[{number};{modifier}{end}").into_bytes(),
    };
    let letter = |end: char| match modifier {
        1 => format!("\x1b[{end}").into_bytes(),
        _ => csi(1, end),
    };
    // Those with bytes of their own keep them when pressed alone.
    let plain = |alone: &[u8], code: u32| match modifier {
        1 => alone.to_vec(),
        _ => csi(code, 'u'),
    };
    let Key::Named(named) = key else {
        let (Key::Character(typed), true) = (key, mods.alt_key() || mods.control_key()) else {
            return text.unwrap_or_default().as_bytes().to_vec();
        };
        let only = |text: &str| {
            let mut chars = text.chars();
            chars.next().filter(|_| chars.next().is_none())
        };
        let Some(typed) = only(typed) else {
            return Vec::new();
        };
        // A letter is its small one and Shift, and a sign, which may need Shift, is itself.
        if !typed.is_alphabetic() && mods.shift_key() {
            let modifier = modifier - 1;
            return format!("\x1b[{};{modifier}u", u32::from(typed)).into_bytes();
        }
        let base = match base {
            Key::Character(base) => only(base).unwrap_or(typed),
            _ => typed,
        };
        let small = base.to_lowercase().next().unwrap_or(base);
        return csi(u32::from(small), 'u');
    };
    match named {
        NamedKey::Enter => plain(b"\r", 13),
        NamedKey::Tab => plain(b"\t", 9),
        NamedKey::Backspace => plain(b"\x7f", 127),
        NamedKey::Space => match mods.alt_key() || mods.control_key() {
            true => csi(32, 'u'),
            false => b" ".to_vec(),
        },
        NamedKey::Escape => csi(27, 'u'),
        NamedKey::ArrowUp => letter('A'),
        NamedKey::ArrowDown => letter('B'),
        NamedKey::ArrowRight => letter('C'),
        NamedKey::ArrowLeft => letter('D'),
        NamedKey::End => letter('F'),
        NamedKey::Home => letter('H'),
        NamedKey::Insert => csi(2, '~'),
        NamedKey::Delete => csi(3, '~'),
        NamedKey::PageUp => csi(5, '~'),
        NamedKey::PageDown => csi(6, '~'),
        NamedKey::F1 => csi(11, '~'),
        NamedKey::F2 => csi(12, '~'),
        NamedKey::F3 => csi(13, '~'),
        NamedKey::F4 => csi(14, '~'),
        NamedKey::F5 => csi(15, '~'),
        NamedKey::F6 => csi(17, '~'),
        NamedKey::F7 => csi(18, '~'),
        NamedKey::F8 => csi(19, '~'),
        NamedKey::F9 => csi(20, '~'),
        NamedKey::F10 => csi(21, '~'),
        NamedKey::F11 => csi(23, '~'),
        NamedKey::F12 => csi(24, '~'),
        _ => Vec::new(),
    }
}

/// What the mouse did.
#[derive(Clone, Copy, PartialEq)]
pub enum Mouse {
    Down(MouseButton),
    Up(MouseButton),
    /// With the button held, if one is.
    Move(Option<MouseButton>),
    /// The wheel's way, one step.
    Up1,
    Down1,
}

/// `mouse` at a column and row, from 0. Empty for the buttons terminals have no number for.
pub fn mouse(mouse: Mouse, (column, row): (u16, u16), mods: ModifiersState) -> Vec<u8> {
    let number = |button| match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        _ => None,
    };
    let button = match mouse {
        Mouse::Down(button) | Mouse::Up(button) => number(button),
        Mouse::Move(button) => Some(32 + button.and_then(number).unwrap_or(3)),
        Mouse::Up1 => Some(64),
        Mouse::Down1 => Some(65),
    };
    let Some(button) = button else {
        return Vec::new();
    };
    let held =
        4 * mods.shift_key() as u8 + 8 * mods.alt_key() as u8 + 16 * mods.control_key() as u8;
    let end = if matches!(mouse, Mouse::Up(_)) {
        'm'
    } else {
        'M'
    };
    format!("\x1b[<{};{};{}{end}", button + held, column + 1, row + 1).into_bytes()
}

/// `text` as pasted: marked as such, and without the mark's own escapes, which would end it early
/// and have the rest typed.
pub fn paste(text: &str) -> Vec<u8> {
    let text = text.replace("\r\n", "\n").replace('\x1b', "");
    format!("\x1b[200~{text}\x1b[201~").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: ModifiersState = ModifiersState::empty();
    const CTRL: ModifiersState = ModifiersState::CONTROL;
    const ALT: ModifiersState = ModifiersState::ALT;
    const SHIFT: ModifiersState = ModifiersState::SHIFT;

    fn typed(key: &str, base: &str, mods: ModifiersState) -> String {
        let (key, base) = (Key::Character(key.into()), Key::Character(base.into()));
        let Key::Character(text) = &key else {
            unreachable!()
        };
        String::from_utf8(encode(&key, &base, Some(text), mods)).unwrap()
    }

    fn named(key: NamedKey, mods: ModifiersState) -> String {
        let key = Key::Named(key);
        String::from_utf8(encode(&key, &key, None, mods)).unwrap()
    }

    #[test]
    fn keys_are_the_kitty_protocols() {
        assert_eq!(typed("é", "e", NONE), "é");
        assert_eq!(typed("A", "a", SHIFT), "A");
        assert_eq!(typed("c", "c", CTRL), "\x1b[99;5u");
        assert_eq!(typed("W", "w", CTRL | SHIFT).as_bytes(), CLOSE);
        assert_eq!(typed("q", "q", CTRL).as_bytes(), QUIT);
        assert_eq!(typed("1", "1", ALT), "\x1b[49;3u");
        assert_eq!(
            typed("/", "7", CTRL | SHIFT),
            "\x1b[47;5u",
            "Shift+7 on many layouts"
        );
        assert_eq!(named(NamedKey::Enter, NONE), "\r");
        assert_eq!(named(NamedKey::Enter, SHIFT), "\x1b[13;2u");
        assert_eq!(named(NamedKey::Tab, SHIFT), "\x1b[9;2u");
        assert_eq!(named(NamedKey::ArrowLeft, NONE), "\x1b[D");
        assert_eq!(named(NamedKey::ArrowLeft, ALT), "\x1b[1;3D");
        assert_eq!(named(NamedKey::F3, NONE), "\x1b[13~");
        assert_eq!(named(NamedKey::Delete, CTRL), "\x1b[3;5~");
        assert_eq!(named(NamedKey::Shift, SHIFT), "");
    }

    #[test]
    fn the_mouse_is_sgr_and_a_paste_cant_break_out() {
        let at = |what, mods| String::from_utf8(mouse(what, (4, 9), mods)).unwrap();
        assert_eq!(at(Mouse::Down(MouseButton::Left), NONE), "\x1b[<0;5;10M");
        assert_eq!(at(Mouse::Up(MouseButton::Right), NONE), "\x1b[<2;5;10m");
        assert_eq!(at(Mouse::Move(None), NONE), "\x1b[<35;5;10M");
        assert_eq!(
            at(Mouse::Move(Some(MouseButton::Left)), CTRL),
            "\x1b[<48;5;10M"
        );
        assert_eq!(at(Mouse::Down1, SHIFT), "\x1b[<69;5;10M");
        assert_eq!(at(Mouse::Down(MouseButton::Back), NONE), "");
        assert_eq!(paste("a\r\nb\x1b[201~c"), b"\x1b[200~a\nb[201~c\x1b[201~");
    }
}
