// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! What keys, the mouse, a paste and focus become for the program, byte for byte as xterm.js writes
//! them (`common/input/Keyboard.ts`, `MouseStateService.ts`, `browser/Clipboard.ts`).

use crate::api::{KeyEvent, KeyEventType, Mods, Mouse, MouseEvent, MouseKind};
use crate::screen::{MouseEncoding, Screen};

const KITTY_DISAMBIGUATE: u8 = 1;
const KITTY_EVENT_TYPES: u8 = 2;
const KITTY_ALTERNATE_KEYS: u8 = 4;
const KITTY_REPORT_ALL: u8 = 8;
const KITTY_ASSOCIATED_TEXT: u8 = 16;

/// US layout characters of the keys that are neither letters nor named, plain and shifted.
const PUNCTUATION: [(&str, u8, u8); 11] = [
    ("Semicolon", b';', b':'),
    ("Equal", b'=', b'+'),
    ("Comma", b',', b'<'),
    ("Minus", b'-', b'_'),
    ("Period", b'.', b'>'),
    ("Slash", b'/', b'?'),
    ("Backquote", b'`', b'~'),
    ("BracketLeft", b'[', b'{'),
    ("Backslash", b'\\', b'|'),
    ("BracketRight", b']', b'}'),
    ("Quote", b'\'', b'"'),
];
const SHIFTED_DIGITS: &[u8; 10] = b")!@#$%^&*(";

/// The letter, upper case, a key stands for: what it types, or where Option changes that, its place.
fn letter(key: &str, code: &str) -> Option<u8> {
    let single = |text: &str| match text.as_bytes() {
        [byte] if byte.is_ascii_alphabetic() => Some(byte.to_ascii_uppercase()),
        _ => None,
    };
    single(key).or_else(|| single(code.strip_prefix("Key")?))
}

fn digit(code: &str) -> Option<u8> {
    match code.strip_prefix("Digit")?.as_bytes() {
        [byte] if byte.is_ascii_digit() => Some(byte - b'0'),
        _ => None,
    }
}

/// Keys that send `ESC [ 1 ; mods X` with a modifier.
fn cursor_key(key: &str) -> Option<u8> {
    Some(match key {
        "ArrowUp" => b'A',
        "ArrowDown" => b'B',
        "ArrowRight" => b'C',
        "ArrowLeft" => b'D',
        "Home" => b'H',
        "End" => b'F',
        _ => return None,
    })
}

/// The number of a key that sends `ESC [ number ~`.
fn numbered_key(key: &str) -> Option<u8> {
    Some(match key {
        "F5" => 15,
        "F6" => 17,
        "F7" => 18,
        "F8" => 19,
        "F9" => 20,
        "F10" => 21,
        "F11" => 23,
        "F12" => 24,
        "Delete" => 3,
        _ => return None,
    })
}

fn is_character(key: &str) -> bool {
    key.chars().count() == 1
}

impl Screen {
    /// Writes what a structured key event sends; false when that is nothing.
    pub(crate) fn key_event(
        &self,
        event: KeyEvent<'_>,
        meta_is_alt: bool,
        out: &mut Vec<u8>,
    ) -> bool {
        let from = out.len();
        self.encode_key(event, meta_is_alt, out);
        out.len() > from
    }

    fn encode_key(&self, event: KeyEvent<'_>, meta_is_alt: bool, out: &mut Vec<u8>) {
        let kitty = self.kitty_flags();
        if kitty != 0 {
            self.encode_kitty(event, kitty, meta_is_alt, out);
            return;
        }
        if event.event_type == KeyEventType::Release {
            return;
        }
        if self.flags.modify_other_keys > 0
            && self.encode_modify_other_keys(event, self.flags.modify_other_keys, meta_is_alt, out)
        {
            return;
        }
        self.encode_legacy_key(event.key, event.code, event.mods, meta_is_alt, out);
    }

