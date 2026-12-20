// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
        end_pending_wrap: false,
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
fn ed1_on_row_1_clears_a_flagged_row_0_and_its_flag() {
    // Row 0 is full and continued into row 1; the cursor is on row 1.
    let script = "abcdefgh\x1b[2;2H\x1b[1J";
    let raw = run(ed1_off(), 2, 4, script);
    assert!(wrapped(raw.term(), 0));
    assert_eq!(screen(raw.term())[0], "abcd", "engine: row 0 survives");
    let fixed = run(Switches::default(), 2, 4, script);
    assert_eq!(screen(fixed.term()), ["", "  gh"].map(String::from));
    assert!(
        !wrapped(fixed.term(), 0),
        "a cleared row is not a continued one"
    );
}

#[test]
fn ed1_on_row_1_clears_row_0_on_the_alternate_screen() {
    let script = "\x1b[?1049habcd\r\nefgh\r\nijkl\x1b[2;2H\x1b[1J";
    let raw = run(ed1_off(), 3, 4, script);
    assert_eq!(
        screen(raw.term())[0],
        "abcd",
        "engine bug on the alternate screen too"
    );
    let fixed = run(Switches::default(), 3, 4, script);
    assert_eq!(screen(fixed.term()), ["", "  gh", "ijkl"].map(String::from));
}

#[test]
fn ed1_on_row_1_gives_row_0_the_current_background() {
    // Cleared cells take the cursor's background, as on rows the engine does clear.
    let script = "abcd\r\nefgh\r\nijkl\x1b[44m\x1b[2;2H\x1b[1J";
    let fixed = run(Switches::default(), 3, 4, script);
    let on_row_2 = run(
        Switches::default(),
        3,
        4,
        "abcd\r\nefgh\r\nijkl\x1b[44m\x1b[3;2H\x1b[1J",
    );
    assert_eq!(
        common::cell(fixed.term(), 0, 0).bg,
        common::cell(on_row_2.term(), 0, 0).bg,
        "row 0 is cleared with the same background the engine uses from row 2"
    );
    assert_ne!(
        common::cell(fixed.term(), 0, 0).bg,
        common::cell(run(Switches::default(), 3, 4, "abcd").term(), 0, 3).bg,
        "the background is the coloured one, not the default"
    );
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

/// Row 0 filled (a wrap pending), then `op`, then B. Returns (shipping, engine) screens.
fn after_pending(op: &str, rows: usize) -> (VtCore, VtCore) {
    let script = format!("{}{op}B", full_row());
    (
        run(Switches::default(), rows, 80, &script),
        run(pending_off(), rows, 80, &script),
    )
}

fn pending_off() -> Switches {
    Switches {
        end_pending_wrap: false,
        ..Switches::default()
    }
}

#[test]
fn character_edits_end_a_pending_wrap() {
    // ICH, DCH and ECH act on the last column and leave B there, in the same row.
    for (name, op, last_cell) in [
        ("ICH", "\x1b[@", " "),
        ("DCH", "\x1b[P", " "),
        ("ECH", "\x1b[X", " "),
    ] {
        let (fixed, raw) = after_pending(op, 3);
        let s = screen(fixed.term());
        assert_eq!(
            s[0],
            format!("{}B", "x".repeat(79)),
            "{name}: B overwrites the last cell (was {last_cell:?}); no wrap"
        );
        assert_eq!(s[1], "", "{name}");
        assert!(!wrapped(fixed.term(), 0), "{name}");
        assert_eq!(
            screen(raw.term())[1],
            "B",
            "{name}: the engine still wraps B onto the next row"
        );
    }
}

#[test]
fn line_edits_end_a_pending_wrap() {
    // IL at row 0 pushes the filled row down; DL on a filled row 1 pulls row 2 up. B lands in
    // the last column of the cursor row, the cursor column the engine keeps.
    let (fixed, raw) = after_pending("\x1b[L", 3);
    let s = screen(fixed.term());
    assert_eq!(s[0], format!("{}B", " ".repeat(79)), "IL");
    assert_eq!(s[1], full_row(), "IL moved the filled row down");
    assert!(!wrapped(fixed.term(), 0), "IL");
    assert_eq!(
        screen(raw.term())[0],
        "",
        "IL: the engine wraps B away from the cursor row"
    );

    let script = format!("\x1b[2;1H{}\x1b[MB", full_row());
    let fixed = run(Switches::default(), 3, 80, &script);
    let raw = run(pending_off(), 3, 80, &script);
    assert_eq!(
        screen(fixed.term())[1],
        format!("{}B", " ".repeat(79)),
        "DL"
    );
    assert_eq!(
        screen(raw.term())[2],
        "B",
        "DL: the engine wraps B to the row below"
    );
}

fn dch(sw: Switches, cols: usize, script: &str) -> String {
    screen(run(sw, 1, cols, script).term())[0].clone()
}

fn dch_off() -> Switches {
    Switches {
        dch_clamp_count: false,
        ..Switches::default()
    }
}

#[test]
fn dch_never_deletes_cells_left_of_the_cursor() {
    // ESC[2P in the last column: one cell is left of the margin to delete.
    let at_margin = "abcdefghij\x1b[1;10H\x1b[2P";
    assert_eq!(
        dch(dch_off(), 10, at_margin),
        "abcdefgh",
        "engine: erases the cell to the left"
    );
    assert_eq!(dch(Switches::default(), 10, at_margin), "abcdefghi");
    // A count far past the margin, from the middle of the row.
    let far = "abcdefghij\x1b[1;6H\x1b[9P";
    assert_eq!(
        dch(dch_off(), 10, far),
        "a",
        "engine: clears from the row end back past the cursor"
    );
    assert_eq!(dch(Switches::default(), 10, far), "abcde");
    // Within bounds nothing changes.
    let within = "abcdefghij\x1b[1;3H\x1b[2P";
    assert_eq!(dch(Switches::default(), 10, within), "abefghij");
    assert_eq!(dch(dch_off(), 10, within), "abefghij");
    // At a pending wrap the cursor is on the last column: one cell goes, then B lands there.
    let pending = "abcdefghij\x1b[2PB";
    assert_eq!(dch(Switches::default(), 10, pending), "abcdefghiB");
}
