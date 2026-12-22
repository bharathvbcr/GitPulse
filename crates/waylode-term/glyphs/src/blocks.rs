// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Block elements U+2580-259F and sextants U+1FB00-1FB3B: integer rectangles.

use crate::canvas::{edge, Canvas};

const UPPER_LEFT: u8 = 1;
const UPPER_RIGHT: u8 = 2;
const LOWER_LEFT: u8 = 4;
const LOWER_RIGHT: u8 = 8;

pub(crate) fn draw_block(canvas: &mut Canvas<'_>, code: u32) {
    let (w, h) = (canvas.w, canvas.h);
    match code {
        0x2580 => canvas.rect(0..w, 0..edge(4, 8, h), 255),
        // Lower one eighth .. full block.
        0x2581..=0x2588 => canvas.rect(0..w, edge(0x2588 - code, 8, h)..h, 255),
        // Left seven eighths .. left one eighth.
        0x2589..=0x258F => canvas.rect(0..edge(0x2590 - code, 8, w), 0..h, 255),
        0x2590 => canvas.rect(edge(4, 8, w)..w, 0..h, 255),
        0x2591 => canvas.rect(0..w, 0..h, 64),
        0x2592 => canvas.rect(0..w, 0..h, 128),
        0x2593 => canvas.rect(0..w, 0..h, 191),
        0x2594 => canvas.rect(0..w, 0..edge(1, 8, h), 255),
        0x2595 => canvas.rect(edge(7, 8, w)..w, 0..h, 255),
        0x2596 => quadrants(canvas, LOWER_LEFT),
        0x2597 => quadrants(canvas, LOWER_RIGHT),
        0x2598 => quadrants(canvas, UPPER_LEFT),
        0x2599 => quadrants(canvas, UPPER_LEFT | LOWER_LEFT | LOWER_RIGHT),
        0x259A => quadrants(canvas, UPPER_LEFT | LOWER_RIGHT),
        0x259B => quadrants(canvas, UPPER_LEFT | UPPER_RIGHT | LOWER_LEFT),
        0x259C => quadrants(canvas, UPPER_LEFT | UPPER_RIGHT | LOWER_RIGHT),
        0x259D => quadrants(canvas, UPPER_RIGHT),
        0x259E => quadrants(canvas, UPPER_RIGHT | LOWER_LEFT),
        0x259F => quadrants(canvas, UPPER_RIGHT | LOWER_LEFT | LOWER_RIGHT),
        _ => {}
    }
}

fn quadrants(canvas: &mut Canvas<'_>, set: u8) {
    let (w, h) = (canvas.w, canvas.h);
    let (x, y) = (edge(1, 2, w), edge(1, 2, h));
    for (bit, xs, ys) in [
        (UPPER_LEFT, 0..x, 0..y),
        (UPPER_RIGHT, x..w, 0..y),
        (LOWER_LEFT, 0..x, y..h),
        (LOWER_RIGHT, x..w, y..h),
    ] {
        if set & bit != 0 {
            canvas.rect(xs, ys, 255);
        }
    }
}

/// The six-bit pattern of sextant `index` (from U+1FB00). Unicode leaves out
/// the patterns that already exist as blocks: empty, left half, right half, full.
pub(crate) fn sextant_pattern(index: u32) -> u32 {
    let mut pattern = index + 1;
    if pattern >= 0b01_0101 {
        pattern += 1;
    }
    if pattern >= 0b10_1010 {
        pattern += 1;
    }
    pattern
}

pub(crate) fn draw_sextant(canvas: &mut Canvas<'_>, index: u32) {
    let (w, h) = (canvas.w, canvas.h);
    let pattern = sextant_pattern(index);
    let mid = edge(1, 2, w);
    for bit in 0..6 {
        if pattern & (1 << bit) != 0 {
            let xs = if bit % 2 == 0 { 0..mid } else { mid..w };
            let row = bit / 2;
            canvas.rect(xs, edge(row, 3, h)..edge(row + 1, 3, h), 255);
        }
    }
}