    fn encode_kitty(&self, event: KeyEvent<'_>, flags: u8, meta_is_alt: bool, out: &mut Vec<u8>) {
        let KeyEvent {
            key,
            code,
            mods,
            event_type,
            shifted_key,
            base_layout_key,
            text,
        } = event;

        let report_events = flags & KITTY_EVENT_TYPES != 0;
        if event_type == KeyEventType::Release && !report_events {
            return;
        }
        let emit_event = report_events && event_type != KeyEventType::Press;
        let report_all = flags & KITTY_REPORT_ALL != 0;
        let disambiguate = flags & KITTY_DISAMBIGUATE != 0;
        let modifier = mods.0 + 1;

        if let Some(cp) = modifier_key_codepoint(key, code) {
            if report_all {
                write_csi_u(cp, 0, 0, mods, event_type, flags, "", out);
            }
            return;
        }

        if let Some(last) = cursor_key(key) {
            if key.starts_with("Arrow") && mods.meta() && !report_all {
                return;
            }
            if mods.0 == 0 && !emit_event {
                if self.flags.app_cursor {
                    out.extend([0x1b, b'O', last]);
                } else {
                    out.extend([0x1b, b'[', last]);
                }
            } else if emit_event {
                out.extend(
                    format!("\x1b[1;{modifier}:{}{}", event_type.as_u8(), last as char).bytes(),
                );
            } else {
                out.extend(format!("\x1b[1;{modifier}{}", last as char).bytes());
            }
            return;
        }

        if let Some(number) = kitty_numbered_key(key) {
            if mods.0 == 0 && !emit_event {
                out.extend(format!("\x1b[{number}~").bytes());
            } else if emit_event {
                out.extend(format!("\x1b[{number};{modifier}:{}~", event_type.as_u8()).bytes());
            } else {
                out.extend(format!("\x1b[{number};{modifier}~").bytes());
            }
            return;
        }

        match key {
            "F1" | "F2" | "F3" | "F4" => {
                let last = b'P' + key.as_bytes()[1] - b'1';
                if mods.0 == 0 && !emit_event {
                    out.extend([0x1b, b'O', last]);
                } else if emit_event {
                    out.extend(
                        format!("\x1b[1;{modifier}:{}{}", event_type.as_u8(), last as char).bytes(),
                    );
                } else {
                    out.extend(format!("\x1b[1;{modifier}{}", last as char).bytes());
                }
                return;
            }
            "Escape" => {
                if disambiguate || report_all || mods.0 != 0 || emit_event {
                    write_csi_u(27, 0, 0, mods, event_type, flags, "", out);
                } else {
                    out.push(0x1b);
                }
                return;
            }
            "Enter" => {
                if report_all || mods.0 != 0 || emit_event {
                    write_csi_u(13, 0, 0, mods, event_type, flags, "", out);
                } else {
                    out.push(b'\r');
                }
                return;
            }
            "Tab" => {
                if report_all || mods.0 != 0 || emit_event {
                    write_csi_u(9, 0, 0, mods, event_type, flags, "", out);
                } else {
                    out.push(b'\t');
                }
                return;
            }
            "Backspace" => {
                if report_all || mods.0 != 0 || emit_event {
                    write_csi_u(127, 0, 0, mods, event_type, flags, "", out);
                } else {
                    out.push(0x7f);
                }
                return;
            }
            _ => {}
        }

        let Some(codepoint) = unshifted_char_codepoint(key, code, mods.shift()) else {
            return;
        };
        let has_non_shift_mod = mods.ctrl() || mods.meta() || (mods.alt() && meta_is_alt);
        let use_csi_u = report_all || (disambiguate && has_non_shift_mod);
        if use_csi_u {
            let shifted = if shifted_key != 0 {
                shifted_key
            } else if mods.shift() && is_character(key) {
                key.chars().next().map_or(0, |ch| ch as u32)
            } else {
                0
            };
            let base = if base_layout_key != 0 {
                base_layout_key
            } else {
                base_layout_codepoint(code).unwrap_or(0)
            };
            let assoc_text = if !text.is_empty() {
                text
            } else if !has_non_shift_mod && is_character(key) {
                key
            } else {
                ""
            };
            write_csi_u(
                codepoint, shifted, base, mods, event_type, flags, assoc_text, out,
            );
        } else if event_type != KeyEventType::Release && is_character(key) {
            out.extend(key.bytes());
        }
    }

