// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
//
// The braille dot placement, the Powerline shapes and the dash rhythm follow
// @xterm/addon-webgl `customGlyphs` (MIT):
// Copyright (c) 2021 The xterm.js authors. All rights reserved.

//! Coverage masks for the characters a terminal has to draw itself, because
//! font glyphs leave seams between cells.
//!
//! [`mask`] fills one atlas slot (see `waylode-term-core/DRAW.md`, "Atlas").
//! All ink stays inside the cell box of the slot.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod blocks;
mod boxdraw;
mod canvas;
mod vector;

#[cfg(test)]
mod tests;

use canvas::Canvas;

/// Largest accepted cell width or height, in device pixels.
pub const MAX_CELL: u32 = 512;

/// The shape of an atlas slot for one cell size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotGeometry {
    /// Columns left of (and right of) the cell: `ceil(cell_w / 2)`.
    pub pad_x: u32,
    /// Rows above (and below) the cell.
    pub pad_y: u32,
    /// Slot width: `2 * cell_w + 2 * pad_x`.
    pub slot_w: u32,
    /// Slot height: `cell_h + 2 * pad_y`.
    pub slot_h: u32,
}

impl SlotGeometry {
    /// `None` unless both cell sides are in `1..=MAX_CELL`.
    pub fn new(cell_w: u32, cell_h: u32) -> Option<Self> {
        let valid = 1..=MAX_CELL;
        if !valid.contains(&cell_w) || !valid.contains(&cell_h) {
            return None;
        }
        let pad_x = cell_w.div_ceil(2);
        let pad_y = 2;
        Some(Self {
            pad_x,
            pad_y,
            slot_w: 2 * cell_w + 2 * pad_x,
            slot_h: cell_h + 2 * pad_y,
        })
    }

    /// Byte length of one slot mask.
    #[expect(clippy::len_without_is_empty, reason = "a slot is never empty")]
    pub fn len(&self) -> usize {
        self.slot_w as usize * self.slot_h as usize
    }
}

#[derive(Debug, Clone, Copy)]
enum Glyph {
    Box(u32),
    Block(u32),
    Braille(u8),
    Powerline(u32),
    Sextant(u32),
}

fn classify(ch: char) -> Option<Glyph> {
    let code = u32::from(ch);
    match code {
        0x2500..=0x257F => Some(Glyph::Box(code - 0x2500)),
        0x2580..=0x259F => Some(Glyph::Block(code)),
        0x2800..=0x28FF => Some(Glyph::Braille((code - 0x2800) as u8)),
        0xE0B0..=0xE0BF => Some(Glyph::Powerline(code)),
        0x1FB00..=0x1FB3B => Some(Glyph::Sextant(code - 0x1FB00)),
        _ => None,
    }
}

/// Writes the 8-bit coverage of `ch` into `out`, a row-major slot of exactly
/// [`SlotGeometry::len`] bytes. The whole slot is overwritten.
///
/// Returns `false`, leaving `out` untouched, for a character this crate does
/// not draw, a cell side outside `1..=MAX_CELL`, or a wrong `out` length.
pub fn mask(ch: char, cell_w: u32, cell_h: u32, out: &mut [u8]) -> bool {
    let (Some(glyph), Some(geometry)) = (classify(ch), SlotGeometry::new(cell_w, cell_h)) else {
        return false;
    };
    if out.len() != geometry.len() {
        return false;
    }
    out.fill(0);
    let mut canvas = Canvas::new(out, geometry, cell_w, cell_h);
    match glyph {
        Glyph::Box(index) => boxdraw::draw(&mut canvas, index),
        Glyph::Block(code) => blocks::draw_block(&mut canvas, code),
        Glyph::Braille(dots) => vector::draw_braille(&mut canvas, dots),
        Glyph::Powerline(code) => vector::draw_powerline(&mut canvas, code),
        Glyph::Sextant(index) => blocks::draw_sextant(&mut canvas, index),
    }
    true
}
