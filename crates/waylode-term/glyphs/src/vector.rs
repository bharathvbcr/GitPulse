// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Antialiased shapes: arcs, diagonals, braille and Powerline.
//!
//! Only `+ - * /` and `sqrt` are used, which IEEE 754 rounds exactly, so native
//! and wasm builds produce the same bytes.

use crate::canvas::{span, Canvas};

type Point = (f64, f64);

/// Segments per quarter turn.
const ARC_STEPS: u32 = 32;

/// Points of the unit quarter circle from `(1, 0)` to `(0, 1)`, by the rational
/// parametrisation, so no `sin` or `cos` is needed.
fn quarter_circle() -> impl Iterator<Item = Point> {
    (0..=ARC_STEPS).map(|i| {
        let u = f64::from(i) / f64::from(ARC_STEPS);
        let d = 1.0 + u * u;
        ((1.0 - u * u) / d, 2.0 * u / d)
    })
}

fn distance(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (p.0 - a.0 - t * dx, p.1 - a.1 - t * dy);
    (x * x + y * y).sqrt()
}

/// Strokes each polyline with the given width, clipped to the cell.
fn stroke(canvas: &mut Canvas<'_>, lines: &[&[Point]], width: f64) {
    canvas.shade(|x, y| {
        let centre = (x + 0.5, y + 0.5);
        let nearest = lines
            .iter()
            .flat_map(|line| line.windows(2))
            .map(|s| distance(centre, s[0], s[1]))
            .fold(f64::INFINITY, f64::min);
        width / 2.0 + 0.5 - nearest
    });
}

/// A rounded corner joining the horizontal arm towards `dx` (+1 right) to the
/// vertical arm towards `dy` (+1 down). Its straight ends sit on the same pixels
/// as a light line.
pub(crate) fn draw_arc(canvas: &mut Canvas<'_>, dx: f64, dy: f64) {
    let t = canvas.light();
    let (w, h) = (f64::from(canvas.w), f64::from(canvas.h));
    let (xs, ys) = (span(canvas.w, t), span(canvas.h, t));
    let xc = f64::from(xs.start + xs.end) / 2.0;
    let yc = f64::from(ys.start + ys.end) / 2.0;
    // Half a pixel short of the nearest edge, so every edge pixel is straight.
    let r = (xc.min(w - xc).min(yc).min(h - yc) - 0.5).max(0.0);
    let (cx, cy) = (xc + dx * r, yc + dy * r);

    let mut line = vec![(cx + dx * (w + h), yc)];
    // From the end of the horizontal arm round to the start of the vertical.
    line.extend(quarter_circle().map(|(cos, sin)| (cx - dx * r * sin, cy - dy * r * cos)));
    line.push((xc, cy + dy * (w + h)));
    stroke(canvas, &[&line], f64::from(t));
}

/// `╱` and/or `╲`, corner to corner.
pub(crate) fn draw_diagonals(canvas: &mut Canvas<'_>, slash: bool, backslash: bool) {
    let (w, h) = (f64::from(canvas.w), f64::from(canvas.h));
    // Run one cell past each corner so no line cap shows inside the cell.
    let up = [(-w, 2.0 * h), (2.0 * w, -h)];
    let down = [(-w, -h), (2.0 * w, 2.0 * h)];
    let mut lines: Vec<&[Point]> = Vec::with_capacity(2);
    if slash {
        lines.push(&up);
    }
    if backslash {
        lines.push(&down);
    }
    let t = f64::from(canvas.light());
    stroke(canvas, &lines, t);
}

pub(crate) fn draw_braille(canvas: &mut Canvas<'_>, dots: u8) {
    // (column, row) of dots 1-8, in bit order.
    const DOTS: [(u8, u8); 8] = [
        (0, 0),
        (0, 1),
        (0, 2),
        (1, 0),
        (1, 1),
        (1, 2),
        (0, 3),
        (1, 3),
    ];
    let (w, h) = (f64::from(canvas.w), f64::from(canvas.h));
    let radius = (w / 8.0).min(h / 10.0);
    for (bit, (column, row)) in DOTS.into_iter().enumerate() {
        if dots & (1 << bit) == 0 {
            continue;
        }
        // Offsets from the cell centre, so mirrored dots are bit-identical.
        let ox = (f64::from(column) - 0.5) * w * 0.5;
        let oy = (f64::from(row) - 1.5) * h * 0.2;
        canvas.shade(|x, y| {
            let u = (x + 0.5 - w / 2.0) - ox;
            let v = (y + 0.5 - h / 2.0) - oy;
            radius + 0.5 - (u * u + v * v).sqrt()
        });
    }
}

