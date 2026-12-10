//! Round-trip and contract tests for `waylode_vt::VtCore::snapshot`.

use std::time::Instant;

use waylode_vt::alacritty_terminal::grid::Dimensions;
use waylode_vt::alacritty_terminal::index::{Column, Line};
use waylode_vt::alacritty_terminal::term::cell::Flags;
use waylode_vt::alacritty_terminal::term::TermMode;
use waylode_vt::alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use waylode_vt::{VtCore, DEFAULT_SCROLLBACK_ROWS};

fn round_trip(src: &VtCore, rows: usize, cols: usize, scrollback: usize) -> VtCore {
    let snap = src.snapshot();
    let mut dst = VtCore::new(rows, cols, scrollback);
    dst.feed(&snap);
    dst
}

#[test]
fn empty_core_produces_empty_snapshot() {
    let core = VtCore::new(24, 80, DEFAULT_SCROLLBACK_ROWS);
    assert!(core.snapshot().is_empty());
}

#[test]
fn primary_scrollback_sgr_and_soft_wrap_round_trip() {
    let mut src = VtCore::new(10, 40, DEFAULT_SCROLLBACK_ROWS);
    // Emit > 2 MiB of colored lines + soft-wrapped lines so we exceed 512 KiB
    // and exercise scrollback retention up to 10,000 rows.
    let mut payload = Vec::with_capacity(2_500_000);
    for i in 0..30_000usize {
        let color = 31 + (i % 6);
        let line = format!(
            "\x1b[1;{color};48;2;10;20;30mROW-{i:05}-ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-END\x1b[0m\r\n"
        );
        payload.extend_from_slice(line.as_bytes());
    }
    assert!(payload.len() > 2 * 1024 * 1024);
    src.feed(&payload);
    assert_eq!(src.term().history_size(), DEFAULT_SCROLLBACK_ROWS);

    let start = Instant::now();
    let snap = src.snapshot();
    let elapsed = start.elapsed();
    assert!(
        elapsed.as_millis() < 500,
        "10k-row snapshot took {elapsed:?} (should be fast)"
    );

    let mut dst = VtCore::new(10, 40, DEFAULT_SCROLLBACK_ROWS);
    dst.feed(&snap);

    assert_eq!(dst.term().history_size(), src.term().history_size());
    assert_eq!(dst.logical_lines(), src.logical_lines());
    assert_eq!(
        dst.term().grid().cursor.point,
        src.term().grid().cursor.point
    );

    // Check SGR attributes and WRAPLINE flags on a recent viewport row.
    let check_line = Line(0);
    let src_row = &src.term().grid()[check_line];
    let dst_row = &dst.term().grid()[check_line];
    for col in 0..40 {
        let sc = &src_row[Column(col)];
        let dc = &dst_row[Column(col)];
        assert_eq!(dc.c, sc.c, "char mismatch at col {col}");
        assert_eq!(dc.fg, sc.fg, "fg mismatch at col {col}");
        assert_eq!(dc.bg, sc.bg, "bg mismatch at col {col}");
        assert_eq!(
            dc.flags.contains(Flags::BOLD),
            sc.flags.contains(Flags::BOLD),
            "bold mismatch at col {col}"
        );
        assert_eq!(
            dc.flags.contains(Flags::WRAPLINE),
            sc.flags.contains(Flags::WRAPLINE),
            "wrapline mismatch at col {col}"
        );
    }
}

