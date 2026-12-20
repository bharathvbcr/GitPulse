// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Logical-line extraction: the same output contract as the app's
//! `extract_parser_logical_lines` (src-tauri/src/terminal/orchestrate.rs), over the
//! engine grid instead of a vt100 screen.
//!
//! The contract matches the vt100 extractor except in one place, which callers can see (the
//! last bullet): a swap is therefore not caller-neutral. Plan for M2: Wait's pattern check
//! (orchestrate.rs:4297, 4315) and Read's `grep` (:3515, reached from :5519 and :5524) test `contains(pat)` on lines
//! that used to keep written trailing spaces. They get a matcher that tries the literal
//! pattern first and, when the pattern ends in spaces, also the pattern with those spaces
//! trimmed anchored at the end of a line. A prompt such as `"$ "` then still matches the
//! trimmed line `"user$"`.
//!
//! Contract:
//!
//! * Rows are read oldest first: the whole history, then the visible screen.
//! * A row whose last cell carries the continuation flag (`WRAPLINE`) is joined to the next
//!   row; every other row ends a line. Blank rows are kept, as empty strings. Nothing here
//!   drops trailing blank lines (the callers do) and nothing caps the count: the history
//!   depth is the `scrollback` the core was built with (the app uses
//!   `PARSER_SCROLLBACK_ROWS` = 2000, orchestrate.rs:78) and the caller's cap
//!   (`MAX_READ_LINES` = 1000, orchestrate.rs:64) is applied after redaction.
//! * A trailing joined run that never saw a row without the flag is still emitted, if it is
//!   not empty.
//! * Row text has the second cell of a wide glyph skipped, and the blank cell the engine
//!   leaves in the last column when a wide glyph wraps. A spacer flag left behind by an erase
//!   (no wide glyph before it) is an ordinary blank column. A tab the engine stored in a cell
//!   reads as a space, as vt100's unwritten cells do.
//! * A row that ends a line has its trailing spaces removed. vt100 keeps spaces that were
//!   written and drops only cells never written; the engine cannot tell the two apart, so
//!   a written trailing space on the last row of a line is not reproduced. A row that
//!   continues into the next one is never trimmed, so a space at a wrap boundary survives.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::Term;

fn push_row_text(row: &Row<Cell>, columns: usize, continues: bool, out: &mut String) {
    let start = out.len();
    for col in 0..columns {
        let cell = &row[Column(col)];
        // A spacer is the second half of the wide glyph just before it, or the blank the
        // engine leaves in the last column when a wide glyph wraps. Erases do not repair wide
        // pairs (ECH on a glyph's first half leaves its spacer flagged), so a spacer with no
        // wide glyph before it is an ordinary blank column and is kept.
        let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && col > 0
            && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
        let margin_blank =
            cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == columns;
        if second_half || margin_blank {
            continue;
        }
        out.push(if cell.c == '\t' { ' ' } else { cell.c });
        if let Some(extra) = cell.zerowidth() {
            out.extend(extra.iter());
        }
    }
    if !continues {
        let kept = out[start..].trim_end_matches(' ').len();
        out.truncate(start + kept);
    }
}

/// History plus screen of `term`, joined into logical lines by the continuation flag.
pub fn logical_lines<L: EventListener>(term: &Term<L>) -> Vec<String> {
    let columns = term.columns();
    let top = -(term.history_size() as i32);
    let bottom = term.screen_lines() as i32;
    let mut lines = Vec::new();
    let mut pending = String::new();
    for line in top..bottom {
        let row = &term.grid()[Line(line)];
        let continues = row[Column(columns - 1)].flags.contains(Flags::WRAPLINE);
        push_row_text(row, columns, continues, &mut pending);
        if !continues {
            lines.push(std::mem::take(&mut pending));
        }
    }
    if !pending.is_empty() {
        lines.push(pending);
    }
    lines
}
