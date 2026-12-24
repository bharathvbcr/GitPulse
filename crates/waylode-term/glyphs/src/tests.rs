// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashMap;

use super::*;
use crate::boxdraw::{arms, dash, Weight, DOWN, LEFT, RIGHT, UP};

const SIZES: [(u32, u32); 7] = [
    (7, 15),
    (8, 17),
    (9, 18),
    (16, 36),
    (17, 38),
    (19, 38),
    (33, 71),
];

fn supported() -> impl Iterator<Item = char> {
    [
        0x2500..=0x259F,
        0x2800..=0x28FF,
        0xE0B0..=0xE0BF,
        0x1FB00..=0x1FB3B,
    ]
    .into_iter()
    .flatten()
    .filter_map(char::from_u32)
}

/// The cell box of a drawn character, row-major, `w * h` bytes.
fn cell(ch: char, w: u32, h: u32) -> Vec<u8> {
    let g = SlotGeometry::new(w, h).unwrap();
    let mut out = vec![0; g.len()];
    assert!(mask(ch, w, h, &mut out), "U+{:04X}", u32::from(ch));
    out.chunks(g.slot_w as usize)
        .skip(g.pad_y as usize)
        .take(h as usize)
        .flat_map(|row| row[g.pad_x as usize..][..w as usize].iter().copied())
        .collect()
}

fn column(px: &[u8], w: u32, x: u32) -> Vec<u8> {
    px.iter()
        .skip(x as usize)
        .step_by(w as usize)
        .copied()
        .collect()
}

fn row(px: &[u8], w: u32, y: u32) -> Vec<u8> {
    px[(y * w) as usize..][..w as usize].to_vec()
}

#[test]
fn slot_geometry_matches_draw_contract() {
    let g = SlotGeometry::new(9, 18).unwrap();
    assert_eq!((g.pad_x, g.pad_y, g.slot_w, g.slot_h), (5, 2, 28, 22));
    assert_eq!(g.len(), 28 * 22);
}

#[test]
fn rejects_bad_input_without_touching_out() {
    let mut out = vec![7; SlotGeometry::new(9, 18).unwrap().len()];
    assert!(!mask('a', 9, 18, &mut out));
    assert!(!mask('\u{E0A0}', 9, 18, &mut out));
    assert!(!mask('\u{1FB3C}', 9, 18, &mut out));
    assert!(!mask('─', 0, 18, &mut out));
    assert!(!mask('─', 9, 0, &mut out));
    assert!(!mask('─', 513, 18, &mut out));
    assert!(!mask('─', u32::MAX, u32::MAX, &mut out));
    assert!(!mask('─', 9, 19, &mut out));
    assert!(!mask('─', 9, 18, &mut out[1..]));
    assert!(out.iter().all(|&b| b == 7));
    assert_eq!(SlotGeometry::new(513, 1), None);
    assert_eq!(SlotGeometry::new(1, u32::MAX), None);
}

#[test]
fn every_character_stays_in_the_cell_and_overwrites_the_slot() {
    let extremes = [(1, 1), (1, 40), (40, 1), (2, 3), (3, 2)];
    for (w, h) in SIZES.into_iter().chain(extremes) {
        let g = SlotGeometry::new(w, h).unwrap();
        for ch in supported() {
            let mut out = vec![0xAB; g.len()];
            assert!(mask(ch, w, h, &mut out));
            for (i, &b) in out.iter().enumerate() {
                let (x, y) = (i as u32 % g.slot_w, i as u32 / g.slot_w);
                let inside =
                    (g.pad_x..g.pad_x + w).contains(&x) && (g.pad_y..g.pad_y + h).contains(&y);
                assert!(
                    inside || b == 0,
                    "U+{:04X} {w}x{h} at {x},{y}",
                    u32::from(ch)
                );
            }
        }
    }
}

#[test]
fn largest_cell_draws() {
    let g = SlotGeometry::new(MAX_CELL, MAX_CELL).unwrap();
    let mut out = vec![0; g.len()];
    for ch in [
        '─',
        '╬',
        '╭',
        '╳',
        '█',
        '⣿',
        '\u{E0B4}',
        '\u{E0B5}',
        '\u{1FB3B}',
    ] {
        assert!(mask(ch, MAX_CELL, MAX_CELL, &mut out));
        assert!(out.contains(&255), "{ch}");
    }
}

