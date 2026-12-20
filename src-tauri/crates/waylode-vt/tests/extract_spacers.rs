// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The extractor's handling of wide-glyph spacer cells.

mod common;

use common::core;
use waylode_vt::Switches;

fn lines(rows: usize, cols: usize, script: &str) -> Vec<String> {
    let mut c = core(rows, cols, 10, Switches::default());
    c.feed(script.as_bytes());
    c.logical_lines()
}

#[test]
fn a_spacer_left_behind_by_ech_is_a_blank_column() {
    // ECH on a wide glyph's first half blanks that cell and leaves its spacer flagged
    // (term/mod.rs:1519-1535 does not repair the pair): two blank columns remain.
    let l = lines(2, 10, "\u{4e16}ab\x1b[1;1H\x1b[X");
    assert_eq!(l[0], "  ab");
}

#[test]
fn the_second_half_of_a_wide_glyph_is_skipped() {
    assert_eq!(lines(2, 10, "a\u{4e16}b")[0], "a\u{4e16}b");
}

#[test]
fn the_blank_left_in_the_last_column_by_a_wrapping_wide_glyph_is_skipped() {
    // Nine columns used, the glyph needs two: it wraps, the engine blanks the last column.
    let l = lines(3, 10, "xxxxxxxxx\u{4e16}z");
    assert_eq!(l[0], "xxxxxxxxx\u{4e16}z");
}
