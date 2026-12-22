// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Colours: the pane's theme, the program's own overrides, and what a style resolves to.

use crate::grid::{
    attr, RgbColor, Style, TermColor, TermGrid, PALETTE_BACKGROUND, PALETTE_CURSOR,
    PALETTE_FOREGROUND, PALETTE_SLOTS,
};

/// 8-bit sRGB colour with straight (not premultiplied) alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn opaque(c: RgbColor) -> Self {
        Self::new(c.r, c.g, c.b, 255)
    }

    /// R in the low byte, as `DRAW.md` uploads it.
    pub const fn packed(self) -> u32 {
        u32::from_le_bytes([self.r, self.g, self.b, self.a])
    }

    /// `self` drawn over `below`.
    pub fn over(self, below: Self) -> Self {
        let (sa, ba) = (self.a as u32, below.a as u32);
        // Coverage in units of 1/255^2.
        let (top, rest) = (sa * 255, ba * (255 - sa));
        let total = top + rest;
        if total == 0 {
            return Self::TRANSPARENT;
        }
        let mix = |s: u8, b: u8| ((s as u32 * top + b as u32 * rest + total / 2) / total) as u8;
        Self {
            r: mix(self.r, below.r),
            g: mix(self.g, below.g),
            b: mix(self.b, below.b),
            a: ((total + 127) / 255) as u8,
        }
    }
}

/// Every colour a pane draws with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub ansi: [RgbColor; 16],
    pub foreground: RgbColor,
    pub background: Rgba,
    pub cursor: RgbColor,
    /// Text under a block cursor; `None` uses the background.
    pub cursor_text: Option<RgbColor>,
    pub selection: Rgba,
    /// `None` keeps the text's own colour.
    pub selection_text: Option<RgbColor>,
    pub search_match: Rgba,
    pub active_search_match: Rgba,
    /// Bold text in ANSI colours 0 to 7 uses 8 to 15, xterm.js's default.
    pub bold_is_bright: bool,
}

impl Theme {
    /// GitHub Dark, the pane's look before a host sets its own.
    pub const GITHUB_DARK: Self = Self {
        ansi: [
            RgbColor::new(0x48, 0x4f, 0x58),
            RgbColor::new(0xff, 0x7b, 0x72),
            RgbColor::new(0x3f, 0xb9, 0x50),
            RgbColor::new(0xd2, 0x99, 0x22),
            RgbColor::new(0x58, 0xa6, 0xff),
            RgbColor::new(0xbc, 0x8c, 0xff),
            RgbColor::new(0x39, 0xc5, 0xcf),
            RgbColor::new(0xb1, 0xba, 0xc4),
            RgbColor::new(0x6e, 0x76, 0x81),
            RgbColor::new(0xff, 0xa1, 0x98),
            RgbColor::new(0x56, 0xd3, 0x64),
            RgbColor::new(0xe3, 0xb3, 0x41),
            RgbColor::new(0x79, 0xc0, 0xff),
            RgbColor::new(0xd2, 0xa8, 0xff),
            RgbColor::new(0x56, 0xd4, 0xdd),
            RgbColor::new(0xf0, 0xf6, 0xfc),
        ],
        foreground: RgbColor::new(0xe6, 0xed, 0xf3),
        background: Rgba::new(0x0d, 0x11, 0x17, 0xff),
        cursor: RgbColor::new(0x58, 0xa6, 0xff),
        cursor_text: None,
        selection: Rgba::new(0x26, 0x4f, 0x78, 0xff),
        selection_text: None,
        search_match: Rgba::new(0xe3, 0xb3, 0x41, 0x66),
        active_search_match: Rgba::new(0xe3, 0xb3, 0x41, 0xcc),
        bold_is_bright: false,
    };
}

impl Default for Theme {
    fn default() -> Self {
        Self::GITHUB_DARK
    }
}

const fn cube_channel(v: u8) -> u8 {
    if v == 0 {
        0
    } else {
        55 + v * 40
    }
}

