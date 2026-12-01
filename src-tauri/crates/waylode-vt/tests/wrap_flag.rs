//! Soft-wrap continuation flag: the engine drops WRAPLINE when a write lands in
//! the last cell of a wrapped row; the wrapper keeps it. Each case runs the raw
//! engine (every correction off) to show the defect is real, then the wrapper.

mod common;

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
    }
}
