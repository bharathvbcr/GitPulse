// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The diff minimap: where the changes are, and where you are.
//!
//! Takes the tones of the list actually being drawn, so ticks and clicks are
//! in that list's coordinates.

use super::row_model::Tone;

/// How many buckets the strip is divided into.
pub const MAX_TICKS: usize = 160;

/// The smallest mark still visible on a 400px strip, in percent.
pub const MIN_TICK_PCT: f64 = 0.9;

/// One coloured mark.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tick {
    pub top_pct: f64,
    pub height_pct: f64,
    pub tone: Tone,
}

/// Buckets `tones` into ticks. A bucket with both additions and deletions is
/// a rewrite; one with only context gives no tick.
pub fn build_ticks(tones: &[Tone], max_ticks: usize) -> Vec<Tick> {
    if tones.is_empty() || max_ticks == 0 {
        return Vec::new();
    }
    let total = tones.len() as f64;
    let step = tones.len().div_ceil(max_ticks);
    let mut ticks = Vec::new();
    for (bucket, chunk) in tones.chunks(step).enumerate() {
        let has = |tone| chunk.contains(&tone);
        let tone = if has(Tone::Mod) || (has(Tone::Add) && has(Tone::Del)) {
            Tone::Mod
        } else if has(Tone::Add) {
            Tone::Add
        } else if has(Tone::Del) {
            Tone::Del
        } else if has(Tone::File) {
            Tone::File
        } else if has(Tone::Hunk) {
            Tone::Hunk
        } else {
            continue;
        };
        ticks.push(Tick {
            top_pct: (bucket * step) as f64 / total * 100.0,
            height_pct: (chunk.len() as f64 / total * 100.0).max(MIN_TICK_PCT),
            tone,
        });
    }
    ticks
}

/// The band marking what is on screen as `(top, height)` percentages, or
/// `None` when everything is.
pub fn viewport_band(scroll_top: f64, viewport: f64, content: f64) -> Option<(f64, f64)> {
    if content <= 0.0 || viewport <= 0.0 || viewport >= content {
        return None;
    }
    let top = scroll_top.clamp(0.0, content - viewport);
    Some((
        top / content * 100.0,
        (viewport / content * 100.0).max(MIN_TICK_PCT),
    ))
}

/// The row a click at `offset` down a strip of `height` aims at.
pub fn row_at(offset: f64, height: f64, rows: usize) -> Option<usize> {
    if rows == 0 || height <= 0.0 {
        return None;
    }
    let ratio = (offset / height).clamp(0.0, 1.0);
    Some(((ratio * rows as f64) as usize).min(rows - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_band_is_absent_when_everything_is_visible() {
        assert_eq!(viewport_band(0.0, 100.0, 100.0), None);
        assert_eq!(viewport_band(0.0, 0.0, 100.0), None);
        assert_eq!(viewport_band(900.0, 100.0, 400.0), Some((75.0, 25.0)));
    }

    #[test]
    fn clicks_stay_inside_the_list() {
        assert_eq!(row_at(-5.0, 100.0, 10), Some(0));
        assert_eq!(row_at(100.0, 100.0, 10), Some(9));
        assert_eq!(row_at(50.0, 100.0, 10), Some(5));
        assert_eq!(row_at(1.0, 0.0, 10), None);
        assert_eq!(row_at(1.0, 10.0, 0), None);
    }
}
