// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Differential test: the wrapper with its intercepts off against the raw
//! engine on synthetic streams. Cells must match exactly except for WRAPLINE,
//! and the wrapper's WRAPLINE set must contain the raw engine's. With every
//! correction off the two must be identical, WRAPLINE included. No resizes:
//! reflow reads WRAPLINE, so cells would legitimately diverge after one.
//! Resize is not the only reader: `Cell::is_empty` counts WRAPLINE as content,
//! and the raw engine's primary-screen ED 2 (`clear_viewport`) scrolls by the
//! number of non-empty rows, so a stream with ED 2 could in principle diverge
//! in cells through the flag. The streams include ED 2 and stay equal; a
//! divergence there would be a finding to report, not to mask.
//!
//! Set WAYLODE_VT_CORPUS to a directory of real transcripts to run the same
//! comparison over them (they are private and never committed); without it
//! that test skips.

mod common;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Cell;
use common::{cells_without_wrapline, screen, wrap_flags, Raw, Rng};
use waylode_vt::{Switches, VtCore};

const FRAGMENTS: &[&str] = &[
    "hello world ",
    "x",
    "yy",
    "0123456789",
    "\r\n",
    "\r",
    "\n",
    "\t",
    "\x08",
    "\u{4e16}\u{754c}",
    "\u{3042}",
    "e\u{301}",
    "\u{1f600}",
    "\x1b[1;1H",
    "\x1b[2;7H",
    "\x1b[3;10H",
    "\x1b[4;80H",
    "\x1b[9;3H",
    "\x1b[5G",
    "\x1b[3A",
    "\x1b[2B",
    "\x1b[4C",
    "\x1b[2D",
    "\x1b[K",
    "\x1b[1K",
    "\x1b[2K",
    "\x1b[J",
    "\x1b[1J",
    "\x1b[2J",
    "\x1b[3J",
    "\x1b[2L",
    "\x1b[2M",
    "\x1b[3@",
    "\x1b[2P",
    "\x1b[3X",
    "\x1b[2S",
    "\x1b[2T",
    "\x1bM",
    "\x1bD",
    "\x1bE",
    "\x1b7",
    "\x1b8",
    "\x1b[2;4r",
    "\x1b[r",
    "\x1b[4h",
    "\x1b[4l",
    "\x1b[?7l",
    "\x1b[?7h",
    "\x1b[?6h",
    "\x1b[?6l",
    "\x1b[?1049h",
    "\x1b[?1049l",
    "\x1b[?47h",
    "\x1b[?47l",
    "\x1b[?25l",
    "\x1b[?25h",
    "\x1b[1m",
    "\x1b[21m",
    "\x1b[22m",
    "\x1b[3m",
    "\x1b[4m",
    "\x1b[4:3m",
    "\x1b[7m",
    "\x1b[38;2;1;2;3m",
    "\x1b[48;5;200m",
    "\x1b[0m",
    "\x1b[?2026h",
    "\x1b[?2026l",
    "\x1b]0;title\x07",
    "\x1b(0",
    "\x1b(B",
    "\x0e",
    "\x0f",
    "\x1bH",
    "\x1b[g",
    "\x1b[3g",
    "\x1b#8",
    "\x1b[2 q",
    "\x1b[c",
    "\x1b[6n",
    "\x1b[?1h",
    "\x1b=",
    "\x1b>",
];

fn stream(seed: u64, len: usize) -> Vec<u8> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut out = Vec::new();
    for _ in 0..len {
        out.extend_from_slice(FRAGMENTS[rng.below(FRAGMENTS.len())].as_bytes());
    }
    out
}

fn chunks(bytes: &[u8], seed: u64) -> Vec<&[u8]> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let n = (1 + rng.below(97)).min(rest.len());
        let (head, tail) = rest.split_at(n);
        out.push(head);
        rest = tail;
    }
    out
}

struct Report {
    cells: Vec<Cell>,
    flags: Vec<bool>,
}

fn report(term: &alacritty_terminal::term::Term<waylode_vt::Listener>) -> Report {
    Report {
        cells: cells_without_wrapline(term),
        flags: wrap_flags(term),
    }
}

