// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Box drawing U+2500-257F. Straight strokes are integer rectangles.

use std::ops::Range;

use crate::canvas::{edge, span, Canvas};
use crate::vector;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Weight {
    None,
    Light,
    Heavy,
    Double,
}

pub(crate) const LEFT: usize = 0;
pub(crate) const RIGHT: usize = 1;
pub(crate) const UP: usize = 2;
pub(crate) const DOWN: usize = 3;

/// Arms of each character from U+2500, sixteen per row, in the order left,
/// right, up, down: `.` none, `l` light, `h` heavy, `d` double. Dashes, arcs
/// and diagonals are `....` and drawn separately.
#[rustfmt::skip]
const ARMS: [&[u8; 4]; 128] = [
    // 2500
    b"ll..", b"hh..", b"..ll", b"..hh", b"....", b"....", b"....", b"....",
    b"....", b"....", b"....", b"....", b".l.l", b".h.l", b".l.h", b".h.h",
    // 2510
    b"l..l", b"h..l", b"l..h", b"h..h", b".ll.", b".hl.", b".lh.", b".hh.",
    b"l.l.", b"h.l.", b"l.h.", b"h.h.", b".lll", b".hll", b".lhl", b".llh",
    // 2520
    b".lhh", b".hhl", b".hlh", b".hhh", b"l.ll", b"h.ll", b"l.hl", b"l.lh",
    b"l.hh", b"h.hl", b"h.lh", b"h.hh", b"ll.l", b"hl.l", b"lh.l", b"hh.l",
    // 2530
    b"ll.h", b"hl.h", b"lh.h", b"hh.h", b"lll.", b"hll.", b"lhl.", b"hhl.",
    b"llh.", b"hlh.", b"lhh.", b"hhh.", b"llll", b"hlll", b"lhll", b"hhll",
    // 2540
    b"llhl", b"lllh", b"llhh", b"hlhl", b"lhhl", b"hllh", b"lhlh", b"hhhl",
    b"hhlh", b"hlhh", b"lhhh", b"hhhh", b"....", b"....", b"....", b"....",
    // 2550
    b"dd..", b"..dd", b".d.l", b".l.d", b".d.d", b"d..l", b"l..d", b"d..d",
    b".dl.", b".ld.", b".dd.", b"d.l.", b"l.d.", b"d.d.", b".dll", b".ldd",
    // 2560
    b".ddd", b"d.ll", b"l.dd", b"d.dd", b"dd.l", b"ll.d", b"dd.d", b"ddl.",
    b"lld.", b"ddd.", b"ddll", b"lldd", b"dddd", b"....", b"....", b"....",
    // 2570
    b"....", b"....", b"....", b"....", b"l...", b"..l.", b".l..", b"...l",
    b"h...", b"..h.", b".h..", b"...h", b"lh..", b"..lh", b"hl..", b"..hl",
];

/// The arms of the character at `index` from U+2500.
pub(crate) fn arms(index: u32) -> [Weight; 4] {
    ARMS[index as usize].map(|code| match code {
        b'l' => Weight::Light,
        b'h' => Weight::Heavy,
        b'd' => Weight::Double,
        _ => Weight::None,
    })
}

/// The dash count, weight and direction of a dashed line.
pub(crate) fn dash(index: u32) -> Option<(u32, Weight, bool)> {
    let (count, position) = match index {
        0x04..=0x07 => (3, index - 0x04),
        0x08..=0x0B => (4, index - 0x08),
        0x4C..=0x4F => (2, index - 0x4C),
        _ => return None,
    };
    let weight = if position % 2 == 0 {
        Weight::Light
    } else {
        Weight::Heavy
    };
    Some((count, weight, position >= 2))
}

pub(crate) fn thickness(canvas: &Canvas<'_>, weight: Weight) -> u32 {
    match weight {
        Weight::Heavy => 2 * canvas.light(),
        _ => canvas.light(),
    }
}

/// The two rails of a double line across a side of `len`: two light bands with
/// a light-sized gap, so a single light line runs exactly down the middle.
pub(crate) fn rails(len: u32, light: u32) -> [Range<u32>; 2] {
    let start = len.saturating_sub(3 * light) / 2;
    let rail = |offset: u32| (start + offset).min(len)..(start + offset + light).min(len);
    [rail(0), rail(2 * light)]
}

pub(crate) fn draw(canvas: &mut Canvas<'_>, index: u32) {
    if let Some((count, weight, vertical)) = dash(index) {
        draw_dashes(canvas, count, weight, vertical);
        return;
    }
    match index {
        // Arcs: right+down, left+down, left+up, right+up.
        0x6D => vector::draw_arc(canvas, 1.0, 1.0),
        0x6E => vector::draw_arc(canvas, -1.0, 1.0),
        0x6F => vector::draw_arc(canvas, -1.0, -1.0),
        0x70 => vector::draw_arc(canvas, 1.0, -1.0),
        0x71 => vector::draw_diagonals(canvas, true, false),
        0x72 => vector::draw_diagonals(canvas, false, true),
        0x73 => vector::draw_diagonals(canvas, true, true),
        _ => {
            let arms = arms(index);
            if arms.contains(&Weight::Double) {
                draw_double(canvas, arms);
            } else {
                draw_single(canvas, arms);
            }
        }
    }
}