/// What an edge of length `len` must look like for an arm of `weight`,
/// worked out here from the thickness rule rather than the drawing code.
fn profile(len: u32, cell_h: u32, weight: Weight) -> Vec<u8> {
    let light = ((f64::from(cell_h) / 16.0).round() as u32).max(1);
    (0..len)
        .map(|i| {
            let band = |start: u32, t: u32| i >= start && i < start + t;
            let ink = match weight {
                Weight::None => false,
                Weight::Light => band((len - light) / 2, light),
                Weight::Heavy => band((len - 2 * light) / 2, 2 * light),
                Weight::Double => {
                    let start = (len - 3 * light) / 2;
                    band(start, light) || band(start + 2 * light, light)
                }
            };
            if ink {
                255
            } else {
                0
            }
        })
        .collect()
}

/// Every box character with straight arms, plus the arcs (light arms).
fn joinable() -> Vec<(char, [Weight; 4])> {
    use Weight::{Light as L, None as N};
    let mut all: Vec<_> = (0..128)
        .filter(|&i| dash(i).is_none() && !(0x6D..=0x73).contains(&i))
        .map(|i| (char::from_u32(0x2500 + i).unwrap(), arms(i)))
        .collect();
    all.extend([
        ('╭', [N, L, N, L]),
        ('╮', [L, N, N, L]),
        ('╯', [L, N, L, N]),
        ('╰', [N, L, L, N]),
    ]);
    all
}

#[test]
fn box_edges_are_identical_between_meeting_arms() {
    let chars = joinable();
    assert_eq!(chars.len(), 128 - 12 - 3);
    for (w, h) in SIZES {
        let cells: Vec<_> = chars.iter().map(|&(c, a)| (c, a, cell(c, w, h))).collect();
        // Each edge holds exactly its arm's pixels, and nothing without an arm.
        for (ch, a, px) in &cells {
            let edges = [
                (LEFT, column(px, w, 0), h),
                (RIGHT, column(px, w, w - 1), h),
                (UP, row(px, w, 0), w),
                (DOWN, row(px, w, h - 1), w),
            ];
            for (side, got, len) in edges {
                assert_eq!(got, profile(len, h, a[side]), "{ch} side {side} at {w}x{h}");
            }
        }
        let mut pairs = 0;
        for (first, a, p) in &cells {
            for (second, b, q) in &cells {
                if a[RIGHT] != Weight::None && a[RIGHT] == b[LEFT] {
                    assert_eq!(column(p, w, w - 1), column(q, w, 0), "{first}{second}");
                    pairs += 1;
                }
                if a[DOWN] != Weight::None && a[DOWN] == b[UP] {
                    assert_eq!(row(p, w, h - 1), row(q, w, 0), "{first}/{second}");
                    pairs += 1;
                }
            }
        }
        assert!(pairs > 1000, "only {pairs} pairs at {w}x{h}");
    }
}

#[test]
fn every_box_character_is_distinct() {
    for (w, h) in [(9, 18), (17, 38)] {
        let mut seen = HashMap::new();
        for code in 0x2500..=0x257F {
            let ch = char::from_u32(code).unwrap();
            if let Some(other) = seen.insert(cell(ch, w, h), ch) {
                panic!("{ch} and {other} draw the same at {w}x{h}");
            }
        }
    }
}

/// Mirroring a double junction is the check on the rail rules. Odd sides with
/// odd thickness are exactly centred, so mirrors must match to the pixel.
#[test]
fn double_junctions_mirror_each_other() {
    let flip_x = |p: &[u8], w: u32| -> Vec<u8> {
        p.chunks(w as usize)
            .flat_map(|r| r.iter().rev().copied())
            .collect()
    };
    let flip_y =
        |p: &[u8], w: u32| -> Vec<u8> { p.chunks(w as usize).rev().flatten().copied().collect() };
    for (w, h) in [(9, 17), (17, 19)] {
        for (a, b) in [
            "╔╗", "╚╝", "╠╣", "╒╕", "╓╖", "╘╛", "╙╜", "╞╡", "╟╢", "╦╦", "╬╬", "╪╪", "╫╫",
        ]
        .map(pair)
        {
            assert_eq!(flip_x(&cell(a, w, h), w), cell(b, w, h), "{a}{b} {w}x{h}");
        }
        for (a, b) in [
            "╔╚", "╗╝", "╦╩", "╒╘", "╓╙", "╕╛", "╖╜", "╤╧", "╥╨", "╠╠", "╬╬",
        ]
        .map(pair)
        {
            assert_eq!(flip_y(&cell(a, w, h), w), cell(b, w, h), "{a}/{b} {w}x{h}");
        }
    }
}

