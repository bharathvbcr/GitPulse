// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Test-only oracle: the app's vt100 screen mirror and its logical-line extractor.
//!
//! `extract_parser_logical_lines` below is copied from
//! src-tauri/src/terminal/orchestrate.rs:3465-3504 (main d14fbfb3a), with the parser built as
//! the app builds it (`vt100::Parser::new(rows, cols, PARSER_SCROLLBACK_ROWS)`,
//! orchestrate.rs:698, 1231). vt100 is the exact version the app links (0.18.1).

use std::num::NonZeroU16;

/// orchestrate.rs:78 (`MAX_READ_LINES * 2`, `MAX_READ_LINES` = 1000 at :64).
pub const PARSER_SCROLLBACK_ROWS: usize = 2_000;
/// orchestrate.rs:64.
pub const MAX_READ_LINES: usize = 1_000;

pub fn nz_u16(n: usize) -> NonZeroU16 {
    NonZeroU16::new(u16::try_from(n.max(1)).unwrap()).unwrap()
}

pub fn parser(rows: usize, cols: usize, scrollback: usize) -> vt100::Parser {
    vt100::Parser::new(nz_u16(rows), nz_u16(cols), scrollback)
}

/// Copied unchanged from orchestrate.rs:3465-3504.
pub fn extract_parser_logical_lines(parser: &vt100::Parser) -> Vec<String> {
    let mut logical_lines: Vec<String> = Vec::new();
    let mut screen = parser.screen().clone();
    let (rows_nz, cols_nz) = screen.size();
    let viewport_rows = usize::from(rows_nz.get());
    let cols = cols_nz.get();
    let sb_len = screen.scrollback_len();
    let total_physical_rows = sb_len + viewport_rows;
    let mut next_global_row = 0usize;
    let mut pending = String::new();

    while next_global_row < total_physical_rows {
        let (offset, skip) = if next_global_row <= sb_len {
            (sb_len - next_global_row, 0usize)
        } else {
            (0usize, next_global_row - sb_len)
        };
        screen.set_scrollback(offset);
        let window_rows: Vec<(String, bool)> = screen
            .rows(0, cols)
            .enumerate()
            .map(|(r, text)| (text, screen.row_wrapped(r as u16)))
            .collect();
        let count = window_rows.len().saturating_sub(skip);
        if count == 0 {
            break;
        }
        for (text, wrapped) in window_rows.into_iter().skip(skip) {
            pending.push_str(&text);
            if !wrapped {
                logical_lines.push(std::mem::take(&mut pending));
            }
        }
        next_global_row += count;
    }
    if !pending.is_empty() {
        logical_lines.push(pending);
    }
    logical_lines
}