/// Wrapper-only flags (rows the wrapper flags and the raw engine does not) and how many rows
/// were looked at. Also checks the wrapper's flags contain the raw engine's.
fn flag_stats(raw: &Raw, core: &VtCore, label: &str) -> (usize, usize) {
    let (r, c) = (wrap_flags(&raw.term), wrap_flags(core.term()));
    let mut only = 0;
    for (i, (a, b)) in r.iter().zip(&c).enumerate() {
        assert!(
            !a || *b,
            "{label}: row {i} has WRAPLINE in the raw engine but not in the wrapper"
        );
        only += usize::from(*b && !a);
    }
    (only, r.len())
}

fn compare(raw: &Raw, core: &VtCore, label: &str, exact_flags: bool) {
    let (r, c) = (report(&raw.term), report(core.term()));
    assert_eq!(
        r.cells.len(),
        c.cells.len(),
        "{label}: history or screen size differs"
    );
    for (i, (a, b)) in r.cells.iter().zip(&c.cells).enumerate() {
        assert_eq!(a, b, "{label}: cell {i} differs");
    }
    let (rg, cg) = (
        raw.term.grid().cursor.point,
        core.term().grid().cursor.point,
    );
    assert_eq!(rg, cg, "{label}: cursor differs");
    assert_eq!(
        raw.term.grid().cursor.input_needs_wrap,
        core.term().grid().cursor.input_needs_wrap,
        "{label}: pending wrap"
    );
    assert_eq!(raw.term.mode(), core.term().mode(), "{label}: modes differ");
    if exact_flags {
        assert_eq!(
            r.flags, c.flags,
            "{label}: WRAPLINE differs with every correction off"
        );
    } else {
        flag_stats(raw, core, label);
    }
}

fn run(
    seed: u64,
    rows: usize,
    cols: usize,
    sw: Switches,
    exact_flags: bool,
) -> (usize, usize, usize) {
    let bytes = stream(seed, 300);
    let mut raw = Raw::new(rows, cols, 500);
    let mut core = VtCore::with_switches(rows, cols, 500, sw);
    let (mut only, mut rows_seen) = (0, 0);
    for piece in chunks(&bytes, seed) {
        raw.feed(piece);
        core.feed(piece);
        assert_eq!(
            raw.processor.sync_bytes_count(),
            (core.fed() - core.applied()) as usize
        );
        if !exact_flags {
            let (o, b) = flag_stats(&raw, &core, &format!("seed {seed} {rows}x{cols}"));
            (only, rows_seen) = (only + o, rows_seen + b);
        }
    }
    raw.stop_sync();
    core.stop_sync();
    let label = format!("seed {seed} {rows}x{cols}");
    compare(&raw, &core, &label, exact_flags);
    assert_eq!(screen(&raw.term), screen(core.term()));
    (bytes.len(), only, rows_seen)
}

fn intercepts_off() -> Switches {
    Switches {
        keep_wrap_flag: true,
        ed2_in_place: false,
        sgr21_double_underline: false,
        ed1_first_row: false,
        end_pending_wrap: false,
        dch_clamp_count: false,
        grapheme_clustering: false,
    }
}

#[test]
fn wrapper_with_intercepts_off_matches_raw_except_wrapline() {
    let (mut total, mut only, mut rows_seen) = (0, 0, 0);
    for seed in 1..=120u64 {
        for (rows, cols) in [(5, 7), (6, 12), (8, 20), (4, 3), (10, 40)] {
            let (t, o, b) = run(seed, rows, cols, intercepts_off(), false);
            (total, only, rows_seen) = (total + t, only + o, rows_seen + b);
        }
    }
    assert!(total > 500_000, "streams too small: {total}");
    // The fix must be doing something, but only on the few rows it applies to: a wrapper that
    // flagged rows it should not would flag most of the rows observed.
    eprintln!("wrapper-only flags {only} of {rows_seen} row observations");
    assert!(
        only >= 50,
        "only {only} wrapper-only flags: the streams barely exercise the fix"
    );
    assert!(
        only * 10 <= rows_seen,
        "{only} of {rows_seen} row observations carry a wrapper-only flag"
    );
}