fn pair(s: &str) -> (char, char) {
    let mut chars = s.chars();
    (chars.next().unwrap(), chars.next().unwrap())
}

#[test]
fn double_cross_leaves_the_gap_open() {
    // 9x18: light 1, column rails at 3 and 5, row rails at 7 and 9.
    let px = cell('╬', 9, 18);
    assert!(row(&px, 9, 8).iter().all(|&c| c == 0));
    assert!(column(&px, 9, 4).iter().all(|&c| c == 0));
}

#[test]
fn heavy_is_twice_light() {
    for (w, h) in SIZES {
        let ink = |ch| {
            column(&cell(ch, w, h), w, 0)
                .iter()
                .filter(|&&c| c == 255)
                .count()
        };
        assert_eq!(ink('━'), 2 * ink('─'), "{w}x{h}");
    }
}

#[test]
fn dashes_have_their_count_of_segments() {
    let runs = |line: Vec<u8>| {
        line.split(|&c| c == 0)
            .filter(|run| !run.is_empty())
            .count()
    };
    for (w, h) in SIZES {
        for (ch, n) in [('╌', 2), ('╍', 2), ('┄', 3), ('┅', 3), ('┈', 4), ('┉', 4)] {
            // A four-dash line needs 8 columns to keep a gap per dash.
            if w < 2 * n {
                continue;
            }
            let px = cell(ch, w, h);
            assert_eq!(runs(row(&px, w, (h - 1) / 2)), n as usize, "{ch} {w}x{h}");
        }
        for (ch, n) in [('╎', 2), ('╏', 2), ('┆', 3), ('┇', 3), ('┊', 4), ('┋', 4)] {
            let px = cell(ch, w, h);
            assert_eq!(runs(column(&px, w, (w - 1) / 2)), n, "{ch} {w}x{h}");
        }
    }
}

/// No pixel of `part` has more ink than the same pixel of `whole`.
fn within(part: &[u8], whole: &[u8]) -> bool {
    part.iter().zip(whole).all(|(p, q)| p <= q)
}

#[test]
fn dashes_lie_on_their_solid_line() {
    for (w, h) in SIZES {
        for (dashes, solid) in [("╌┄┈", '─'), ("╍┅┉", '━'), ("╎┆┊", '│'), ("╏┇┋", '┃')]
        {
            let line = cell(solid, w, h);
            for ch in dashes.chars() {
                let px = cell(ch, w, h);
                assert!(within(&px, &line), "{ch} {w}x{h}");
                // As thick as the solid line: some column or row of it is whole.
                let thick = |p: &[u8]| {
                    let columns = (0..w).map(|x| column(p, w, x));
                    let rows = (0..h).map(|y| row(p, w, y));
                    if "╌┄┈╍┅┉".contains(ch) {
                        columns.map(|c| c.iter().filter(|&&v| v > 0).count()).max()
                    } else {
                        rows.map(|r| r.iter().filter(|&&v| v > 0).count()).max()
                    }
                };
                assert_eq!(thick(&px), thick(&line), "{ch} {w}x{h}");
            }
        }
    }
}

