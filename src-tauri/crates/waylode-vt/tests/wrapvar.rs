// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Decision 3 (DESIGN section 8): the reset-path wrap flags (EL, ECH, DCH, ICH, ED) are the
//! engine's own; only the write path is corrected. These are the 25 soft-wrap variants of the
//! bake-off (`.gitpulse/scratch/vt-bakeoff/xt/wrapvar.mjs`, bytes from `xt/wrapvar.tsv`): a
//! 120-column row is filled and wraps into row 1, then row 0's flag is stressed. Each case
//! pins the continuation-flag vector (history then screen, oldest first, 6 screen rows, 120
//! columns) twice:
//!
//! * with the corrections on, the vector of the bake-off's write-path-patched alacritty
//!   (`results/pre-wrapvar-engines-patched.txt`, the alacritty rows);
//! * with them off, the vector of the unpatched engine
//!   (`results/pre-wrapvar-engines-orig.txt`, which is byte-identical to
//!   `pre-wrapvar-engines.txt`).
//!
//! The vectors are copied from those result files, never produced by this crate, so a drift in
//! the wrapper or in the engine moves a pinned value and fails.

mod common;

use common::{core, wrap_flags};
use waylode_vt::Switches;

const COLS: usize = 120;
const ROWS: usize = 6;

/// (name, bytes before and after the 120 `x` that fill row 0, vector with the corrections, vector without).
type Case = (&'static str, [&'static str; 2], &'static str, &'static str);

const CASES: [Case; 25] = [
    ("baseline-wrap", ["", "yy\r\n"], "100000", "100000"),
    (
        "overwrite-last-cell",
        ["", "yy\x1b[1;120Hz"],
        "100000",
        "000000",
    ),
    (
        "overwrite-last-cell-wide-narrow",
        ["", "yy\x1b[1;120H\u{ff7a}"],
        "100000",
        "000000",
    ),
    (
        "overwrite-first-cell",
        ["", "yy\x1b[1;1Hz"],
        "100000",
        "100000",
    ),
    (
        "overwrite-middle-cell",
        ["", "yy\x1b[1;60Hz"],
        "100000",
        "100000",
    ),
    (
        "ech-last-cell",
        ["", "yy\x1b[1;120H\x1b[X"],
        "000000",
        "000000",
    ),
    (
        "ech-first-cell",
        ["", "yy\x1b[1;1H\x1b[X"],
        "100000",
        "100000",
    ),
    (
        "el0-from-last-col",
        ["", "yy\x1b[1;120H\x1b[K"],
        "000000",
        "000000",
    ),
    (
        "el0-from-middle",
        ["", "yy\x1b[1;60H\x1b[K"],
        "000000",
        "000000",
    ),
    (
        "el1-to-last-col",
        ["", "yy\x1b[1;120H\x1b[1K"],
        "000000",
        "000000",
    ),
    (
        "el2-whole-row",
        ["", "yy\x1b[1;60H\x1b[2K"],
        "000000",
        "000000",
    ),
    (
        "dch-last-cell",
        ["", "yy\x1b[1;120H\x1b[P"],
        "000000",
        "000000",
    ),
    ("dch-middle", ["", "yy\x1b[1;60H\x1b[P"], "000000", "000000"),
    ("ich-middle", ["", "yy\x1b[1;60H\x1b[@"], "000000", "000000"),
    ("ich-last", ["", "yy\x1b[1;120H\x1b[@"], "000000", "000000"),
    (
        "bs-and-overwrite-last",
        ["", "yy\x1b[1;120Hz\x1b[1;120Hq"],
        "100000",
        "000000",
    ),
    ("ed-below", ["", "yy\x1b[1;60H\x1b[J"], "000000", "000000"),
    ("cr-overwrite-row1", ["", "yy\rZZ"], "100000", "100000"),
    (
        "wrap-then-erase-row1-el2",
        ["", "yy\x1b[2;1H\x1b[2K"],
        "100000",
        "100000",
    ),
    (
        "wrap-then-erase-row1-el0",
        ["", "yy\x1b[2;1H\x1b[K"],
        "100000",
        "100000",
    ),
    (
        "autowrap-off-last-col",
        ["\x1b[?7l", "yy\x1b[?7h"],
        "000000",
        "000000",
    ),
    (
        "pending-wrap-then-cup-away",
        ["", "\x1b[3;1Hzz"],
        "000000",
        "000000",
    ),
    (
        "pending-wrap-then-cup-and-write-last",
        ["", "\x1b[1;120Hz\x1b[2;1Hq"],
        "000000",
        "000000",
    ),
    (
        "scroll-wrapped-row-into-history",
        ["", "yy\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n"],
        "1000000000",
        "1000000000",
    ),
    (
        "scroll-then-overwrite-visible",
        ["a\r\n", "yy\x1b[2;120Hz"],
        "010000",
        "000000",
    ),
];

fn vector(switches: Switches, case: &Case) -> String {
    let input = format!("{}{}{}", case.1[0], "x".repeat(COLS), case.1[1]);
    let mut c = core(ROWS, COLS, 100, switches);
    c.feed(input.as_bytes());
    wrap_flags(c.term())
        .into_iter()
        .map(|w| if w { '1' } else { '0' })
        .collect()
}

#[test]
fn the_corrected_wrapper_matches_the_patched_engine_vector_on_all_25_variants() {
    for case in &CASES {
        assert_eq!(
            vector(Switches::default(), case),
            case.2,
            "{}: corrected vector",
            case.0
        );
    }
}

#[test]
fn the_raw_engine_matches_the_unpatched_vector_on_all_25_variants() {
    for case in &CASES {
        assert_eq!(
            vector(Switches::none(), case),
            case.3,
            "{}: raw engine vector",
            case.0
        );
    }
}

/// The correction touches the write path only: exactly the four variants that write into the
/// margin cell of a wrapped row differ between the two columns. Every erase and insert
/// variant (EL, ECH, DCH, ICH, ED) keeps the engine's native flag, whichever switch is set.
#[test]
fn only_write_path_variants_differ_and_every_reset_path_variant_is_native() {
    let differing: Vec<&str> = CASES.iter().filter(|c| c.2 != c.3).map(|c| c.0).collect();
    assert_eq!(
        differing,
        [
            "overwrite-last-cell",
            "overwrite-last-cell-wide-narrow",
            "bs-and-overwrite-last",
            "scroll-then-overwrite-visible"
        ]
    );
    for case in CASES.iter().filter(|c| {
        c.0.starts_with("ech-")
            || c.0.starts_with("el")
            || c.0.starts_with("dch-")
            || c.0.starts_with("ich-")
            || c.0.starts_with("ed-")
    }) {
        assert_eq!(case.2, case.3, "{}: reset path is the engine's own", case.0);
        assert_eq!(
            vector(Switches::default(), case),
            vector(Switches::none(), case),
            "{}: the wrapper leaves the reset path alone",
            case.0
        );
    }
}
