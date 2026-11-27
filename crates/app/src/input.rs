//! Traducción de eventos de egui a bytes de terminal.

use eframe::egui::{Key, Modifiers};
use vt100::MouseProtocolEncoding;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modes {
    pub application_cursor: bool,
    pub application_keypad: bool,
    pub bracketed_paste: bool,
}

/// Codifica una tecla. Devuelve `None` si debe manejarla `Event::Text`.
///
/// Reglas:
/// - Las teclas especiales (flechas, F1–F12, Home/End…) se codifican aquí.
/// - Ctrl+letra produce el byte de control correspondiente.
/// - Alt+carácter imprimible se deja a `Event::Text` (que añade el ESC).
pub fn encode_key(key: Key, modifiers: Modifiers, modes: Modes) -> Option<Vec<u8>> {
    if let Some(bytes) = special_key(key, modifiers, modes) {
        return Some(bytes);
    }

    if modifiers.ctrl && !modifiers.alt {
        return control_byte(key).map(|byte| vec![byte]);
    }

    // El resto de caracteres imprimibles llegan por Event::Text.
    None
}

pub fn encode_text(text: &str, modifiers: Modifiers) -> Option<Vec<u8>> {
    if modifiers.ctrl && !modifiers.alt {
        return None;
    }
    let mut bytes = text.as_bytes().to_vec();
    if modifiers.alt {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut bytes = Vec::with_capacity(text.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        text.as_bytes().to_vec()
    }
}

/// Codifica una rueda de ratón para una app que usa mouse reporting.
pub fn encode_mouse_wheel(
    up: bool,
    cell: (u16, u16),
    modifiers: Modifiers,
    encoding: MouseProtocolEncoding,
) -> Vec<u8> {
    let (row, col) = cell;
    let mut button: u8 = if up { 64 } else { 65 };
    if modifiers.shift {
        button += 4;
    }
    if modifiers.alt {
        button += 8;
    }
    if modifiers.ctrl {
        button += 16;
    }
    let x = col + 1;
    let y = row + 1;

    match encoding {
        MouseProtocolEncoding::Sgr => format!("\x1b[<{button};{x};{y}M").into_bytes(),
        MouseProtocolEncoding::Utf8 => {
            let mut bytes = vec![0x1b, b'[', b'M', 32 + button];
            push_utf8_coord(&mut bytes, 32 + x);
            push_utf8_coord(&mut bytes, 32 + y);
            bytes
        }
        MouseProtocolEncoding::Default => {
            vec![0x1b, b'[', b'M', 32 + button, 32 + x as u8, 32 + y as u8]
        }
    }
}

fn push_utf8_coord(bytes: &mut Vec<u8>, value: u16) {
    if let Some(ch) = char::from_u32(value as u32) {
        let mut buffer = [0u8; 4];
        bytes.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
    }
}

fn special_key(key: Key, modifiers: Modifiers, modes: Modes) -> Option<Vec<u8>> {
    let modifier = modifier_code(modifiers);

    match key {
        Key::Enter => Some(with_alt(b"\r".to_vec(), modifiers)),
        Key::Tab if modifiers.shift => Some(b"\x1b[Z".to_vec()),
        Key::Tab => Some(b"\t".to_vec()),
        Key::Backspace if modifiers.ctrl => Some(vec![0x08]),
        Key::Backspace => Some(with_alt(vec![0x7f], modifiers)),
        Key::Escape => {
            if modifiers.alt {
                Some(vec![0x1b, 0x1b])
            } else {
                Some(vec![0x1b])
            }
        }

        Key::ArrowUp => Some(cursor_key(b'A', modifier, modifiers, modes)),
        Key::ArrowDown => Some(cursor_key(b'B', modifier, modifiers, modes)),
        Key::ArrowRight => Some(cursor_key(b'C', modifier, modifiers, modes)),
        Key::ArrowLeft => Some(cursor_key(b'D', modifier, modifiers, modes)),
        Key::Home => Some(cursor_key(b'H', modifier, modifiers, modes)),
        Key::End => Some(cursor_key(b'F', modifier, modifiers, modes)),

        Key::Insert => Some(tilde_key(2, modifier, modifiers)),
        Key::Delete => Some(tilde_key(3, modifier, modifiers)),
        Key::PageUp => Some(tilde_key(5, modifier, modifiers)),
        Key::PageDown => Some(tilde_key(6, modifier, modifiers)),

        Key::F1 => Some(function_key(1, b'P', modifier, modifiers)),
        Key::F2 => Some(function_key(1, b'Q', modifier, modifiers)),
        Key::F3 => Some(function_key(1, b'R', modifier, modifiers)),
        Key::F4 => Some(function_key(1, b'S', modifier, modifiers)),
        Key::F5 => Some(tilde_key(15, modifier, modifiers)),
        Key::F6 => Some(tilde_key(17, modifier, modifiers)),
        Key::F7 => Some(tilde_key(18, modifier, modifiers)),
        Key::F8 => Some(tilde_key(19, modifier, modifiers)),
        Key::F9 => Some(tilde_key(20, modifier, modifiers)),
        Key::F10 => Some(tilde_key(21, modifier, modifiers)),
        Key::F11 => Some(tilde_key(23, modifier, modifiers)),
        Key::F12 => Some(tilde_key(24, modifier, modifiers)),

        _ => None,
    }
}

fn modifier_code(modifiers: Modifiers) -> u8 {
    let mut code = 1;
    if modifiers.shift {
        code += 1;
    }
    if modifiers.alt {
        code += 2;
    }
    if modifiers.ctrl {
        code += 4;
    }
    code
}

fn cursor_key(final_byte: u8, modifier: u8, _modifiers: Modifiers, modes: Modes) -> Vec<u8> {
    if modifier == 1 {
        if modes.application_cursor {
            vec![0x1b, b'O', final_byte]
        } else {
            vec![0x1b, b'[', final_byte]
        }
    } else {
        format!("\x1b[1;{modifier}{}", final_byte as char).into_bytes()
    }
}

fn tilde_key(code: u8, modifier: u8, _modifiers: Modifiers) -> Vec<u8> {
    if modifier == 1 {
        format!("\x1b[{code}~").into_bytes()
    } else {
        format!("\x1b[{code};{modifier}~").into_bytes()
    }
}

fn function_key(code: u8, final_byte: u8, modifier: u8, _modifiers: Modifiers) -> Vec<u8> {
    if modifier == 1 {
        vec![0x1b, b'O', final_byte]
    } else {
        format!("\x1b[{code};{modifier}{}", final_byte as char).into_bytes()
    }
}

fn with_alt(mut bytes: Vec<u8>, modifiers: Modifiers) -> Vec<u8> {
    if modifiers.alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

fn control_byte(key: Key) -> Option<u8> {
    let byte = match key {
        Key::A => 0x01,
        Key::B => 0x02,
        Key::C => 0x03,
        Key::D => 0x04,
        Key::E => 0x05,
        Key::F => 0x06,
        Key::G => 0x07,
        Key::H => 0x08,
        Key::I => 0x09,
        Key::J => 0x0a,
        Key::K => 0x0b,
        Key::L => 0x0c,
        Key::M => 0x0d,
        Key::N => 0x0e,
        Key::O => 0x0f,
        Key::P => 0x10,
        Key::Q => 0x11,
        Key::R => 0x12,
        Key::S => 0x13,
        Key::T => 0x14,
        Key::U => 0x15,
        Key::V => 0x16,
        Key::W => 0x17,
        Key::X => 0x18,
        Key::Y => 0x19,
        Key::Z => 0x1a,
        Key::Space => 0x00,
        Key::OpenBracket => 0x1b,
        Key::Backslash => 0x1c,
        Key::CloseBracket => 0x1d,
        Key::Questionmark => 0x7f,
        _ => return None,
    };
    Some(byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes() -> Modes {
        Modes::default()
    }

    #[test]
    fn ctrl_letters_are_control_bytes() {
        assert_eq!(
            encode_key(Key::C, Modifiers::CTRL, modes()).unwrap(),
            vec![0x03]
        );
        assert_eq!(
            encode_key(Key::OpenBracket, Modifiers::CTRL, modes()).unwrap(),
            vec![0x1b]
        );
        assert_eq!(
            encode_key(Key::Space, Modifiers::CTRL, modes()).unwrap(),
            vec![0x00]
        );
    }

    #[test]
    fn arrows_respect_application_cursor() {
        assert_eq!(
            encode_key(Key::ArrowUp, Modifiers::NONE, modes()).unwrap(),
            b"\x1b[A"
        );
        let app = Modes {
            application_cursor: true,
            ..Modes::default()
        };
        assert_eq!(
            encode_key(Key::ArrowUp, Modifiers::NONE, app).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key(Key::ArrowLeft, Modifiers::CTRL, modes()).unwrap(),
            b"\x1b[1;5D"
        );
    }

    #[test]
    fn function_and_navigation_keys() {
        assert_eq!(
            encode_key(Key::F1, Modifiers::NONE, modes()).unwrap(),
            b"\x1bOP"
        );
        assert_eq!(
            encode_key(Key::F5, Modifiers::NONE, modes()).unwrap(),
            b"\x1b[15~"
        );
        assert_eq!(
            encode_key(Key::PageUp, Modifiers::NONE, modes()).unwrap(),
            b"\x1b[5~"
        );
        assert_eq!(
            encode_key(Key::Tab, Modifiers::SHIFT, modes()).unwrap(),
            b"\x1b[Z"
        );
    }

    #[test]
    fn printable_alt_is_left_to_text() {
        assert!(encode_key(Key::B, Modifiers::ALT, modes()).is_none());
        assert_eq!(encode_text("b", Modifiers::ALT).unwrap(), vec![0x1b, b'b']);
    }

    #[test]
    fn ctrl_text_is_not_duplicated() {
        assert!(encode_text("c", Modifiers::CTRL).is_none());
    }

    #[test]
    fn paste_respects_bracketed_mode() {
        assert_eq!(encode_paste("hola", false), b"hola");
        assert_eq!(encode_paste("hola", true), b"\x1b[200~hola\x1b[201~");
    }

    #[test]
    fn mouse_wheel_encodings() {
        assert_eq!(
            encode_mouse_wheel(true, (0, 0), Modifiers::NONE, MouseProtocolEncoding::Sgr),
            b"\x1b[<64;1;1M"
        );
        assert_eq!(
            encode_mouse_wheel(false, (2, 3), Modifiers::SHIFT, MouseProtocolEncoding::Sgr),
            b"\x1b[<69;4;3M"
        );
        assert_eq!(
            encode_mouse_wheel(
                true,
                (0, 0),
                Modifiers::NONE,
                MouseProtocolEncoding::Default
            ),
            b"\x1b[M`!!"
        );
        assert_eq!(
            encode_mouse_wheel(true, (0, 0), Modifiers::NONE, MouseProtocolEncoding::Utf8),
            b"\x1b[M`!!"
        );
    }
}