    fn encode_modify_other_keys(
        &self,
        event: KeyEvent<'_>,
        mode: u8,
        meta_is_alt: bool,
        out: &mut Vec<u8>,
    ) -> bool {
        let KeyEvent {
            key, code, mods, ..
        } = event;
        if mods.0 == 0 {
            return false;
        }
        if modifier_key_codepoint(key, code).is_some()
            || cursor_key(key).is_some()
            || kitty_numbered_key(key).is_some()
            || matches!(key, "F1" | "F2" | "F3" | "F4")
        {
            return false;
        }
        let modifier = mods.0 + 1;
        let emit = |cp: u32, out: &mut Vec<u8>| {
            out.extend(format!("\x1b[27;{modifier};{cp}~").bytes());
            true
        };
        match key {
            "Enter" => {
                if mode == 2 || mods.shift() || mods.ctrl() || mods.meta() {
                    return emit(13, out);
                }
                return false;
            }
            "Tab" => {
                if mode == 2 || mods.ctrl() || mods.alt() || mods.meta() {
                    return emit(9, out);
                }
                return false;
            }
            "Backspace" => {
                if mode == 2 || mods.shift() {
                    return emit(127, out);
                }
                return false;
            }
            "Escape" => {
                if mode == 2 {
                    return emit(27, out);
                }
                return false;
            }
            " " => {
                if mode == 2 || (mods.shift() && !mods.ctrl() && !mods.alt() && !mods.meta()) {
                    return emit(32, out);
                }
                return false;
            }
            _ => {}
        }

        let has_non_shift_mod = mods.ctrl() || mods.meta() || (mods.alt() && meta_is_alt);
        if !has_non_shift_mod {
            return false;
        }
        let Some(cp) = (if is_character(key) {
            key.chars().next().map(|ch| ch as u32)
        } else {
            base_layout_codepoint(code)
        }) else {
            return false;
        };
        if mode == 2 {
            return emit(cp, out);
        }
        // Mode 1: only emit CSI 27;mod;code~ when legacy encoding produces nothing.
        let mut probe = Vec::new();
        self.encode_legacy_key(key, code, mods, meta_is_alt, &mut probe);
        if probe.is_empty() {
            return emit(cp, out);
        }
        false
    }

    fn encode_legacy_key(
        &self,
        key: &str,
        code: &str,
        mods: Mods,
        meta_is_alt: bool,
        out: &mut Vec<u8>,
    ) {
        let app = self.flags.app_cursor;
        let modifier = mods.0 + 1;
        let (shift, alt, ctrl, meta) = (mods.shift(), mods.alt(), mods.ctrl(), mods.meta());
        if let Some(last) = cursor_key(key) {
            if key.starts_with("Arrow") && meta {
                return;
            }
            return match (mods.0, app) {
                (0, true) => out.extend([0x1b, b'O', last]),
                (0, false) => out.extend([0x1b, b'[', last]),
                _ => out.extend(format!("\x1b[1;{modifier}{}", last as char).bytes()),
            };
        }
        if let Some(number) = numbered_key(key) {
            return out.extend(match mods.0 {
                0 => format!("\x1b[{number}~").into_bytes(),
                _ => format!("\x1b[{number};{modifier}~").into_bytes(),
            });
        }
        match key {
            "F1" | "F2" | "F3" | "F4" => {
                let last = b'P' + key.as_bytes()[1] - b'1';
                match mods.0 {
                    0 => out.extend([0x1b, b'O', last]),
                    _ => out.extend(format!("\x1b[1;{modifier}{}", last as char).bytes()),
                }
            }
            "Backspace" => {
                if alt {
                    out.push(0x1b);
                }
                out.push(if ctrl { 0x08 } else { 0x7f });
            }
            "Tab" if shift => out.extend(b"\x1b[Z"),
            "Tab" => out.push(b'\t'),
            "Enter" if alt => out.extend(b"\x1b\r"),
            "Enter" => out.push(b'\r'),
            "Escape" if alt => out.extend(b"\x1b\x1b"),
            "Escape" => out.push(0x1b),
            "Insert" if !shift && !ctrl => out.extend(b"\x1b[2~"),
            "PageUp" | "PageDown" if !shift => {
                let number = if key == "PageUp" { 5 } else { 6 };
                out.extend(match ctrl {
                    true => format!("\x1b[{number};{modifier}~").into_bytes(),
                    false => format!("\x1b[{number}~").into_bytes(),
                });
            }
            _ if ctrl && !shift && !alt && !meta => out.extend(control_character(key, code)),
            _ if alt && !meta && meta_is_alt => encode_alt(key, code, shift, ctrl, out),
            _ if ctrl && shift => out.extend(match code {
                "Minus" => Some(0x1f),
                "Digit2" => Some(0),
                "Digit6" => Some(0x1e),
                _ => None,
            }),
            _ if !ctrl && !alt && !meta && is_character(key) => out.extend(key.bytes()),
            _ => {}
        }
    }