fn draw_dashes(canvas: &mut Canvas<'_>, count: u32, weight: Weight, vertical: bool) {
    let t = thickness(canvas, weight);
    let (along, across) = if vertical {
        (canvas.h, canvas.w)
    } else {
        (canvas.w, canvas.h)
    };
    let band = span(across, t);
    for i in 0..count {
        let (start, end) = (edge(i, count, along), edge(i + 1, count, along));
        let period = end - start;
        // Two fifths of each period is gap, split between its two ends.
        let gap = ((2 * period + 2) / 5).max(1).min(period.saturating_sub(1));
        let dash = start + gap / 2..end - (gap - gap / 2);
        if vertical {
            canvas.rect(band.clone(), dash, 255);
        } else {
            canvas.rect(dash, band.clone(), 255);
        }
    }
}

/// Light and heavy lines. Each arm runs from its edge across the whole of the
/// perpendicular stroke, so corners are square with no notch.
fn draw_single(canvas: &mut Canvas<'_>, arms: [Weight; 4]) {
    let (w, h) = (canvas.w, canvas.h);
    let band = |len: u32, weight: Weight| {
        (weight != Weight::None).then(|| span(len, thickness(canvas, weight)))
    };
    let columns = [band(w, arms[UP]), band(w, arms[DOWN])];
    let rows = [band(h, arms[LEFT]), band(h, arms[RIGHT])];
    let own_column = [band(w, arms[LEFT]), band(w, arms[RIGHT])];
    let own_row = [band(h, arms[UP]), band(h, arms[DOWN])];

    let first = |bands: &[Option<Range<u32>>; 2]| bands.iter().flatten().map(|r| r.start).min();
    let last = |bands: &[Option<Range<u32>>; 2]| bands.iter().flatten().map(|r| r.end).max();

    if let (Some(ys), Some(own)) = (&rows[0], &own_column[0]) {
        canvas.rect(0..last(&columns).unwrap_or(own.end), ys.clone(), 255);
    }
    if let (Some(ys), Some(own)) = (&rows[1], &own_column[1]) {
        canvas.rect(first(&columns).unwrap_or(own.start)..w, ys.clone(), 255);
    }
    if let (Some(xs), Some(own)) = (&columns[0], &own_row[0]) {
        canvas.rect(xs.clone(), 0..last(&rows).unwrap_or(own.end), 255);
    }
    if let (Some(xs), Some(own)) = (&columns[1], &own_row[1]) {
        canvas.rect(xs.clone(), first(&rows).unwrap_or(own.start)..h, 255);
    }
}

/// One axis of a junction that involves a double line. `before` is the left or
/// up arm, `after` the right or down arm.
struct Axis {
    before: Weight,
    after: Weight,
    /// Side length along this axis.
    len: u32,
}

impl Axis {
    fn is_double(&self) -> bool {
        self.before == Weight::Double || self.after == Weight::Double
    }

    fn has_both(&self) -> bool {
        self.before != Weight::None && self.after != Weight::None
    }
}

fn draw_double(canvas: &mut Canvas<'_>, arms: [Weight; 4]) {
    let horizontal = Axis {
        before: arms[LEFT],
        after: arms[RIGHT],
        len: canvas.w,
    };
    let vertical = Axis {
        before: arms[UP],
        after: arms[DOWN],
        len: canvas.h,
    };
    let light = canvas.light();
    draw_axis(&horizontal, &vertical, light, |along, across| {
        canvas.rect(along, across, 255);
    });
    draw_axis(&vertical, &horizontal, light, |along, across| {
        canvas.rect(across, along, 255);
    });
}

/// Draws the arms of `axis`; `put` takes (range along the axis, range across it).
fn draw_axis(axis: &Axis, cross: &Axis, light: u32, mut put: impl FnMut(Range<u32>, Range<u32>)) {
    let cross_rails = rails(axis.len, light);
    let cross_single = span(axis.len, light);
    for (weight, is_after) in [(axis.before, false), (axis.after, true)] {
        // The stretch from this arm's edge up to (and including) `stop`.
        let reach = |stop: &Range<u32>| {
            if is_after {
                stop.start..axis.len
            } else {
                0..stop.end
            }
        };
        // Of the two cross rails, the one on this arm's side, and the other.
        let near = &cross_rails[usize::from(is_after)];
        let far = &cross_rails[usize::from(!is_after)];
        match weight {
            Weight::None => {}
            Weight::Double => {
                for (rail, turn) in rails(cross.len, light)
                    .into_iter()
                    .zip([cross.before, cross.after])
                {
                    let stop = if !cross.is_double() {
                        &cross_single
                    } else if turn != Weight::None {
                        // Inner corner: this rail turns into the near rail.
                        near
                    } else {
                        // Outer corner, or straight through.
                        far
                    };
                    put(reach(stop), rail);
                }
            }
            // A single arm meeting a double line.
            _ => {
                let stop = if axis.has_both() {
                    &cross_single
                } else if cross.has_both() {
                    near
                } else {
                    far
                };
                put(reach(stop), span(cross.len, light));
            }
        }
    }
}
