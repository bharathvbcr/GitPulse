// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! What each control character and escape sequence does.
//!
//! Covers xterm.js's set plus the progressive Kitty keyboard protocol (`CSI ?/>/</= u`) and
//! xterm `modifyOtherKeys` (`CSI > 4 ; m` / `CSI ? 4 m`).

use waylode_term_core::grid::CursorShape;

use crate::api::Mouse;
use crate::cell::attrs;
use crate::charset::Charset;
use crate::input::focus_report;
use crate::parser::{Handler, Params};
use crate::screen::{MouseEncoding, Screen};
use crate::sgr;

/// What XTVERSION answers: programs match on it to tell what the terminal can do.
const VERSION: &str = "xterm.js(6.1.0-beta.340)";

/// A sequence's key: its marker and intermediates, then its final byte.
const fn key(bytes: &[u8]) -> u32 {
    let (mut key, mut i) = (0, 0);
    while i < bytes.len() {
        key = key << 8 | bytes[i] as u32;
        i += 1;
    }
    key
}

macro_rules! keys {
    ($($name:ident = $bytes:literal;)*) => { $(const $name: u32 = key($bytes);)* };
}

keys! {
    ICH = b"@"; SL = b" @"; CUU = b"A"; SR = b" A"; CUD = b"B"; CUF = b"C"; CUB = b"D";
    CNL = b"E"; CPL = b"F"; CHA = b"G"; CUP = b"H"; CHT = b"I"; ED = b"J"; DECSED = b"?J";
    EL = b"K"; DECSEL = b"?K"; IL = b"L"; DL = b"M"; DCH = b"P"; SU = b"S"; SD = b"T"; ECH = b"X";
    CBT = b"Z"; SD_ALIAS = b"^"; HPA = b"`"; HPR = b"a"; REP = b"b"; DA1 = b"c"; DA2 = b">c";
    VPA = b"d"; VPR = b"e"; HVP = b"f"; TBC = b"g"; SM = b"h"; DECSET = b"?h"; RM = b"l";
    DECRST = b"?l"; SGR = b"m"; DSR = b"n"; DECDSR = b"?n"; DECSTR = b"!p"; XTVERSION = b">q";
    DECSCUSR = b" q"; DECSTBM = b"r"; SCOSC = b"s"; SCORC = b"u"; DECIC = b"'}"; DECDC = b"'~";
    DECSCA = b"\"q"; DECRQM = b"$p"; DECRQM_PRIVATE = b"?$p";
    KITTY_QUERY = b"?u"; KITTY_PUSH = b">u"; KITTY_POP = b"<u"; KITTY_SET = b"=u";
    XTMODKEYS = b">m"; XTQMODKEYS = b"?m";
}

impl Handler for Screen {
    fn paused(&self) -> bool {
        self.update_untouched || self.is_tired()
    }

    #[inline]
    fn print_ascii(&mut self, text: &[u8]) {
        self.repaint_begins();
        Self::print_ascii(self, text);
    }

    fn print_text(&mut self, text: &[u8]) -> usize {
        let taken = Self::print_text(self, text);
        // None for bytes that are no character.
        if taken > 0 {
            self.repaint_begins();
        }
        taken
    }

    fn control(&mut self, code: u8) {
        self.join = 0;
        if matches!(code, 0x84 | 0x85) {
            self.repaint_begins();
        }
        match code {
            0x07 => self.bell(),
            0x08 => self.backspace(),
            0x09 => self.tab(1),
            0x0a..=0x0c => {
                if !self.move_old_rows(1, false) {
                    self.line_feed();
                } else if self.newline {
                    self.buf.x = 0;
                }
            }
            0x0d => self.buf.x = 0,
            0x0e => self.shift = 1,
            0x0f => self.shift = 0,
            0x84 => self.index_down(),
            0x85 => self.next_line(),
            0x88 => self.buf.set_tab(self.buf.x),
            _ => {}
        }
    }