/// xterm's fixed colours 16 to 255.
const fn cube_or_gray(idx: u8) -> RgbColor {
    if idx < 232 {
        let cube = idx - 16;
        RgbColor::new(
            cube_channel(cube / 36),
            cube_channel((cube % 36) / 6),
            cube_channel(cube % 6),
        )
    } else {
        let gray = 8 + (idx - 232) * 10;
        RgbColor::new(gray, gray, gray)
    }
}

impl Theme {
    /// Every colour slot before a program changes any: what a query is answered with.
    pub fn colors(&self) -> [RgbColor; PALETTE_SLOTS] {
        let bg = self.background;
        std::array::from_fn(|slot| match slot {
            0..=15 => self.ansi[slot],
            16..=255 => cube_or_gray(slot as u8),
            PALETTE_FOREGROUND => self.foreground,
            PALETTE_BACKGROUND => RgbColor::new(bg.r, bg.g, bg.b),
            _ => self.cursor,
        })
    }
}

/// What a style draws as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedStyle {
    pub fg: RgbColor,
    /// `None`: the pane's own background shows.
    pub bg: Option<RgbColor>,
    pub underline: RgbColor,
}

/// A theme with the program's OSC 4/10/11/12 overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    colors: [RgbColor; PALETTE_SLOTS],
    bold_is_bright: bool,
}

impl Palette {
    pub fn new<G: TermGrid>(theme: &Theme, grid: &G) -> Self {
        let base = theme.colors();
        Self {
            colors: std::array::from_fn(|slot| grid.palette_override(slot).unwrap_or(base[slot])),
            bold_is_bright: theme.bold_is_bright,
        }
    }

    pub fn foreground(&self) -> RgbColor {
        self.colors[PALETTE_FOREGROUND]
    }

    pub fn background(&self) -> RgbColor {
        self.colors[PALETTE_BACKGROUND]
    }

    pub fn cursor(&self) -> RgbColor {
        self.colors[PALETTE_CURSOR]
    }

    fn color(&self, color: TermColor, default_slot: usize) -> RgbColor {
        match color {
            TermColor::Default => self.colors[default_slot],
            TermColor::Indexed(i) => self.colors[i as usize],
            TermColor::Rgb(rgb) => rgb,
        }
    }

    /// Applies bold-as-bright, dim, inverse and invisible, in that order.
    pub fn resolve(&self, style: &Style) -> ResolvedStyle {
        let has = |bit: u16| style.attrs & bit != 0;
        let fg = match style.fg {
            TermColor::Indexed(i @ 0..=7) if self.bold_is_bright && has(attr::BOLD) => {
                self.colors[i as usize + 8]
            }
            other => self.color(other, PALETTE_FOREGROUND),
        };
        let mut fg = if has(attr::DIM) { fg.dimmed() } else { fg };
        let mut bg = match style.bg {
            TermColor::Default => None,
            other => Some(self.color(other, PALETTE_BACKGROUND)),
        };
        if has(attr::INVERSE) {
            let under = bg.unwrap_or(self.background());
            bg = Some(fg);
            fg = under;
        }
        if has(attr::HIDDEN) {
            fg = bg.unwrap_or(self.background());
        }
        ResolvedStyle {
            fg,
            bg,
            underline: style
                .underline
                .map_or(fg, |c| self.color(c, PALETTE_FOREGROUND)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_composites_straight_alpha() {
        let red = Rgba::new(255, 0, 0, 255);
        let half_blue = Rgba::new(0, 0, 255, 128);
        assert_eq!(half_blue.over(Rgba::TRANSPARENT), half_blue);
        assert_eq!(red.over(half_blue), red);
        assert_eq!(half_blue.over(red), Rgba::new(127, 0, 128, 255));
        assert_eq!(Rgba::TRANSPARENT.over(Rgba::TRANSPARENT), Rgba::TRANSPARENT);
    }

    #[test]
    fn packed_puts_red_in_the_low_byte() {
        assert_eq!(Rgba::new(1, 2, 3, 4).packed(), 0x0403_0201);
    }
}
