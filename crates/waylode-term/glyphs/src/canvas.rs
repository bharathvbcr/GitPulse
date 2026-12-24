// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The cell-local writer: nothing drawn through it can leave the cell box.

use std::ops::Range;

use crate::SlotGeometry;

pub(crate) struct Canvas<'a> {
    out: &'a mut [u8],
    stride: usize,
    origin: usize,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

impl<'a> Canvas<'a> {
    pub(crate) fn new(out: &'a mut [u8], geometry: SlotGeometry, w: u32, h: u32) -> Self {
        let stride = geometry.slot_w as usize;
        let origin = geometry.pad_y as usize * stride + geometry.pad_x as usize;
        Self {
            out,
            stride,
            origin,
            w,
            h,
        }
    }

    /// Raises a cell pixel to at least `coverage`; outside the cell is ignored.
    pub(crate) fn put(&mut self, x: u32, y: u32, coverage: u8) {
        if x < self.w && y < self.h {
            let at = self.origin + y as usize * self.stride + x as usize;
            self.out[at] = self.out[at].max(coverage);
        }
    }

    pub(crate) fn rect(&mut self, xs: Range<u32>, ys: Range<u32>, coverage: u8) {
        for y in ys.start..ys.end.min(self.h) {
            for x in xs.start..xs.end.min(self.w) {
                self.put(x, y, coverage);
            }
        }
    }

    /// Calls `coverage` with every pixel's top-left corner; the result is `0.0..=1.0`.
    pub(crate) fn shade(&mut self, mut coverage: impl FnMut(f64, f64) -> f64) {
        for y in 0..self.h {
            for x in 0..self.w {
                let c = coverage(f64::from(x), f64::from(y)).clamp(0.0, 1.0);
                self.put(x, y, (c * 255.0).round() as u8);
            }
        }
    }

    /// Stroke thickness of a light line.
    pub(crate) fn light(&self) -> u32 {
        ((self.h + 8) / 16).max(1)
    }
}

/// The pixels a centred band of `thickness` occupies along a side of `len`.
pub(crate) fn span(len: u32, thickness: u32) -> Range<u32> {
    let start = len.saturating_sub(thickness) / 2;
    start..(start + thickness).min(len)
}

/// Boundary `i` of `n` equal parts of `len`, rounded to the nearest pixel.
/// Every block shape is built from these, so neighbouring parts tile exactly.
pub(crate) fn edge(i: u32, n: u32, len: u32) -> u32 {
    (2 * i * len + n) / (2 * n)
}
