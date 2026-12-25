// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Colours the program sets and asks for: OSC 4, 10, 11, 12, 104 and the colour scheme reports.

use waylode_term_core::grid::{PALETTE_BACKGROUND, PALETTE_FOREGROUND, PALETTE_SLOTS, RgbColor};

use crate::screen::Screen;

/// An X11 colour as xterm.js reads it: `rgb:r/g/b` with one to four digits each, or `#` and three,
/// six, nine or twelve digits.
fn parse(spec: &str) -> Option<RgbColor> {
    let hex = |digits: &str| -> Option<u32> {
        let valid =
            (1..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_hexdigit());
        valid.then(|| u32::from_str_radix(digits, 16).ok())?
    };
    let spec = spec.to_ascii_lowercase();
    let channels: [u32; 3] = if let Some(spec) = spec.strip_prefix("rgb:") {
        let parts: Vec<&str> = spec.split('/').collect();
        let [r, g, b] = <[&str; 3]>::try_from(parts).ok()?;
        if r.len() != g.len() || g.len() != b.len() {
            return None;
        }
        let most = (1 << (4 * r.len() as u32)) - 1;
        let scale = |digits| Some((hex(digits)? * 510 + most) / (2 * most));
        [scale(r)?, scale(g)?, scale(b)?]
    } else {
        let digits = spec.strip_prefix('#')?;
        if !digits.is_ascii() || !matches!(digits.len(), 3 | 6 | 9 | 12) {
            return None;
        }
        let len = digits.len() / 3;
        let channel = |i: usize| -> Option<u32> {
            let value = hex(&digits[i * len..(i + 1) * len])?;
            Some(match len {
                1 => value << 4,
                2 => value,
                3 => value >> 4,
                _ => value >> 8,
            })
        };
        [channel(0)?, channel(1)?, channel(2)?]
    };
    Some(RgbColor::new(
        channels[0] as u8,
        channels[1] as u8,
        channels[2] as u8,
    ))
}

/// WCAG relative luminance.
fn luminance(color: RgbColor) -> f64 {
    let linear = |channel: u8| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    linear(color.r) * 0.2126 + linear(color.g) * 0.7152 + linear(color.b) * 0.0722
}

impl Screen {
    fn color(&self, slot: usize) -> Option<RgbColor> {
        self.base
            .as_ref()
            .map(|base| self.palette[slot].unwrap_or(base[slot]))
    }

    /// Answers a colour query; silent until the host said what the theme's colours are.
    fn report_color(&mut self, slot: usize) {
        let Some(c) = self.color(slot) else { return };
        let name = match slot {
            0..256 => format!("4;{slot}"),
            _ => (slot - 256 + 10).to_string(),
        };
        let (r, g, b) = (c.r, c.g, c.b);
        let reply = format!("\x1b]{name};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\");
        self.reply(reply.as_bytes());
    }

    fn set_or_report(&mut self, slot: usize, spec: &str) {
        if spec == "?" {
            self.report_color(slot);
        } else if let Some(color) = parse(spec) {
            self.palette[slot] = Some(color);
        }
    }

    pub(crate) fn set_indexed_colors(&mut self, text: &str) {
        let mut parts = text.split(';');
        while let (Some(index), Some(spec)) = (parts.next(), parts.next()) {
            if let Some(slot) = parse_index(index) {
                self.set_or_report(slot, spec);
            }
        }
    }

    /// OSC 10 to 12, where further values go to the next colours.
    pub(crate) fn set_special_colors(&mut self, first: usize, text: &str) {
        for (slot, spec) in (256 + first..PALETTE_SLOTS).zip(text.split(';')) {
            self.set_or_report(slot, spec);
        }
    }

    pub(crate) fn reset_indexed_colors(&mut self, text: &str) {
        if text.is_empty() {
            self.palette[..256].fill(None);
        }
        for slot in text.split(';').filter_map(parse_index) {
            self.palette[slot] = None;
        }
    }

    /// `CSI ? 997 ; 1 n` for a dark scheme, 2 for a light one.
    pub(crate) fn report_color_scheme(&mut self) {
        if let Some(dark) = self.is_dark() {
            self.reply(if dark {
                b"\x1b[?997;1n"
            } else {
                b"\x1b[?997;2n"
            });
        }
    }

    fn is_dark(&self) -> Option<bool> {
        let (fg, bg) = (
            self.color(PALETTE_FOREGROUND)?,
            self.color(PALETTE_BACKGROUND)?,
        );
        Some(luminance(bg) < luminance(fg))
    }

    pub(crate) fn set_base_colors(&mut self, colors: &[RgbColor; PALETTE_SLOTS]) {
        if self.base.as_deref() == Some(colors) {
            return;
        }
        let known = self.base.is_some();
        self.base = Some(Box::new(*colors));
        if known && self.flags.color_reports {
            self.report_color_scheme();
        }
    }
}

fn parse_index(text: &str) -> Option<usize> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    text.parse().ok().filter(|index| digits && *index < 256)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_read_as_in_xterm() {
        let cases = [
            ("rgb:f/8/0", Some((255, 136, 0))),
            ("RGB:FF/80/00", Some((255, 128, 0))),
            ("rgb:fff/800/001", Some((255, 128, 0))),
            ("rgb:ffff/8000/0080", Some((255, 128, 0))),
            ("#f80", Some((0xf0, 0x80, 0))),
            ("#ff8001", Some((255, 128, 1))),
            ("#fff800001", Some((255, 128, 0))),
            ("#ffff80000100", Some((255, 128, 1))),
            ("rgb:ff/8/0", None),
            ("rgb:ff/80", None),
            ("rgb:ff/80/0g", None),
            ("rgb:+f/80/00", None),
            ("#ff80", None),
            ("#éa", None),
            ("red", None),
            ("", None),
        ];
        for (spec, expected) in cases {
            let expected = expected.map(|(r, g, b)| RgbColor::new(r, g, b));
            assert_eq!(parse(spec), expected, "{spec}");
        }
    }
}