/// The half ellipse bulging right from `x = 0`, from the top to the bottom.
fn half_ellipse(rx: f64, top: f64, height: f64) -> Vec<Point> {
    let ry = height / 2.0;
    let middle = top + ry;
    let upper = quarter_circle().map(|(cos, sin)| (rx * sin, middle - ry * cos));
    let lower = quarter_circle()
        .skip(1)
        .map(|(cos, sin)| (rx * cos, middle + ry * sin));
    upper.chain(lower).collect()
}

fn mirrored(points: &[Point], width: f64) -> Vec<Point> {
    points.iter().map(|&(x, y)| (width - x, y)).collect()
}

/// Keeps the part of `polygon` where `side` is not negative.
fn clip(polygon: &[Point], side: impl Fn(Point) -> f64, out: &mut Vec<Point>) {
    out.clear();
    for (i, &a) in polygon.iter().enumerate() {
        let b = polygon[(i + 1) % polygon.len()];
        let (da, db) = (side(a), side(b));
        if da >= 0.0 {
            out.push(a);
        }
        if (da >= 0.0) != (db >= 0.0) {
            let t = da / (da - db);
            out.push((a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)));
        }
    }
}

fn signed_area(polygon: &[Point]) -> f64 {
    let twice: f64 = polygon
        .iter()
        .zip(polygon.iter().cycle().skip(1))
        .map(|(a, b)| a.0 * b.1 - b.0 * a.1)
        .sum();
    twice / 2.0
}

/// Fills a convex polygon; each pixel gets the exact area it shares with it.
fn fill_convex(canvas: &mut Canvas<'_>, shape: &[Point]) {
    let winding = signed_area(shape).signum();
    let mut piece = Vec::new();
    let mut next = Vec::new();
    canvas.shade(|x, y| {
        let square = [(x, y), (x + 1.0, y), (x + 1.0, y + 1.0), (x, y + 1.0)];
        piece.clear();
        piece.extend_from_slice(&square);
        for (i, &a) in shape.iter().enumerate() {
            let b = shape[(i + 1) % shape.len()];
            let side = |p: Point| winding * ((b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0));
            if square.iter().all(|&p| side(p) >= 0.0) {
                continue;
            }
            if square.iter().all(|&p| side(p) <= 0.0) {
                return 0.0;
            }
            clip(&piece, side, &mut next);
            std::mem::swap(&mut piece, &mut next);
        }
        signed_area(&piece).abs()
    });
}

pub(crate) fn draw_powerline(canvas: &mut Canvas<'_>, code: u32) {
    let (w, h) = (f64::from(canvas.w), f64::from(canvas.h));
    let t = f64::from(canvas.light());
    let (top_left, top_right) = ((0.0, 0.0), (w, 0.0));
    let (bottom_left, bottom_right) = ((0.0, h), (w, h));
    match code {
        // Solid and line chevrons, pointing right then left.
        0xE0B0 => fill_convex(canvas, &[top_left, (w, h / 2.0), bottom_left]),
        0xE0B1 => stroke(canvas, &[&[top_left, (w, h / 2.0), bottom_left]], t),
        0xE0B2 => fill_convex(canvas, &[top_right, (0.0, h / 2.0), bottom_right]),
        0xE0B3 => stroke(canvas, &[&[top_right, (0.0, h / 2.0), bottom_right]], t),
        // Solid and line semicircles, right then left.
        0xE0B4 => fill_convex(canvas, &half_ellipse(w, 0.0, h)),
        0xE0B5 => {
            let line = half_ellipse((w - t / 2.0).max(0.0), t / 2.0, (h - t).max(0.0));
            stroke(canvas, &[&line], t);
        }
        0xE0B6 => fill_convex(canvas, &mirrored(&half_ellipse(w, 0.0, h), w)),
        0xE0B7 => {
            let line = half_ellipse((w - t / 2.0).max(0.0), t / 2.0, (h - t).max(0.0));
            stroke(canvas, &[&mirrored(&line, w)], t);
        }
        // Corner triangles and the separators between them.
        0xE0B8 => fill_convex(canvas, &[top_left, bottom_right, bottom_left]),
        0xE0BA => fill_convex(canvas, &[top_right, bottom_right, bottom_left]),
        0xE0BC => fill_convex(canvas, &[top_left, top_right, bottom_left]),
        0xE0BE => fill_convex(canvas, &[top_left, top_right, bottom_right]),
        0xE0B9 | 0xE0BF => draw_diagonals(canvas, false, true),
        0xE0BB | 0xE0BD => draw_diagonals(canvas, true, false),
        _ => {}
    }
}