#[test]
fn blocks_tile_without_overlap() {
    for (w, h) in SIZES {
        let n = (w * h) as usize;
        let full = cell('█', w, h);
        assert_eq!(full, vec![255; n]);
        let tiles = |parts: &[char]| {
            let cells: Vec<_> = parts.iter().map(|&c| cell(c, w, h)).collect();
            for i in 0..n {
                let sum: u32 = cells.iter().map(|c| u32::from(c[i])).sum();
                assert_eq!(sum, 255, "{parts:?} pixel {i} at {w}x{h}");
            }
        };
        tiles(&['▀', '▄']);
        tiles(&['▔', '▇']);
        tiles(&['▕', '▉']);
        // Each lower or left eighth contains the one before it.
        for family in [
            ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'],
            ['▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'],
        ] {
            for pair in family.windows(2) {
                assert!(
                    within(&cell(pair[0], w, h), &cell(pair[1], w, h)),
                    "{pair:?} {w}x{h}"
                );
            }
        }
        tiles(&['▌', '▐']);
        tiles(&['▘', '▝', '▖', '▗']);
        tiles(&['▚', '▞']);
        tiles(&['▛', '▗']);
        tiles(&['▜', '▖']);
        tiles(&['▙', '▝']);
        tiles(&['▟', '▘']);
        // Sextant complements: patterns 1|62, 7|56 and 20|43.
        tiles(&['\u{1FB00}', '\u{1FB3B}']);
        tiles(&['\u{1FB06}', '\u{1FB35}']);
        tiles(&['\u{1FB13}', '\u{1FB28}']);

        // Eighths grow one exact step at a time.
        let ink = |code| {
            cell(char::from_u32(code).unwrap(), w, h)
                .iter()
                .filter(|&&c| c == 255)
                .count() as u32
        };
        let step = |k: u32, len: u32| (f64::from(k * len) / 8.0).round() as u32;
        for k in 1..=8 {
            assert_eq!(
                ink(0x2580 + k),
                w * (h - step(8 - k, h)),
                "lower {k}/8 {w}x{h}"
            );
            assert_eq!(ink(0x2590 - k), h * step(k, w), "left {k}/8 {w}x{h}");
        }
        assert_eq!(ink(0x2594), w * step(1, h));
        assert_eq!(ink(0x2595), h * (w - step(7, w)));
    }
}

#[test]
fn shades_are_uniform() {
    for (w, h) in SIZES {
        for (ch, value) in [('░', 64), ('▒', 128), ('▓', 191)] {
            assert!(cell(ch, w, h).iter().all(|&c| c == value));
        }
    }
}

#[test]
fn sextant_patterns_skip_the_block_characters() {
    let patterns: Vec<u32> = (0..60).map(crate::blocks::sextant_pattern).collect();
    let expected: Vec<u32> = (1..63).filter(|&p| p != 21 && p != 42).collect();
    assert_eq!(patterns, expected);
}

#[test]
fn braille_is_symmetric_and_evenly_spaced() {
    for (w, h) in SIZES {
        assert!(cell('\u{2800}', w, h).iter().all(|&c| c == 0));
        let all = cell('⣿', w, h);
        let mirrored: Vec<u8> = all
            .chunks(w as usize)
            .flat_map(|r| r.iter().rev().copied())
            .collect();
        let upside: Vec<u8> = all.chunks(w as usize).rev().flatten().copied().collect();
        assert_eq!(all, mirrored, "{w}x{h}");
        assert_eq!(all, upside, "{w}x{h}");

        // Dots 1, 2, 3, 7 sit a fifth of the cell apart, from a fifth down.
        for (i, ch) in ['⠁', '⠂', '⠄', '⡀'].into_iter().enumerate() {
            let px = cell(ch, w, h);
            let mass: f64 = px.iter().map(|&c| f64::from(c)).sum();
            assert!(mass > 0.0);
            let centre: f64 = px
                .iter()
                .enumerate()
                .map(|(at, &c)| f64::from(c) * (f64::from(at as u32 / w) + 0.5))
                .sum::<f64>()
                / mass;
            let want = f64::from(h) * 0.2 * (i as f64 + 1.0);
            assert!(
                (centre - want).abs() < 0.35,
                "{ch} {w}x{h}: {centre} vs {want}"
            );
        }
    }
}

#[test]
fn shapes_are_antialiased_with_exact_area() {
    for (w, h) in SIZES {
        let area = |ch| cell(ch, w, h).iter().map(|&c| f64::from(c)).sum::<f64>() / 255.0;
        let whole = f64::from(w * h);
        for ch in [
            '\u{E0B0}', '\u{E0B2}', '\u{E0B8}', '\u{E0BA}', '\u{E0BC}', '\u{E0BE}',
        ] {
            assert!(
                (area(ch) - whole / 2.0).abs() < 1.0,
                "{:X} {w}x{h}",
                u32::from(ch)
            );
        }
        for ch in ['\u{E0B4}', '\u{E0B6}'] {
            let want = whole * std::f64::consts::PI / 4.0;
            assert!((area(ch) - want).abs() < want * 0.005, "{w}x{h}");
        }
        for ch in ['╱', '╲', '╭', '\u{E0B0}', '\u{E0B5}'] {
            assert!(cell(ch, w, h).iter().any(|&c| c > 0 && c < 255), "{ch}");
        }
    }
}
