//! Round-trip and behavioral tests for `VtCore::serialize_snapshot`.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use waylode_vt::VtCore;

#[test]
fn snapshot_restores_scrollback_beyond_512_kib_cleanly() {
    let rows = 24;
    let cols = 80;
    let scrollback = 10_000;
    let mut src = VtCore::new(rows, cols, scrollback);

    // Write > 1 MiB of distinct numbered lines (8000 lines * ~140 bytes? Wait:
    // keep line count under 10_000 scrollback rows so every single line is retained).
    // 8000 lines of 72 chars + "\r\n" = ~592 KiB, or 4000 lines of 140 chars (wrapping
    // to 2 rows each = 8000 rows) = ~568 KiB. Let's write 1.1 MiB using SGR-colored
    // lines (each ~140 bytes on wire, 1 row of 70 visible chars, 8500 lines = 1.19 MiB!).
    let total_lines = 8_500usize;
    let mut total_bytes = 0usize;
    for i in 0..total_lines {
        let line = format!(
            "\x1b[32mLINE-{i:05}\x1b[0m \x1b[36mpayload-padding-0123456789-abcdef-0123456789-xyz\x1b[0m\r\n"
        );
        total_bytes += line.len();
        src.feed(line.as_bytes());
    }
    assert!(
        total_bytes > 512 * 1024,
        "test must exceed 512 KiB (got {total_bytes})"
    );

    let snapshot = src.serialize_snapshot();
    let mut dst = VtCore::new(rows, cols, scrollback);
    dst.feed(&snapshot);

    let src_lines = src.logical_lines();
    let dst_lines = dst.logical_lines();
    assert_eq!(dst_lines, src_lines);
    assert!(
        dst_lines.iter().any(|l| l.starts_with("LINE-00000 ")),
        "earliest retained line beyond 512 KiB must survive"
    );
    assert!(
        dst_lines
            .iter()
            .any(|l| l.starts_with(&format!("LINE-{:05} ", total_lines - 1))),
        "latest line must survive"
    );
}

#[test]
fn snapshot_restores_alternate_screen_modes_cursor_and_title() {
    let mut src = VtCore::new(24, 80, 1000);
    // Primary screen content + scrollback + title.
    for i in 0..40 {
        src.feed(format!("primary-row-{i:02}\r\n").as_bytes());
    }
    src.feed(b"\x1b]0;Waylode TUI Session\x07");

    // Enter alternate screen, enable bracketed paste, SGR mouse tracking + motion,
    // hide cursor, draw on alt screen, position cursor.
    // (Note: DECSET 1000/1002/1003 are mutually exclusive; 1003 supersedes 1000.)
    src.feed(b"\x1b[?1049h");
    src.feed(b"\x1b[?2004h\x1b[?1003h\x1b[?1006h\x1b[?25l");
    src.feed(b"\x1b[3;5H\x1b[1;38;2;255;128;64mALT-HEADER\x1b[0m");
    src.feed(b"\x1b[10;15H");

    let snapshot = src.serialize_snapshot();
    let mut dst = VtCore::new(24, 80, 1000);
    dst.feed(&snapshot);

    assert_eq!(dst.title().as_deref(), Some("Waylode TUI Session"));
    let mode = *dst.term().mode();
    assert!(mode.contains(TermMode::ALT_SCREEN), "ALT_SCREEN lost");
    assert!(
        mode.contains(TermMode::BRACKETED_PASTE),
        "BRACKETED_PASTE lost"
    );
    assert!(mode.contains(TermMode::MOUSE_MOTION), "MOUSE_MOTION lost");
    assert!(mode.contains(TermMode::SGR_MOUSE), "SGR_MOUSE lost");
    assert!(
        !mode.contains(TermMode::SHOW_CURSOR),
        "cursor should stay hidden"
    );

    // Verify alt screen content & RGB foreground color.
    let cell = &dst.term().grid()[Line(2)][Column(4)];
    assert_eq!(cell.c, 'A');
    assert_eq!(
        cell.fg,
        Color::Spec(Rgb {
            r: 255,
            g: 128,
            b: 64
        })
    );
    assert!(cell.flags.contains(Flags::BOLD));

    // Verify alt cursor position (row 10, col 15 -> 0-based 9, 14).
    assert_eq!(dst.term().grid().cursor.point.line, Line(9));
    assert_eq!(dst.term().grid().cursor.point.column, Column(14));

    // Leave alternate screen in dst and verify primary scrollback survived!
    dst.feed(b"\x1b[?1049l");
    let primary = dst.logical_lines();
    assert!(
        primary.iter().any(|l| l == "primary-row-00"),
        "primary scrollback row 0 must survive alt-screen round-trip: {primary:?}"
    );
    assert!(
        primary.iter().any(|l| l == "primary-row-39"),
        "primary scrollback row 39 must survive alt-screen round-trip: {primary:?}"
    );
}

#[test]
fn snapshot_preserves_soft_wraps_and_sgr_colors() {
    let mut src = VtCore::new(10, 20, 100);
    // 35-char word wraps across two 20-col rows with WRAPLINE.
    src.feed(b"\x1b[31;44m");
    src.feed(b"0123456789abcdefghijKLMNOPQRST");
    src.feed(b"\x1b[0m\r\nsecond");

    let snapshot = src.serialize_snapshot();
    let mut dst = VtCore::new(10, 20, 100);
    dst.feed(&snapshot);

    assert_eq!(dst.logical_lines(), src.logical_lines());
    assert!(dst.term().grid()[Line(0)][Column(19)]
        .flags
        .contains(Flags::WRAPLINE));
    let cell = &dst.term().grid()[Line(0)][Column(0)];
    assert_eq!(cell.fg, Color::Named(NamedColor::Red));
    assert_eq!(cell.bg, Color::Named(NamedColor::Blue));
}

#[test]
fn snapshot_emits_no_queries_and_triggers_zero_replies() {
    let mut src = VtCore::new(24, 80, 100);
    // Feed queries into src (suppressed by Listener).
    src.feed(b"hello\x1b[6n\x1b[c\x1b]10;?\x07world");
    assert!(src.dropped_requests() >= 3);

    let snapshot = src.serialize_snapshot();
    let mut dst = VtCore::new(24, 80, 100);
    dst.feed(&snapshot);
    assert_eq!(
        dst.dropped_requests(),
        0,
        "serialized snapshot must never contain terminal queries"
    );
}

#[test]
fn snapshot_after_stop_sync_closes_dec_2026_cleanly() {
    let mut src = VtCore::new(10, 40, 100);
    src.feed(b"before\r\n");
    // Open DEC 2026 synchronized update without closing it.
    src.feed(b"\x1b[?2026hsynced-frame");
    assert!(src.sync_deadline().is_some());
    assert!(src.applied() < src.fed());

    src.stop_sync();
    assert!(src.sync_deadline().is_none());
    assert_eq!(src.applied(), src.fed());

    let snapshot = src.serialize_snapshot();
    let mut dst = VtCore::new(10, 40, 100);
    dst.feed(&snapshot);

    // Subsequent live bytes including the late ESU closer must apply cleanly.
    let tail = b"-tail\x1b[?2026l\r\nafter";
    src.feed(tail);
    dst.feed(tail);

    assert_eq!(dst.logical_lines(), src.logical_lines());
    assert_eq!(dst.term().screen_lines(), 10);
}
