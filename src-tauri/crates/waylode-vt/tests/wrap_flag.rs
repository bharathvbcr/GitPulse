// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Soft-wrap continuation flag: the engine drops WRAPLINE when a write lands in
//! the last cell of a wrapped row; the wrapper keeps it. Each case runs the raw
//! engine (every correction off) to show the defect is real, then the wrapper.

mod common;

use alacritty_terminal::grid::Dimensions;
use common::{core, screen, wrapped};
use waylode_vt::Switches;

fn raw() -> Switches {
    Switches::none()
}

fn fixed() -> Switches {
    Switches::default()
}

fn run(rows: usize, cols: usize, sw: Switches, bytes: &str) -> waylode_vt::VtCore {
    let mut c = core(rows, cols, 100, sw);
    c.feed(bytes.as_bytes());
    c
}

const FILL_AND_WRAP: &str = "xxxxxxxxxxyy";

#[test]
fn overwrite_last_cell_keeps_the_continuation() {
    let script = [FILL_AND_WRAP, "\x1b[1;10Hz"].concat();
    let r = run(3, 10, raw(), &script);
    assert!(
        !wrapped(r.term(), 0),
        "raw engine loses the flag (the defect)"
    );
    let f = run(3, 10, fixed(), &script);
    assert!(wrapped(f.term(), 0), "wrapper keeps the flag");
    assert_eq!(screen(f.term())[..2], ["xxxxxxxxxz", "yy"]);
}

#[test]
fn wide_glyph_at_last_minus_one_on_a_wrapped_row() {
    let script = [FILL_AND_WRAP, "\x1b[1;9H\u{4e16}"].concat();
    let r = run(3, 10, raw(), &script);
    assert!(
        !wrapped(r.term(), 0),
        "raw engine: the spacer write clears the flag"
    );
    let f = run(3, 10, fixed(), &script);
    assert!(wrapped(f.term(), 0));
    assert_eq!(screen(f.term())[0], "xxxxxxxx\u{4e16}");
}

/// Four columns, two rows: wrap and scroll so the flagged row is on top, then
/// reverse-index it down to the bottom row.
const FLAGGED_BOTTOM: &str = "abcdefghi\x1b[1;1H\x1bM";

#[test]
fn wide_glyph_at_last_minus_one_on_the_bottom_row_with_pending_wrap() {
    let script = [FLAGGED_BOTTOM, "\x1b[2;3H\u{4e16}"].concat();
    let r = run(2, 4, raw(), &script);
    assert_eq!(screen(r.term()), ["", "ef\u{4e16}"].map(String::from));
    assert!(
        !wrapped(r.term(), 1),
        "raw engine loses the flag on the bottom row"
    );
    let mut f = run(2, 4, fixed(), &script);
    assert!(wrapped(f.term(), 1));
    // The pending wrap now scrolls: the flagged row moves up, the fresh row is clean.
    f.feed(b"q");
    assert!(wrapped(f.term(), 0), "the row that wrapped keeps its flag");
    assert!(
        !wrapped(f.term(), 1),
        "the fresh bottom row must not inherit it"
    );
    assert_eq!(screen(f.term()), ["ef\u{4e16}", "q"].map(String::from));
}

#[test]
fn wide_glyph_wrapping_mid_call_does_not_flag_the_fresh_row() {
    // Cursor on the last column of the flagged bottom row; a wide glyph writes a
    // leading spacer, wraps and scrolls inside one input() call.
    let script = [FLAGGED_BOTTOM, "\x1b[2;4H\u{4e16}"].concat();
    for sw in [raw(), fixed()] {
        let c = run(2, 4, sw, &script);
        assert!(
            wrapped(c.term(), 0),
            "the wrapped row is flagged by the engine itself"
        );
        assert!(
            !wrapped(c.term(), 1),
            "the fresh bottom row is never flagged"
        );
        assert_eq!(screen(c.term())[1], "\u{4e16}");
    }
}

#[test]
fn narrow_wrap_and_scroll_does_not_flag_the_fresh_row() {
    let script = [FLAGGED_BOTTOM, "\x1b[2;4Hzw"].concat();
    let r = run(2, 4, raw(), &script);
    assert!(!wrapped(r.term(), 1));
    let f = run(2, 4, fixed(), &script);
    assert!(wrapped(f.term(), 0));
    assert!(!wrapped(f.term(), 1));
    assert_eq!(screen(f.term()), ["efgz", "w"].map(String::from));
}

