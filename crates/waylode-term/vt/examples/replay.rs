// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The engine's half of `tests/differential.ts`: runs the cases on standard input and writes what
//! each left behind, in the words the other half uses for xterm.js. It sees only the public API.

use std::error::Error;
use std::fmt::Write as _;
use std::io::{Read, Write as _};

use waylode_term_core::grid::{RowBuf, TermColor, TermGrid, attr};
use waylode_term_vt::{Event, Mods, MouseEvent, MouseKind, Terminal};

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> &'a [u8] {
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        taken
    }

    fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }

    fn u16(&mut self) -> usize {
        usize::from(u16::from_le_bytes([self.u8(), self.u8()]))
    }
}

fn color(color: TermColor) -> String {
    match color {
        TermColor::Default => "-".to_owned(),
        TermColor::Indexed(index) => index.to_string(),
        TermColor::Rgb(c) => format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
    }
}

/// Bytes with everything but printable ASCII escaped.
fn escaped(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = match byte {
            0x20..0x7f => write!(out, "{}", *byte as char),
            _ => write!(out, "<{byte:02x}>"),
        };
        out
    })
}

fn row(term: &Terminal, line: i32, buf: &mut RowBuf, out: &mut String) {
    let index = (line + term.history_rows() as i32) as usize;
    let (mut text, mut cells) = (String::new(), Vec::new());
    let wrapped = term.row_text(index, false, &mut text, &mut cells) == Some(true);
    out.push(if wrapped { '+' } else { ' ' });
    let mut links = vec![String::new(); term.columns()];
    term.link_spans(index, |from, to, _, uri| {
        links[from..to].fill(uri.to_owned())
    });
    term.read_row(line, buf);
    let mut last = String::new();
    for (cell, link) in buf.cells.iter().zip(&links) {
        let style = buf.style(*cell);
        let mut look = format!("{}/{}/{:x}", color(style.fg), color(style.bg), style.attrs);
        if style.attrs & attr::ANY_UNDERLINE != 0 {
            look += &format!("/{}", color(style.underline.unwrap_or(TermColor::Default)));
        }
        look += link;
        if look != last {
            let _ = write!(out, "{{{look}}}");
            last = look;
        }
        if cell.is_wide_tail() {
            out.push('<');
            continue;
        }
        if cell.is_wide() {
            out.push('>');
        }
        let (base, marks) = buf.text(*cell);
        out.push(base);
        out.extend(marks);
    }
    // The text without its end shows which blanks were printed.
    let _ = writeln!(out, "|{text}|");
}

fn text<'a>(input: &mut Input<'a>) -> Result<&'a str, Box<dyn Error>> {
    let len = input.u16();
    Ok(std::str::from_utf8(input.take(len))?)
}

fn mouse(input: &mut Input<'_>) -> MouseEvent {
    use MouseKind::{Down, Move, Up, WheelDown, WheelUp};
    MouseEvent {
        kind: [Down, Up, Move, WheelUp, WheelDown][usize::from(input.u8())],
        button: input.u8(),
        col: input.u16(),
        row: input.u16(),
        x: input.u16() as u32,
        y: input.u16() as u32,
        mods: Mods(input.u8()),
    }
}