    /// Writes a mouse event; false when the program did not ask for it or it cannot be written.
    pub(crate) fn mouse(&self, event: MouseEvent, out: &mut Vec<u8>) -> bool {
        const NONE: u8 = 3;
        const MOVE: u32 = 32;
        const WHEEL: u32 = 64;
        let MouseEvent {
            kind,
            button,
            mut mods,
            ..
        } = event;
        let wheel = matches!(kind, MouseKind::WheelUp | MouseKind::WheelDown);
        let wanted = match self.mouse {
            Mouse::Off => false,
            Mouse::Press => {
                mods = Mods::default();
                kind == MouseKind::Down
            }
            Mouse::Click => kind != MouseKind::Move,
            Mouse::Drag => kind != MouseKind::Move || button != NONE,
            Mouse::Motion => true,
        };
        let on_nothing = button == NONE && !wheel && kind != MouseKind::Move;
        if !wanted || on_nothing || event.col >= self.cols || event.row >= self.rows {
            return false;
        }
        // A pointer that moves within a cell has told the program everything already.
        let same = |told: MouseEvent| {
            let here = if self.mouse_encoding == MouseEncoding::SgrPixels {
                (told.x, told.y) == (event.x, event.y)
            } else {
                (told.col, told.row) == (event.col, event.row)
            };
            here && (told.kind, told.button, told.mods) == (kind, button, event.mods)
        };
        if kind == MouseKind::Move && self.mouse_told.get().is_some_and(same) {
            return false;
        }
        self.mouse_told.set(Some(event));
        let mut code =
            u32::from(mods.shift()) * 4 + u32::from(mods.alt()) * 8 + u32::from(mods.ctrl()) * 16;
        code |= match kind {
            MouseKind::WheelUp => WHEEL,
            MouseKind::WheelDown => WHEEL + 1,
            _ => {
                // The program cannot tell which button went up, except in SGR.
                let hidden = kind == MouseKind::Up && self.mouse_encoding == MouseEncoding::Bytes;
                let button = if hidden { button | NONE } else { button };
                let more = u32::from(button & 4 != 0) * 64 + u32::from(button & 8 != 0) * 128;
                let moves = u32::from(kind == MouseKind::Move) * MOVE;
                u32::from(button & 3) | more | moves
            }
        };
        let last = if kind == MouseKind::Up { 'm' } else { 'M' };
        let (col, row) = (event.col + 1, event.row + 1);
        match self.mouse_encoding {
            MouseEncoding::Bytes => {
                let bytes = [code as usize + 32, col + 32, row + 32].map(u8::try_from);
                let [Ok(code), Ok(col), Ok(row)] = bytes else {
                    return false;
                };
                out.extend([0x1b, b'[', b'M', code, col, row]);
            }
            MouseEncoding::Sgr => out.extend(format!("\x1b[<{code};{col};{row}{last}").bytes()),
            MouseEncoding::SgrPixels => {
                out.extend(format!("\x1b[<{code};{};{}{last}", event.x, event.y).bytes());
            }
        }
        true
    }

    /// Pasted text: line ends as Enter sends them, and in bracketed mode between the brackets, with
    /// every ESC made visible so that the text cannot close them.
    pub(crate) fn paste(&self, text: &str, out: &mut Vec<u8>) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.flags.bracketed_paste {
            out.extend(b"\x1b[200~");
            out.extend(text.replace('\x1b', "\u{241b}").bytes());
            out.extend(b"\x1b[201~");
        } else {
            out.extend(text.bytes());
        }
    }

    pub(crate) fn focus(&self, focused: bool, out: &mut Vec<u8>) {
        self.focused.set(focused);
        if self.flags.focus_reports {
            out.extend(focus_report(focused));
        }
    }
}

pub(crate) const fn focus_report(focused: bool) -> &'static [u8] {
    if focused { b"\x1b[I" } else { b"\x1b[O" }
}

/// The character Ctrl makes of a key.
fn control_character(key: &str, code: &str) -> Option<u8> {
    if let Some(letter) = letter(key, code) {
        return Some(letter - 64);
    }
    match digit(code) {
        Some(digit @ 3..=7) => return Some(digit - 3 + 27),
        Some(8) => return Some(0x7f),
        _ => {}
    }
    match (key, code) {
        (_, "Space") => Some(0),
        ("/", _) => Some(0x1f),
        (_, "BracketLeft") => Some(0x1b),
        (_, "Backslash") => Some(0x1c),
        (_, "BracketRight") => Some(0x1d),
        _ => None,
    }
}

/// ESC and what the key types on a US layout: Option may have made another character of it.
fn encode_alt(key: &str, code: &str, shift: bool, ctrl: bool, out: &mut Vec<u8>) {
    let typed = if let Some(digit) = digit(code) {
        if shift {
            SHIFTED_DIGITS[digit as usize]
        } else {
            b'0' + digit
        }
    } else if let Some((_, plain, shifted)) = PUNCTUATION.iter().find(|(name, ..)| *name == code) {
        if shift { *shifted } else { *plain }
    } else if let Some(letter) = letter(key, code) {
        match (ctrl, shift) {
            (true, _) => letter - 64,
            (false, true) => letter,
            (false, false) => letter.to_ascii_lowercase(),
        }
    } else if code == "Space" {
        if ctrl { 0 } else { b' ' }
    } else {
        return;
    };
    out.extend([0x1b, typed]);
}