/// The shipping configuration against itself with only the continuation-flag correction off:
/// the arms differ by one switch, every other intercept is on in both. Cells match exactly
/// except WRAPLINE, and the shipping arm's flags contain the other's.
#[test]
fn shipping_config_differs_from_keep_wrap_flag_off_only_in_wrapline() {
    let off = Switches {
        keep_wrap_flag: false,
        ..Switches::default()
    };
    let (mut extra, mut rows_seen) = (0usize, 0usize);
    for seed in 1..=120u64 {
        for (rows, cols) in [(5, 7), (6, 12), (8, 20), (4, 3), (10, 40)] {
            let bytes = stream(seed, 300);
            let mut a = VtCore::new(rows, cols, 500);
            let mut b = VtCore::with_switches(rows, cols, 500, off);
            for piece in chunks(&bytes, seed) {
                a.feed(piece);
                b.feed(piece);
                let label = format!("seed {seed} {rows}x{cols}");
                assert_eq!(a.term().history_size(), b.term().history_size(), "{label}");
                assert_eq!(screen(a.term()), screen(b.term()), "{label}");
                assert_eq!(
                    cells_without_wrapline(a.term()),
                    cells_without_wrapline(b.term()),
                    "{label}: cells diverged"
                );
                let (fa, fb) = (wrap_flags(a.term()), wrap_flags(b.term()));
                for (i, (x, y)) in fa.iter().zip(&fb).enumerate() {
                    assert!(
                        *x || !*y,
                        "{label}: row {i} flagged only without the correction"
                    );
                    extra += usize::from(*x && !*y);
                }
                rows_seen += fa.len();
            }
        }
    }
    eprintln!("shipping-only flags {extra} of {rows_seen} row observations");
    assert!(
        extra >= 50,
        "only {extra} shipping-only flags: the streams barely exercise the fix"
    );
}

#[test]
fn wrapper_with_every_correction_off_is_identical_to_raw() {
    for seed in 1..=120u64 {
        for (rows, cols) in [(5, 7), (8, 20), (4, 3)] {
            run(seed, rows, cols, Switches::none(), true);
        }
    }
}

#[test]
fn the_comparison_can_fail() {
    // Control: with the ED 2 intercept ON the same streams must differ from raw somewhere,
    // otherwise the harness above could not see a wrapper that changed behaviour.
    let mut differed = 0;
    for seed in 1..=40u64 {
        let bytes = stream(seed, 300);
        let mut raw = Raw::new(6, 12, 500);
        let mut core = VtCore::new(6, 12, 500);
        raw.feed(&bytes);
        core.feed(&bytes);
        raw.stop_sync();
        core.stop_sync();
        if report(&raw.term).cells != report(core.term()).cells {
            differed += 1;
        }
    }
    assert!(
        differed > 0,
        "default switches never changed a result: the streams do not exercise ED 2 / SGR 21"
    );
}

/// Real transcripts are private and never committed. This test is ignored by default so a
/// plain run reports it as ignored, not as passed; run it with
/// `WAYLODE_VT_CORPUS=<dir> cargo test --test differential -- --ignored`.
#[test]
#[ignore = "needs WAYLODE_VT_CORPUS=<dir of transcripts>; run with --ignored"]
fn corpus_from_environment() {
    let dir = std::env::var_os("WAYLODE_VT_CORPUS")
        .expect("WAYLODE_VT_CORPUS must name a directory of transcript files");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("WAYLODE_VT_CORPUS {dir:?}: {e}"))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "WAYLODE_VT_CORPUS {dir:?} holds no files"
    );
    for path in files {
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
        let mut raw = Raw::new(40, 120, 2000);
        let mut core = VtCore::with_switches(40, 120, 2000, intercepts_off());
        for piece in bytes.chunks(16 * 1024) {
            raw.feed(piece);
            core.feed(piece);
        }
        raw.stop_sync();
        core.stop_sync();
        compare(&raw, &core, &format!("{path:?}"), false);
        eprintln!("{path:?}: {} bytes equal", bytes.len());
    }
}