#[test]
fn insert_mode_typing_in_a_wrapped_row() {
    let script = [FILL_AND_WRAP, "\x1b[1;3H\x1b[4hz"].concat();
    let r = run(3, 10, raw(), &script);
    assert!(
        !wrapped(r.term(), 0),
        "raw engine: the shift rotates the flagged last cell away"
    );
    let f = run(3, 10, fixed(), &script);
    assert!(wrapped(f.term(), 0));
    assert_eq!(screen(f.term())[0], "xxzxxxxxxx");
}

#[test]
fn zero_width_input_with_a_pending_wrap_does_not_wrap() {
    let script = [FILL_AND_WRAP, "\x1b[1;10Hz\u{301}"].concat();
    let f = run(3, 10, fixed(), &script);
    assert!(wrapped(f.term(), 0));
    assert_eq!(screen(f.term())[1], "yy", "nothing moved to the next row");
    assert_eq!(f.term().grid().cursor.point.line.0, 0);
}

#[test]
fn autowrap_off_overwrite_keeps_the_flag_and_does_not_wrap() {
    let script = [FILL_AND_WRAP, "\x1b[?7l\x1b[1;10Hzw"].concat();
    let r = run(3, 10, raw(), &script);
    assert!(!wrapped(r.term(), 0));
    let f = run(3, 10, fixed(), &script);
    assert!(wrapped(f.term(), 0));
    assert_eq!(screen(f.term())[..2], ["xxxxxxxxxw", "yy"]);
}

/// The same defect through every route, on narrow grids where a wide glyph and
/// the pending-wrap flag are easiest to confuse with a wrap.
#[test]
fn narrow_grids_two_and_three_columns() {
    for cols in [2usize, 3] {
        let fill = "a".repeat(cols);
        let script = [
            fill.as_str(),
            "b\x1b[1;",
            &cols.to_string(),
            "H\u{4e16}\u{4e16}z",
        ]
        .concat();
        let f = run(3, cols, fixed(), &script);
        let r = run(3, cols, raw(), &script);
        assert_eq!(
            common::cells_without_wrapline(f.term()),
            common::cells_without_wrapline(r.term()),
            "cols={cols}: only the flag may differ"
        );
        assert!(
            wrapped(f.term(), 0),
            "cols={cols}: the wrapped row keeps its flag"
        );
        // A wide glyph whose spacer lands in the flagged last cell: the engine loses the flag.
        let script = [
            fill.as_str(),
            "b\x1b[1;",
            &(cols - 1).to_string(),
            "H\u{4e16}",
        ]
        .concat();
        let r = run(3, cols, raw(), &script);
        let f = run(3, cols, fixed(), &script);
        assert!(
            !wrapped(r.term(), 0),
            "cols={cols}: raw engine loses the flag"
        );
        assert!(wrapped(f.term(), 0), "cols={cols}: wrapper keeps it");
        assert_eq!(
            common::cells_without_wrapline(f.term()),
            common::cells_without_wrapline(r.term())
        );
    }
}

/// Property-test finding (seed 2): the row below the cursor is flagged, the
/// cursor has a pending wrap, and INSERT mode is on. The wrap lands on the
/// flagged row and the INSERT-mode shift rotates its flagged last cell away.
#[test]
fn insert_mode_wrap_onto_a_flagged_row_below() {
    let script = "\x1b[2;1Habcdef\x1b[1;1Habcde\x1b[4h\u{4e16}";
    let r = run(3, 5, raw(), script);
    assert!(
        wrapped(r.term(), 0),
        "the engine flags the row it wrapped from"
    );
    assert!(
        !wrapped(r.term(), 1),
        "raw engine loses the flag on the row it wrapped onto"
    );
    let f = run(3, 5, fixed(), script);
    assert!(wrapped(f.term(), 0));
    assert!(wrapped(f.term(), 1));
    assert_eq!(screen(f.term())[1], "\u{4e16}abc");
}

/// Property-test finding (seed 173): a wide glyph already sits in column 0 of a
/// 3-column row (its spacer erased with ECH); the cursor addresses column 1
/// and types the same glyph in INSERT mode. Judging "did it wrap" by the glyph in column 0 alone would take
/// this plain write for a wrap and skip the restore.
#[test]
fn identical_wide_glyph_already_in_column_zero_is_not_mistaken_for_a_wrap() {
    // The flagged row is row 2 and the region ends there, so a misjudged "wrap"
    // would be taken for a scroll and the restore skipped.
    let script = "\x1b[2;1H\u{3042}ab\x1b[1;2r\x1b[2;2H\x1b[X\x1b[4h\u{3042}";
    let r = run(3, 3, raw(), script);
    assert!(!wrapped(r.term(), 1), "raw engine loses the flag");
    let f = run(3, 3, fixed(), script);
    assert!(wrapped(f.term(), 1), "wrapper restores it");
}

