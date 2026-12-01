//! Two engine behaviours corrected in the wrapper, each behind its own switch, each shown
//! failing with the switch off:
//!
//! * ED 1 with the cursor on row 1 leaves row 0 (term/mod.rs:1761 `if cursor.line > 1`);
//! * a vertical move (LF, VT, FF, IND, NEL, RI) keeps the engine's pending wrap, so the next
//!   glyph wraps onto a blank continued row. xterm ends the pending wrap in its cursor moves;
//!   xterm.js does it by clamping the column (InputHandler.ts lineFeed 742-769,
//!   reverseIndex 3404-3417).

mod common;

use common::{core, screen, wrapped};
use waylode_vt::{Switches, VtCore};

fn ed1_off() -> Switches {
    Switches {
        ed1_first_row: false,
        ..Switches::default()
    }
}

fn index_off() -> Switches {
    Switches {
        index_clears_pending_wrap: false,
        ..Switches::default()
    }
}

fn run(sw: Switches, rows: usize, cols: usize, bytes: &str) -> VtCore {
    let mut c = core(rows, cols, 100, sw);
    c.feed(bytes.as_bytes());
    c
}

#[test]
fn ed1_on_row_1_clears_row_0() {
    let script = "abcd\r\nefgh\r\nijkl\x1b[2;2H\x1b[1J";
    let raw = run(ed1_off(), 3, 4, script);
    assert_eq!(
        screen(raw.term()),
        ["abcd", "  gh", "ijkl"].map(String::from),
        "engine bug: row 0 survives"
    );
    let fixed = run(Switches::default(), 3, 4, script);
    assert_eq!(screen(fixed.term()), ["", "  gh", "ijkl"].map(String::from));
}

#[test]
fn ed1_on_other_rows_is_the_engines_own() {
    for script in [
        "abcd\r\nefgh\r\nijkl\x1b[1;2H\x1b[1J",
        "abcd\r\nefgh\r\nijkl\x1b[3;2H\x1b[1J",
        "abcd\r\nefgh\r\nijkl\x1b[2;2H\x1b[J",
    ] {
        assert_eq!(
            screen(run(Switches::default(), 3, 4, script).term()),
            screen(run(ed1_off(), 3, 4, script).term()),
            "{script:?}"
        );
    }
}

/// 80 columns, row 0 filled: the cursor sits on the margin with a wrap pending.
fn full_row() -> String {
    "x".repeat(80)
}

#[test]
fn lf_ends_a_pending_wrap() {
    let script = format!("{}\nB", full_row());
    let raw = run(index_off(), 3, 80, &script);
    assert_eq!(screen(raw.term())[1], "", "engine: B wrapped past the LF");
    assert!(
        wrapped(raw.term(), 1),
        "engine: a blank row is flagged as continued"
    );
    assert_eq!(screen(raw.term())[2], "B");

    let fixed = run(Switches::default(), 3, 80, &script);
    let s = screen(fixed.term());
    assert_eq!(s[0], full_row());
    assert_eq!(
        s[1],
        format!("{}B", " ".repeat(79)),
        "B in the last column of the next row"
    );
    assert_eq!(s[2], "");
    assert!(!wrapped(fixed.term(), 0));
    assert!(!wrapped(fixed.term(), 1), "no continuation flag");
}

#[test]
fn every_route_to_the_engine_linefeed_ends_the_pending_wrap() {
    // LF, VT, FF, IND and NEL (NEL also returns the carriage, so B lands in column 0).
    for (route, b_col) in [
        ("\n", 79),
        ("\x0b", 79),
        ("\x0c", 79),
        ("\x1bD", 79),
        ("\x1bE", 0),
    ] {
        let script = format!("{}{route}B", full_row());
        let fixed = run(Switches::default(), 3, 80, &script);
        let row1: Vec<char> = screen(fixed.term())[1].chars().collect();
        assert_eq!(
            row1.iter().position(|c| *c == 'B'),
            Some(b_col),
            "{route:?}"
        );
        assert!(!wrapped(fixed.term(), 1), "{route:?}");
    }
}

#[test]
fn lf_that_scrolls_ends_the_pending_wrap() {
    let script = format!("\n\n{}\nB", full_row());
    let fixed = run(Switches::default(), 3, 80, &script);
    let s = screen(fixed.term());
    assert_eq!(s[1], full_row());
    assert_eq!(s[2], format!("{}B", " ".repeat(79)));
    let raw = run(index_off(), 3, 80, &script);
    assert_eq!(
        screen(raw.term())[2],
        "B",
        "engine: B wraps and scrolls again, to column 0"
    );
}

#[test]
fn the_engines_own_wrap_is_untouched() {
    // A wrap caused by text still continues the row: the intercept sees only explicit moves.
    let script = format!("{}yy", full_row());
    let fixed = run(Switches::default(), 3, 80, &script);
    assert!(wrapped(fixed.term(), 0));
    assert_eq!(screen(fixed.term())[1], "yy");
}

#[test]
fn reverse_index_ends_a_pending_wrap() {
    let script = format!("\x1b[2;1H{}\x1bMB", full_row());
    let raw = run(index_off(), 3, 80, &script);
    assert_eq!(
        screen(raw.term())[0],
        "",
        "engine: B wrapped down over the filled row"
    );
    let fixed = run(Switches::default(), 3, 80, &script);
    let s = screen(fixed.term());
    assert_eq!(s[0], format!("{}B", " ".repeat(79)));
    assert_eq!(s[1], full_row());
    assert!(!wrapped(fixed.term(), 0));
}

/// The decision-1 guard (`before.needs_wrap` in `input`) reads the pending flag the intercept
/// has just cleared: a write into the last cell of a flagged row after a vertical move is a
/// plain overwrite, and keeps the flag.
#[test]
fn the_wrap_flag_guard_agrees_with_a_cleared_pending_wrap() {
    // Rows 0 and 1 are full and continued, row 2 holds "zz". Write the last cell of row 1
    // (pending), move up, overwrite the last cell of row 0.
    let script = format!("{}{}zz\x1b[2;80Hq\x1bMW", full_row(), "y".repeat(80));
    let fixed = run(Switches::default(), 3, 80, &script);
    let s = screen(fixed.term());
    assert_eq!(s[0], format!("{}W", "x".repeat(79)));
    assert_eq!(s[1], format!("{}q", "y".repeat(79)));
    assert_eq!(s[2], "zz");
    assert!(wrapped(fixed.term(), 0), "row 0 keeps its continuation");
    assert!(wrapped(fixed.term(), 1), "row 1 keeps its continuation");
    let raw = run(index_off(), 3, 80, &script);
    assert_ne!(screen(raw.term()), s, "the engine wraps W down instead");
}