fn run(input: &mut Input<'_>) -> Result<String, Box<dyn Error>> {
    let (cols, rows, history) = (input.u16(), input.u16(), input.u16());
    let mut term = Terminal::new(cols, rows, history);
    let mut log = String::new();
    let mut anchors = Vec::new();
    // What xterm did not lose count of: its rows, and where its markers are.
    let known = input.u8();
    let (numbered, anchored) = (known & 1 != 0, known & 2 != 0);
    for _ in 0..input.u16() {
        match input.u8() {
            0 => {
                let piece = input.u8();
                let len = input.u16();
                let bytes = input.take(len);
                let pieces = if piece == 0 {
                    len.max(1)
                } else {
                    usize::from(piece)
                };
                for bytes in bytes.chunks(pieces) {
                    term.feed(bytes);
                }
            }
            1 => {
                let (cols, rows) = (input.u16(), input.u16());
                term.resize(cols, rows);
            }
            2 => term.clear(),
            3 => {
                let options = input.u8();
                let query = text(input)?;
                let found = term.find(
                    query,
                    options & 1 != 0,
                    options & 2 != 0,
                    false,
                    false,
                    false,
                );
                write!(log, "found {} of {}", found.index, found.count)?;
                if let Some((row, col, last_row, end)) = found.range {
                    write!(log, " at {row} {col} to {last_row} {end}")?;
                }
                log.push('|');
            }
            4 => {
                let (key, code) = (text(input)?, text(input)?);
                let (mods, meta_is_alt) = (Mods(input.u8()), input.u8() != 0);
                let mut out = Vec::new();
                term.key(key, code, mods, meta_is_alt, &mut out);
                write!(log, "sent {}|", escaped(&out))?;
            }
            5 => {
                let mut out = Vec::new();
                term.mouse(mouse(input), &mut out);
                write!(log, "sent {}|", escaped(&out))?;
            }
            6 => {
                let mut out = Vec::new();
                term.paste(text(input)?, &mut out);
                write!(log, "sent {}|", escaped(&out))?;
            }
            _ => {
                // From here on the terminal is the one its own output restores.
                let bytes = term.serialize();
                term = Terminal::new(term.columns(), term.screen_rows(), history);
                term.feed(&bytes);
                term.drain_events(|_| ());
            }
        }
        // As the page does, once in a while.
        term.drain_events(|event| {
            let _ = match event {
                Event::Reply(bytes) => write!(log, "reply {}|", escaped(bytes)),
                Event::Osc {
                    code,
                    payload,
                    anchor,
                    row,
                } => {
                    if anchor != 0 {
                        anchors.push(anchor);
                    }
                    let row = if numbered { row as i64 } else { -1 };
                    write!(log, "osc {code} {} {row}|", escaped(payload))
                }
                Event::Title(title) => write!(log, "title {}|", escaped(title.as_bytes())),
                Event::Bell | Event::Anchor { .. } => Ok(()),
            };
        });
    }
    let mut out = log.replace("|reply ", "");
    let modes = term.modes();
    let cursor = term.cursor();
    let evicted = if numbered { term.evicted() as i64 } else { -1 };
    let _ = writeln!(
        out,
        "\ncursor {} {} {:?} {} {} history {} evicted {evicted} alt {} {:?}",
        cursor.col,
        cursor.line,
        cursor.shape,
        cursor.blinking,
        cursor.visible,
        term.history_rows(),
        term.alt_screen(),
        modes,
    );
    for anchor in anchors.into_iter().filter(|_| anchored) {
        let index = term
            .anchor_row(anchor)
            .map_or(-1, |row| (row - term.evicted()) as i64);
        let _ = write!(out, "{index} ");
    }
    out.push('\n');
    let mut buf = RowBuf::default();
    for line in -(term.history_rows() as i32)..term.screen_rows() as i32 {
        row(&term, line, &mut buf, &mut out);
    }
    if term.alt_screen() {
        let (mut text, mut cells) = (String::new(), Vec::new());
        for index in 0.. {
            text.clear();
            cells.clear();
            let Some(wrapped) = term.row_text(index, true, &mut text, &mut cells) else {
                break;
            };
            let _ = writeln!(out, "{}{text}", if wrapped { '+' } else { ' ' });
        }
    }
    Ok(out)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes)?;
    let mut input = Input(&bytes);
    let mut out = Vec::new();
    while !input.0.is_empty() {
        let text = run(&mut input)?;
        out.extend(u32::try_from(text.len())?.to_le_bytes());
        out.extend(text.bytes());
    }
    std::io::stdout().write_all(&out)?;
    Ok(())
}