    fn esc(&mut self, key: u32) {
        self.join = 0;
        let last = key as u8;
        if matches!(
            (key >> 8, last),
            (0, b'8' | b'D' | b'E' | b'M') | (0x23, b'8')
        ) {
            self.repaint_begins();
        }
        match (key >> 8, last) {
            (0, b'7') => self.save_cursor(),
            (0, b'8') => self.restore_cursor(),
            (0, b'D') => self.index_down(),
            (0, b'E') => self.next_line(),
            (0, b'H') => self.buf.set_tab(self.buf.x),
            (0, b'M') => self.index_up(),
            (0, b'=') => self.flags.app_keypad = true,
            (0, b'>') => self.flags.app_keypad = false,
            (0, b'c') => self.reset(),
            (0, b'~') => self.shift = 1,
            (0, b'n' | b'}') => self.shift = 2,
            (0, b'o' | b'|') => self.shift = 3,
            (0x23, b'8') => self.alignment_test(),
            (0x25, b'@' | b'G') => {
                self.shift = 0;
                self.charsets[0] = Some(Charset::Ascii);
            }
            (set @ 0x28..=0x2e, _) => {
                let slot = match set as u8 {
                    b'(' => 0,
                    b')' | b'-' => 1,
                    b'*' | b'.' => 2,
                    b'+' => 3,
                    _ => return,
                };
                if let Some(charset) = Charset::designated(last) {
                    self.charsets[slot] = Some(charset);
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn csi(&mut self, key: u32, params: &Params) {
        if key == SGR {
            self.join = 0;
            return sgr::apply(&mut self.pen, params);
        }
        self.dispatch(key, params);
    }

    fn osc(&mut self, code: u32, payload: &[u8]) {
        let text = std::str::from_utf8(payload).unwrap_or_default();
        match code {
            0 | 2 => self.title(text),
            4 => self.set_indexed_colors(text),
            10..=12 => self.set_special_colors(code as usize - 10, text),
            104 => self.reset_indexed_colors(text),
            110..=112 => self.palette[256 + code as usize - 110] = None,
            8 => self.hyperlink(text),
            7 | 52 | 133 | 7501 | 7700 => self.osc_event(code as u16, payload),
            _ => {}
        }
    }

    fn request_status(&mut self, what: &[u8]) {
        let (top, bottom) = (self.buf.top + 1, self.buf.bottom + 1);
        let protects = u8::from(self.pen.attrs() & attrs::PROTECTED != 0);
        let answer = match what {
            b"\"q" => format!("1$r{protects}\"q"),
            b"\"p" => "1$r61;1\"p".to_owned(),
            b"r" => format!("1$r{top};{bottom}r"),
            b"m" => "1$r0m".to_owned(),
            b" q" => "1$r1 q".to_owned(),
            _ => "0$r".to_owned(),
        };
        self.reply(format!("\x1bP{answer}\x1b\\").as_bytes());
    }
}

impl Screen {
    /// Every CSI sequence but SGR.
    fn dispatch(&mut self, key: u32, params: &Params) {
        let printed = std::mem::take(&mut self.join);
        let count = params.count();
        if matches!(key, ED | DECSED | SD | SD_ALIAS | SL | SR | DECIC | DECDC) {
            self.work += self.cols * self.rows;
        }
        // A shell on its way to its prompt moves, clears rows and sets modes. Anything else is drawing.
        if matches!(
            key,
            CUP | HVP
                | VPA
                | VPR
                | ED
                | DECSED
                | IL
                | DL
                | ICH
                | DCH
                | ECH
                | SU
                | SD
                | SD_ALIAS
                | SL
                | SR
                | DECIC
                | DECDC
                | REP
                | DECSTBM
                | SCORC
                | DECSTR
        ) {
            self.repaint_begins();
        }
        match key {
            CUP | HVP => {
                let (row, col) = (params.first().max(1), params.get(1).max(1));
                self.set_cursor(col as usize - 1, row as usize - 1);
            }
            EL => self.erase_line(params.first(), false),
            DECSEL => self.erase_line(params.first(), true),
            ED => self.erase_display(params.first(), false),
            DECSED => self.erase_display(params.first(), true),
            ICH => self.move_chars(count, true),
            DCH => self.move_chars(count, false),
            ECH => self.erase_chars(count),
            IL => self.move_lines(count, true),
            DL => self.move_lines(count, false),
            CUU => self.move_rows(count, true),
            CUD => self.move_rows(count, false),
            CPL | CNL => {
                self.move_rows(count, key == CPL);
                self.buf.x = 0;
            }
            CUF | HPR => self.move_cols(count, false),
            CUB => self.move_cols(count, true),
            CHA | HPA => self.set_cursor(count - 1, self.buf.y),
            VPA => self.set_cursor(self.buf.x, count - 1),
            VPR => self.move_down(count),
            CHT => self.tab(count),
            CBT => self.back_tab(count),
            SU => self.shift_up(self.buf.top, self.buf.bottom, count, self.blank()),
            // Rows that come in from above are plain, whatever the pen.
            SD | SD_ALIAS => self.shift_down(
                self.buf.top,
                self.buf.bottom,
                count,
                crate::cell::Cell::BLANK,
            ),
            SL => self.move_columns(0, count, false),
            SR => self.move_columns(0, count, true),
            DECIC => self.move_columns(self.buf.x, count, true),
            DECDC => self.move_columns(self.buf.x, count, false),
            REP => {
                self.repeat(count, printed);
                self.join = 0;
            }
            DECSTBM => self.set_region(params.first(), params.get(1)),
            SCOSC => self.save_cursor(),
            SCORC => self.restore_cursor(),
            TBC => match params.first() {
                0 if self.buf.is_tab(self.buf.x) => self.buf.tabs[self.buf.x] = false,
                3 => self.buf.tabs.clear(),
                _ => {}
            },
            SM | RM => params.values().iter().for_each(|mode| match mode {
                4 => self.flags.insert = key == SM,
                20 => self.newline = key == SM,
                _ => {}
            }),
            DECSET | DECRST => {
                params
                    .values()
                    .iter()
                    .for_each(|mode| self.set_mode(*mode, key == DECSET));
            }
            DECSCA => match params.first() {
                1 => self.pen.set_attrs(attrs::PROTECTED, true),
                0 | 2 => self.pen.set_attrs(attrs::PROTECTED, false),
                _ => {}
            },
            DECSCUSR => {
                let blinks = params.first() % 2 == 1;
                self.flags.cursor = match params.first() {
                    0 => None,
                    1 | 2 => Some((CursorShape::Block, blinks)),
                    3 | 4 => Some((CursorShape::Underline, blinks)),
                    5 | 6 => Some((CursorShape::Beam, blinks)),
                    _ => Some((self.flags.cursor.unwrap_or_default().0, blinks)),
                };
            }
            DECSTR => self.soft_reset(),
            DA1 if params.first() <= 0 => self.reply(b"\x1b[?1;2c"),
            DA2 if params.first() <= 0 => self.reply(b"\x1b[>0;276;0c"),
            XTVERSION if params.first() <= 0 => {
                self.reply(format!("\x1bP>|{VERSION}\x1b\\").as_bytes());
            }
            DSR => match params.first() {
                5 => self.reply(b"\x1b[0n"),
                6 => self.report_cursor(""),
                _ => {}
            },
            DECDSR => match params.first() {
                6 => self.report_cursor("?"),
                996 => self.report_color_scheme(),
                _ => {}
            },
            DECRQM | DECRQM_PRIVATE => self.report_mode(params.first(), key == DECRQM_PRIVATE),
            KITTY_QUERY => {
                let flags = self.kitty_flags();
                self.reply(format!("\x1b[?{flags}u").as_bytes());
            }
            KITTY_PUSH => {
                let flags = params.first().max(0) as u8;
                self.kitty_push(flags);
            }
            KITTY_POP => self.kitty_pop(count),
            KITTY_SET => {
                let flags = params.first().max(0) as u8;
                let mode = if params.len() >= 2 && params.get(1) != 0 {
                    params.get(1)
                } else {
                    1
                };
                self.kitty_set(flags, mode);
            }
            XTMODKEYS => {
                if params.first() == 4 {
                    if params.len() < 2 {
                        self.flags.modify_other_keys = 0;
                    } else if let mode @ 0..=2 = params.get(1) {
                        self.flags.modify_other_keys = mode as u8;
                    }
                } else if params.len() == 1 && params.first() == 0 {
                    self.flags.modify_other_keys = 0;
                }
            }
            XTQMODKEYS if params.first() == 4 => {
                let mode = self.flags.modify_other_keys;
                self.reply(format!("\x1b[>4;{mode}m").as_bytes());
            }
            _ => {}
        }
    }

    /// NEL.
    fn next_line(&mut self) {
        self.buf.x = 0;
        self.index_down();
    }

    fn report_cursor(&mut self, marker: &str) {
        let (row, col) = (self.buf.y + 1, self.buf.x + 1);
        self.reply(format!("\x1b[{marker}{row};{col}R").as_bytes());
    }

    fn set_mouse(&mut self, mode: Mouse, on: bool) {
        self.mouse = if on { mode } else { Mouse::Off };
    }

    fn set_mouse_encoding(&mut self, encoding: MouseEncoding, on: bool) {
        self.mouse_encoding = if on { encoding } else { MouseEncoding::Bytes };
    }

    /// DECSET and DECRST of one mode.
    fn set_mode(&mut self, mode: i32, on: bool) {
        match mode {
            1 => self.flags.app_cursor = on,
            2 if on => self.charsets = [Some(Charset::Ascii); 4],
            6 => {
                self.flags.origin = on;
                self.set_cursor(0, 0);
            }
            7 => self.flags.autowrap = on,
            9 => self.set_mouse(Mouse::Press, on),
            25 => self.cursor_hidden = !on,
            45 => self.flags.reverse_wrap = on,
            66 => self.flags.app_keypad = on,
            1000 => self.set_mouse(Mouse::Click, on),
            1002 => self.set_mouse(Mouse::Drag, on),
            1003 => self.set_mouse(Mouse::Motion, on),
            1004 => {
                self.flags.focus_reports = on;
                if on {
                    self.reply(focus_report(self.focused.get()));
                }
            }
            1006 => self.set_mouse_encoding(MouseEncoding::Sgr, on),
            1016 => self.set_mouse_encoding(MouseEncoding::SgrPixels, on),
            1048 if on => self.save_cursor(),
            1048 => self.restore_cursor(),
            47 | 1047 | 1049 => {
                if on && mode == 1049 {
                    self.save_cursor();
                }
                self.show_alternate(on);
                if !on && mode == 1049 {
                    self.restore_cursor();
                }
            }
            2004 => self.flags.bracketed_paste = on,
            2026 if !on => self.end_update(),
            2026 if self.update.is_none() => {
                self.updates += 1;
                self.update = Some(self.updates);
                self.update_untouched = true;
            }
            2027 => self.flags.grapheme_clustering = on,
            2031 => self.flags.color_reports = on,
            _ => {}
        }
    }

    /// DECRQM: 0 unknown, 1 set, 2 reset, 3 always set, 4 never set.
    fn report_mode(&mut self, mode: i32, private: bool) {
        let state = |on: bool| if on { 1 } else { 2 };
        let answer = match (private, mode) {
            (false, 2) => 4,
            (false, 4) => state(self.flags.insert),
            (false, 12) => 3,
            (false, 20) => state(self.newline),
            (false, _) => 0,
            (_, 1) => state(self.flags.app_cursor),
            (_, 6) => state(self.flags.origin),
            (_, 7) => state(self.flags.autowrap),
            (_, 8) => 3,
            (_, 9) => state(self.mouse == Mouse::Press),
            (_, 12 | 1048) => 1,
            (_, 25) => state(!self.cursor_hidden),
            (_, 45) => state(self.flags.reverse_wrap),
            (_, 66) => state(self.flags.app_keypad),
            (_, 67 | 1005 | 1015) => 4,
            (_, 1000) => state(self.mouse == Mouse::Click),
            (_, 1002) => state(self.mouse == Mouse::Drag),
            (_, 1003) => state(self.mouse == Mouse::Motion),
            (_, 1004) => state(self.flags.focus_reports),
            (_, 1006) => state(self.mouse_encoding == MouseEncoding::Sgr),
            (_, 1016) => state(self.mouse_encoding == MouseEncoding::SgrPixels),
            (_, 47 | 1047 | 1049) => state(self.alt),
            (_, 2004) => state(self.flags.bracketed_paste),
            (_, 2026) => state(self.update.is_some()),
            (_, 2027) => state(self.flags.grapheme_clustering),
            _ => 0,
        };
        let marker = if private { "?" } else { "" };
        self.reply(format!("\x1b[{marker}{mode};{answer}$y").as_bytes());
    }

    /// OSC 8.
    fn hyperlink(&mut self, text: &str) {
        let Some((params, uri)) = text.split_once(';') else {
            return;
        };
        let params = params.trim();
        if !uri.is_empty() {
            let name = params
                .split(':')
                .find_map(|param| param.strip_prefix("id="));
            self.link = self.links.open(name.filter(|name| !name.is_empty()), uri);
        } else if params.is_empty() {
            self.link = 0;
        }
    }
}
