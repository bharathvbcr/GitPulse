// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! SGR: colours and attributes of what is printed next.

use waylode_term_core::grid::{RgbColor, TermColor};

use crate::cell::{Style, attrs};
use crate::parser::Params;

/// Colour parameters in the shape `kind; space; a; b; c`, whatever way they were written.
fn color(kind: i32, [a, b, c]: [i32; 3]) -> Option<TermColor> {
    match kind {
        2 => Some(TermColor::Rgb(RgbColor::new(a as u8, b as u8, c as u8))),
        5 => Some(TermColor::Indexed(a as u8)),
        _ => None,
    }
}

fn set_color(pen: &mut Style, which: i32, color: Option<TermColor>) {
    match (which, color) {
        (38, Some(color)) => pen.set_fg(color),
        (48, Some(color)) => pen.set_bg(color),
        (_, Some(color)) => pen.set_underline_color(color),
        _ => {}
    }
}

/// Reads the colour whose 38, 48 or 58 is parameter `at`, and returns how many parameters after it
/// belong to it. It may be written with semicolons, with colons, with colons and a colour space, or
/// with a mix of them; this is xterm.js's `_extractColor`.
fn extended_color(pen: &mut Style, params: &Params, at: usize) -> usize {
    // which, kind, colour space (-1 while absent), a, b, c
    let mut parts = [0, 0, -1, 0, 0, 0];
    let (mut space, mut used) = (0, 0);
    loop {
        parts[used + space] = params.get(at + used);
        let subs = params.subs(at + used);
        if !subs.is_empty() {
            for (i, &sub) in subs.iter().enumerate() {
                if parts[1] == 5 {
                    space = 1;
                }
                if let Some(part) = parts.get_mut(used + i + 1 + space) {
                    *part = sub;
                }
                if i + 1 + used + 1 + space >= parts.len() {
                    break;
                }
            }
            break;
        }
        if parts[1] == 5 && used + space >= 2 || parts[1] == 2 && used + space >= 5 {
            break;
        }
        if parts[1] != 0 {
            space = 1;
        }
        used += 1;
        if at + used >= params.len() || used + space >= parts.len() {
            break;
        }
    }
    let [which, kind, _, channels @ ..] = parts;
    set_color(pen, which, color(kind, channels.map(|c| c.max(0))));
    used
}

pub(crate) fn apply(pen: &mut Style, params: &Params) {
    let values = params.values();
    if params.is_flat() {
        // What syntax highlighting sends most.
        match *values {
            [0] => return *pen = Style::DEFAULT,
            [which @ (38 | 48 | 58), 2, r, g, b] => {
                return set_color(pen, which, color(2, [r, g, b]));
            }
            [which @ (38 | 48 | 58), 5, index] => {
                return set_color(pen, which, color(5, [index, 0, 0]));
            }
            _ => {}
        }
    }
    let mut at = 0;
    while let Some(&value) = values.get(at) {
        match value {
            0 => *pen = Style::DEFAULT,
            1 => pen.set_attrs(attrs::BOLD, true),
            2 => pen.set_attrs(attrs::DIM, true),
            3 => pen.set_attrs(attrs::ITALIC, true),
            4 => pen.set_underline(match params.subs(at).first() {
                Some(&kind @ 0..=5) => kind as u32,
                _ => 1,
            }),
            5 => pen.set_attrs(attrs::BLINK, true),
            7 => pen.set_attrs(attrs::INVERSE, true),
            8 => pen.set_attrs(attrs::HIDDEN, true),
            9 => pen.set_attrs(attrs::STRIKE, true),
            21 => pen.set_underline(2),
            22 => pen.set_attrs(attrs::BOLD | attrs::DIM, false),
            23 => pen.set_attrs(attrs::ITALIC, false),
            24 => pen.set_underline(0),
            25 => pen.set_attrs(attrs::BLINK, false),
            27 => pen.set_attrs(attrs::INVERSE, false),
            28 => pen.set_attrs(attrs::HIDDEN, false),
            29 => pen.set_attrs(attrs::STRIKE, false),
            30..=37 => pen.set_fg(TermColor::Indexed(value as u8 - 30)),
            38 | 48 | 58 => at += extended_color(pen, params, at),
            39 => pen.set_fg(TermColor::Default),
            40..=47 => pen.set_bg(TermColor::Indexed(value as u8 - 40)),
            49 => pen.set_bg(TermColor::Default),
            53 => pen.set_attrs(attrs::OVERLINE, true),
            55 => pen.set_attrs(attrs::OVERLINE, false),
            // xterm.js makes the underline white here; the default is meant.
            59 => pen.set_underline_color(TermColor::Default),
            90..=97 => pen.set_fg(TermColor::Indexed(value as u8 - 90 + 8)),
            100..=107 => pen.set_bg(TermColor::Indexed(value as u8 - 100 + 8)),
            221 => pen.set_attrs(attrs::BOLD, false),
            222 => pen.set_attrs(attrs::DIM, false),
            _ => {}
        }
        at += 1;
    }
}