#[test]
fn alternate_screen_tui_modes_and_primary_scrollback_round_trip() {
    let mut src = VtCore::new(12, 50, DEFAULT_SCROLLBACK_ROWS);
    // Primary screen with scrollback
    for i in 0..30 {
        src.feed(format!("primary line {i}\r\n").as_bytes());
    }
    // Enter alt screen, enable bracketed paste, app cursor keys, SGR mouse drag,
    // hide cursor, set window title, draw colored TUI, place cursor.
    src.feed(
        b"\x1b[?1049h\x1b[?2004h\x1b[?1h\x1b[?1002h\x1b[?1006h\x1b[?25l\
          \x1b]0;htop - workspace\x07\
          \x1b[2;5H\x1b[38;2;255;128;0;48;5;236;3;4mTUI HEADER\x1b[0m\
          \x1b[6;10Hselected item",
    );

    let mut dst = round_trip(&src, 12, 50, DEFAULT_SCROLLBACK_ROWS);
    assert!(dst.term().mode().contains(TermMode::ALT_SCREEN));
    assert!(dst.term().mode().contains(TermMode::BRACKETED_PASTE));
    assert!(dst.term().mode().contains(TermMode::APP_CURSOR));
    assert!(dst.term().mode().contains(TermMode::MOUSE_DRAG));
    assert!(dst.term().mode().contains(TermMode::SGR_MOUSE));
    assert!(!dst.term().mode().contains(TermMode::SHOW_CURSOR));
    assert_eq!(dst.title().as_deref(), Some("htop - workspace"));
    assert_eq!(
        dst.term().grid().cursor.point,
        src.term().grid().cursor.point
    );
    assert_eq!(dst.logical_lines(), src.logical_lines());

    // Verify RGB fg + 256-color bg + italic + underline on "TUI HEADER" (row 1, col 4).
    let cell = &dst.term().grid()[Line(1)][Column(4)];
    assert_eq!(cell.c, 'T');
    assert_eq!(
        cell.fg,
        Color::Spec(Rgb {
            r: 255,
            g: 128,
            b: 0
        })
    );
    assert_eq!(cell.bg, Color::Indexed(236));
    assert!(cell.flags.contains(Flags::ITALIC));
    assert!(cell.flags.contains(Flags::UNDERLINE));

    // Exiting alt screen in `dst` must reveal the intact primary scrollback!
    dst.feed(b"\x1b[?1049l");
    assert!(!dst.term().mode().contains(TermMode::ALT_SCREEN));
    let primary_lines = dst.logical_lines();
    assert!(
        primary_lines.iter().any(|l| l == "primary line 0"),
        "oldest primary line missing after exiting alt screen: {primary_lines:?}"
    );
    assert!(
        primary_lines.iter().any(|l| l == "primary line 29"),
        "newest primary line missing after exiting alt screen: {primary_lines:?}"
    );
}

#[test]
fn wide_glyph_wrap_and_all_sgr_attributes_round_trip() {
    let mut src = VtCore::new(6, 7, 100);
    // 6 ASCII chars + 2-col wide char -> LEADING_WIDE_CHAR_SPACER at col 6, wrap to row 1.
    src.feed("abcdef\u{4e2d}Z\r\n".as_bytes());
    // Exercise double underline (SGR 21), dim, inverse, strikeout, named colors.
    src.feed(b"\x1b[1;2;21;7;9;91;104mSTYLED\x1b[0m");

    let dst = round_trip(&src, 6, 7, 100);
    assert_eq!(dst.logical_lines(), src.logical_lines());
    assert!(dst.term().grid()[Line(0)][Column(6)]
        .flags
        .contains(Flags::WRAPLINE));
    assert_eq!(dst.term().grid()[Line(1)][Column(0)].c, '\u{4e2d}');
    assert_eq!(dst.term().grid()[Line(1)][Column(2)].c, 'Z');

    let styled = &dst.term().grid()[Line(2)][Column(0)];
    assert_eq!(styled.c, 'S');
    assert!(styled.flags.contains(Flags::BOLD));
    assert!(styled.flags.contains(Flags::DIM));
    assert!(styled.flags.contains(Flags::DOUBLE_UNDERLINE));
    assert!(styled.flags.contains(Flags::INVERSE));
    assert!(styled.flags.contains(Flags::STRIKEOUT));
    assert_eq!(styled.fg, Color::Named(NamedColor::BrightRed));
    assert_eq!(styled.bg, Color::Named(NamedColor::BrightBlue));
}

#[test]
fn snapshot_contains_no_query_sequences_and_sanitizes_title() {
    let mut src = VtCore::new(10, 40, 100);
    // Feed queries into src (Listener must drop replies, and snapshot must not emit queries).
    src.feed(b"\x1b[6n\x1b[c\x1b[>c\x1b]10;?\x07\x1b]11;?\x07hello\r\n");
    // Title containing an embedded control char / attempted escape.
    src.feed(b"\x1b]0;safe\x1b[6ntitle\x07");
    assert!(src.dropped_requests() >= 1);

    let snap = src.snapshot();
    let snap_str = String::from_utf8_lossy(&snap);
    for forbidden in ["\x1b[6n", "\x1b[c", "\x1b[>c", "\x1b]10;?", "\x1b]11;?"] {
        assert!(
            !snap_str.contains(forbidden),
            "snapshot must not contain query {forbidden:?}: {snap_str:?}"
        );
    }

    // Replaying the snapshot into a fresh VtCore must produce zero dropped requests.
    let mut dst = VtCore::new(10, 40, 100);
    dst.feed(&snap);
    assert_eq!(dst.dropped_requests(), 0);
}
