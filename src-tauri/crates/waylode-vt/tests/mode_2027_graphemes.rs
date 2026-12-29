// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for DEC Private Mode 2027 (`?2027`) and Unicode 15+ grapheme clustering.

use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use waylode_vt::{grapheme_width, Switches, VtCore};

fn row_widths(core: &VtCore, row: i32) -> (usize, Vec<u8>) {
    let term = core.term();
    let cursor_x = term.grid().cursor.point.column.0;
    let line = &term.grid()[Line(row)];
    let mut widths = Vec::with_capacity(cursor_x);
    for col in 0..cursor_x {
        let cell = &line[Column(col)];
        let w = if cell.flags.contains(Flags::WIDE_CHAR) {
            2
        } else if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            0
        } else {
            1
        };
        widths.push(w);
    }
    (cursor_x, widths)
}

fn cell_text(core: &VtCore, row: i32, col: usize) -> String {
    let cell = &core.term().grid()[Line(row)][Column(col)];
    let mut s = String::new();
    s.push(cell.c);
    if let Some(extra) = cell.zerowidth() {
        s.extend(extra.iter());
    }
    s
}

#[test]
fn mode_2027_clusters_zwj_vs16_ri_and_skin_tones() {
    let cases = [
        ("👨‍👩‍👧‍👦x", "👨‍👩‍👧‍👦", 3, vec![2, 0, 1]),
        ("❤️x", "❤️", 3, vec![2, 0, 1]),
        ("🇺🇸x", "🇺🇸", 3, vec![2, 0, 1]),
        ("👍🏽x", "👍🏽", 3, vec![2, 0, 1]),
    ];

    for (stream, expected_cluster, expected_x, expected_widths) in cases {
        let mut core = VtCore::new(4, 40, 200);
        assert!(core.grapheme_clustering());
        core.feed(stream.as_bytes());
        assert_eq!(
            row_widths(&core, 0),
            (expected_x, expected_widths),
            "{stream}"
        );
        assert_eq!(cell_text(&core, 0, 0), expected_cluster, "{stream}");
        assert_eq!(cell_text(&core, 0, 2), "x", "{stream}");
        assert_eq!(grapheme_width(expected_cluster, true), 2);
    }
}

#[test]
fn mode_2027_unset_falls_back_to_single_scalar_and_reenable_restores_clustering() {
    let mut core = VtCore::new(4, 40, 200);
    assert!(core.grapheme_clustering());
    assert_eq!(core.decrpm_mode_2027(), "\x1b[?2027;1$y");

    core.feed(b"\x1b[?2027l");
    assert!(!core.grapheme_clustering());
    assert_eq!(core.decrpm_mode_2027(), "\x1b[?2027;2$y");

    core.feed("👨‍👩‍👧‍👦x".as_bytes());
    assert_eq!(row_widths(&core, 0), (9, vec![2, 0, 2, 0, 2, 0, 2, 0, 1]));

    let mut core2 = VtCore::new(4, 40, 200);
    core2.feed(b"\x1b[?2027l");
    core2.feed("❤️x".as_bytes());
    assert_eq!(row_widths(&core2, 0), (2, vec![1, 1]));

    core2.feed(b"\r\n\x1b[?2027h");
    assert!(core2.grapheme_clustering());
    assert_eq!(core2.decrpm_mode_2027(), "\x1b[?2027;1$y");
    core2.feed("❤️x".as_bytes());
    assert_eq!(row_widths(&core2, 1), (3, vec![2, 0, 1]));
}

#[test]
fn mode_2027_decrqm_emits_pty_write_event_and_respects_switches_none() {
    let mut core = VtCore::new(4, 40, 200);
    assert_eq!(core.dropped_requests(), 0);
    core.feed(b"\x1b[?2027$p");
    assert_eq!(core.dropped_requests(), 1);

    let mut raw = VtCore::with_switches(4, 40, 200, Switches::none());
    assert!(!raw.grapheme_clustering());
    assert_eq!(raw.decrpm_mode_2027(), "\x1b[?2027;0$y");
    raw.feed("👨‍👩‍👧‍👦x".as_bytes());
    assert_eq!(row_widths(&raw, 0), (9, vec![2, 0, 2, 0, 2, 0, 2, 0, 1]));
}