fn kitty_numbered_key(key: &str) -> Option<u8> {
    numbered_key(key).or(match key {
        "Insert" => Some(2),
        "PageUp" => Some(5),
        "PageDown" => Some(6),
        _ => None,
    })
}

fn modifier_key_codepoint(key: &str, code: &str) -> Option<u32> {
    Some(match code {
        "ShiftLeft" => 57441,
        "ControlLeft" => 57442,
        "AltLeft" => 57443,
        "MetaLeft" => 57444,
        "ShiftRight" => 57447,
        "ControlRight" => 57448,
        "AltRight" => 57449,
        "MetaRight" => 57450,
        "CapsLock" => 57358,
        "ScrollLock" => 57359,
        "NumLock" => 57360,
        _ => match key {
            "Shift" => 57441,
            "Control" => 57442,
            "Alt" => 57443,
            "Meta" => 57444,
            "CapsLock" => 57358,
            "ScrollLock" => 57359,
            "NumLock" => 57360,
            _ => return None,
        },
    })
}

fn base_layout_codepoint(code: &str) -> Option<u32> {
    if let Some(rest) = code.strip_prefix("Key")
        && let [byte] = rest.as_bytes()
        && byte.is_ascii_alphabetic()
    {
        return Some(u32::from(byte.to_ascii_lowercase()));
    }
    if let Some(d) = digit(code) {
        return Some(u32::from(b'0' + d));
    }
    if code == "Space" {
        return Some(u32::from(b' '));
    }
    PUNCTUATION
        .iter()
        .find(|(name, ..)| *name == code)
        .map(|(_, plain, _)| u32::from(*plain))
}

fn unshifted_char_codepoint(key: &str, code: &str, shift: bool) -> Option<u32> {
    if is_character(key) {
        let ch = key.chars().next()?;
        if shift {
            if let Some(lower) = ch.to_lowercase().next()
                && lower != ch
            {
                return Some(lower as u32);
            }
            if let Some(d) = digit(code)
                && ch as u32 == u32::from(SHIFTED_DIGITS[d as usize])
            {
                return Some(u32::from(b'0' + d));
            }
            if let Some((_, plain, shifted)) = PUNCTUATION.iter().find(|(name, ..)| *name == code)
                && ch as u32 == u32::from(*shifted)
            {
                return Some(u32::from(*plain));
            }
        }
        return Some(ch as u32);
    }
    base_layout_codepoint(code)
}

#[allow(clippy::too_many_arguments)]
fn write_csi_u(
    codepoint: u32,
    shifted: u32,
    base: u32,
    mods: Mods,
    event_type: KeyEventType,
    flags: u8,
    text: &str,
    out: &mut Vec<u8>,
) {
    use std::fmt::Write as _;
    let mut seq = String::with_capacity(24);
    let _ = write!(seq, "\x1b[{codepoint}");
    if flags & KITTY_ALTERNATE_KEYS != 0 {
        let sh = (shifted != 0 && shifted != codepoint).then_some(shifted);
        let bs = (base != 0 && base != codepoint).then_some(base);
        match (sh, bs) {
            (Some(s), Some(b)) => {
                let _ = write!(seq, ":{s}:{b}");
            }
            (Some(s), None) => {
                let _ = write!(seq, ":{s}");
            }
            (None, Some(b)) => {
                let _ = write!(seq, "::{b}");
            }
            (None, None) => {}
        }
    }

    let mod_val = mods.0 + 1;
    let emit_event = (flags & KITTY_EVENT_TYPES != 0) && event_type != KeyEventType::Press;
    let text_cps: Vec<u32> = if (flags & KITTY_ASSOCIATED_TEXT != 0)
        && event_type != KeyEventType::Release
        && !text.is_empty()
    {
        text.chars()
            .map(|c| c as u32)
            .filter(|&cp| cp >= 0x20 && cp != 0x7f)
            .collect()
    } else {
        Vec::new()
    };

    if mod_val > 1 || emit_event || !text_cps.is_empty() {
        let _ = write!(seq, ";{mod_val}");
        if emit_event {
            let _ = write!(seq, ":{}", event_type.as_u8());
        }
        if !text_cps.is_empty() {
            seq.push(';');
            for (i, cp) in text_cps.iter().enumerate() {
                if i > 0 {
                    seq.push(':');
                }
                let _ = write!(seq, "{cp}");
            }
        }
    }
    seq.push('u');
    out.extend(seq.as_bytes());
}
