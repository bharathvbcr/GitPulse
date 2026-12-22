// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Prints characters as ASCII art.
//!
//! `cargo run --example glyph -- [WxH] <char | hex code point | hexA-hexB>...`
//! Characters of a range are printed side by side, eight to a row.

use std::process::ExitCode;

use waylode_term_glyphs::{mask, SlotGeometry};

const RAMP: &[u8] = b" .:-=+*%#@";

fn cell(ch: char, w: u32, h: u32) -> Option<Vec<String>> {
    let geometry = SlotGeometry::new(w, h)?;
    let mut out = vec![0; geometry.len()];
    if !mask(ch, w, h, &mut out) {
        return None;
    }
    Some(
        out.chunks(geometry.slot_w as usize)
            .skip(geometry.pad_y as usize)
            .take(h as usize)
            .map(|row| {
                row[geometry.pad_x as usize..][..w as usize]
                    .iter()
                    .map(|&c| char::from(RAMP[(usize::from(c) * (RAMP.len() - 1) + 127) / 255]))
                    .collect()
            })
            .collect(),
    )
}

fn parse(arg: &str) -> Vec<char> {
    let mut chars = arg.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        return vec![only];
    }
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    let (from, to) = arg.split_once('-').unwrap_or((arg, arg));
    match (hex(from), hex(to)) {
        (Some(a), Some(b)) => (a..=b).filter_map(char::from_u32).collect(),
        _ => Vec::new(),
    }
}

fn main() -> ExitCode {
    let (mut w, mut h) = (9, 18);
    let mut chars = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg
            .split_once('x')
            .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        {
            Some(size) => (w, h) = size,
            None => chars.extend(parse(&arg)),
        }
    }
    if chars.is_empty() {
        eprintln!("usage: glyph [WxH] <char | hex | hexA-hexB>...");
        return ExitCode::FAILURE;
    }
    for group in chars.chunks(8) {
        let mut lines = vec![String::new(); h.min(512) as usize + 1];
        for &ch in group {
            let Some(rows) = cell(ch, w, h) else {
                eprintln!("U+{:04X} at {w}x{h} is not drawn", u32::from(ch));
                return ExitCode::FAILURE;
            };
            lines[0].push_str(&format!(
                "{:<width$} ",
                format!("{:04X}", u32::from(ch)),
                width = w as usize + 2
            ));
            for (line, row) in lines[1..].iter_mut().zip(rows) {
                line.push_str(&format!("|{row}| "));
            }
        }
        println!("{}\n", lines.join("\n"));
    }
    ExitCode::SUCCESS
}