/// With no scrollback (as on the alternate screen) a wrap that scrolls leaves
/// history unchanged, so only the cursor signals say it wrapped.
#[test]
fn wrap_and_scroll_without_scrollback_does_not_flag_the_fresh_row() {
    for glyph in ["zw", "\u{4e16}"] {
        let mut c = core(2, 4, 0, fixed());
        c.feed([FLAGGED_BOTTOM, "\x1b[2;4H", glyph].concat().as_bytes());
        assert_eq!(c.term().history_size(), 0);
        assert!(
            wrapped(c.term(), 0),
            "{glyph:?}: the wrapped row is flagged"
        );
        assert!(
            !wrapped(c.term(), 1),
            "{glyph:?}: the fresh bottom row is clean"
        );
    }
}

/// Cursor on the last screen row, below the scrolling region: the wrap has
/// nowhere to move, so the write lands on the same, flagged, row. INSERT mode
/// then rotates that row's flagged last cell away.
#[test]
fn wrap_with_nowhere_to_go_below_the_scroll_region_keeps_the_flag() {
    let script = "\x1b[1;2r\x1b[3;1Habcdefg\x1b[3;4Hz\x1b[4hy";
    let r = run(3, 4, raw(), script);
    assert!(!wrapped(r.term(), 2), "raw engine loses the flag");
    let f = run(3, 4, fixed(), script);
    assert!(wrapped(f.term(), 2));
    assert_eq!(f.term().history_size(), 0);
    assert_eq!(screen(f.term())[2], "yefg");
}

/// After the region is narrowed, the wrapper's idea of it must follow the
/// engine's reset (ESC c) and resize, or a wrap that scrolls would be taken for
/// one with nowhere to go and flag the fresh row.
const FLAGGED_BOTTOM_4X4: &str = "abcdefghijklmnopqr\x1b[1;1H\x1bM\x1b[4;4H\u{4e16}";

fn assert_scrolled_cleanly(c: &waylode_vt::VtCore) {
    assert!(
        wrapped(c.term(), 2),
        "the wrapped row moved up and kept its flag"
    );
    assert!(
        !wrapped(c.term(), 3),
        "the fresh bottom row must not be flagged"
    );
    assert_eq!(screen(c.term())[3], "\u{4e16}");
}

#[test]
fn region_tracking_follows_a_reset() {
    let mut c = core(4, 4, 100, fixed());
    c.feed(b"\x1b[1;2r\x1bc");
    c.feed(FLAGGED_BOTTOM_4X4.as_bytes());
    assert_scrolled_cleanly(&c);
}

/// DECCOLM (?3h and ?3l) clears the region inside the engine, with no
/// set_scrolling_region call in the stream.
#[test]
fn region_tracking_follows_deccolm() {
    for mode in ["\x1b[?3l", "\x1b[?3h"] {
        let mut c = core(4, 4, 100, fixed());
        c.feed(b"\x1b[1;2r");
        c.feed(mode.as_bytes());
        c.feed(FLAGGED_BOTTOM_4X4.as_bytes());
        assert_scrolled_cleanly(&c);
    }
}

#[test]
fn region_tracking_follows_a_resize() {
    let mut c = core(3, 4, 100, fixed());
    c.feed(b"\x1b[1;2r");
    c.resize(4, 4);
    c.feed(FLAGGED_BOTTOM_4X4.as_bytes());
    assert_scrolled_cleanly(&c);
    // A resize to the same size leaves the engine's region alone; so must the wrapper.
    let mut d = core(4, 4, 100, fixed());
    d.feed(b"\x1b[1;2r");
    d.resize(4, 4);
    d.feed(b"\x1b[3;1H\x1b[4;1Habcdefg\x1b[4;4Hz\x1b[4hy");
    let e = run(
        4,
        4,
        raw(),
        "\x1b[1;2r\x1b[3;1H\x1b[4;1Habcdefg\x1b[4;4Hz\x1b[4hy",
    );
    assert_eq!(screen(d.term()), screen(e.term()));
    // The wrap has nowhere to go (cursor below the region), so the flagged row keeps its flag.
    // A wrapper that wrongly reset its region on a same-size resize would skip the restore.
    assert!(
        wrapped(d.term(), 3),
        "the flagged bottom row keeps its flag"
    );
    assert!(!wrapped(e.term(), 3), "raw engine loses it (the defect)");
}
