// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The two behaviour intercepts, each against the raw engine and with its
//! switch off (bake-off REPORT, check 2: SGR 21 and ESC[2J on the primary screen).

mod common;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use common::{cell, core, row_text, screen};
use waylode_vt::{Switches, VtCore};

fn with(sw: Switches, rows: usize, bytes: &str) -> VtCore {
    let mut c = core(rows, 10, 100, sw);
    c.feed(bytes.as_bytes());
    c
}

fn ed2_off() -> Switches {
    Switches {
        ed2_in_place: false,
        ..Switches::default()
    }
}

fn sgr21_off() -> Switches {
    Switches {
        sgr21_double_underline: false,
        ..Switches::default()
    }
}

#[test]
fn ed2_on_the_primary_screen_pushes_nothing_into_scrollback() {
    let script = "a\r\nb\x1b[2J";
    let raw = with(ed2_off(), 3, script);
    assert_eq!(
        raw.term().history_size(),
        2,
        "raw engine scrolls the two used rows into history"
    );
    let fixed = with(Switches::default(), 3, script);
    assert_eq!(fixed.term().history_size(), 0);
    assert_eq!(screen(fixed.term()), ["", "", ""].map(String::from));
    assert_eq!(
        screen(fixed.term()),
        screen(raw.term()),
        "visible screen is the same either way"
    );
}

#[test]
fn ed2_keeps_scrollback_that_was_already_there() {
    let lines: String = (0..10).map(|i| format!("line{i}\r\n")).collect();
    let script = format!("{lines}\x1b[2J");
    let before = with(Switches::default(), 4, &lines).term().history_size();
    assert!(before > 0);
    let fixed = with(Switches::default(), 4, &script);
    assert_eq!(fixed.term().history_size(), before);
    assert_eq!(row_text(fixed.term(), -(before as i32)), "line0");
    let raw = with(ed2_off(), 4, &script);
    assert!(
        raw.term().history_size() > before,
        "raw engine adds the screen to history"
    );
}

#[test]
fn ed2_keeps_the_cursor_and_the_background_colour() {
    let fixed = with(Switches::default(), 3, "ab\x1b[44m\x1b[2;4H\x1b[2J");
    let p = fixed.term().grid().cursor.point;
    assert_eq!((p.line.0, p.column.0), (1, 3));
    assert_eq!(
        cell(fixed.term(), 0, 0).bg,
        cell(fixed.term(), 2, 9).bg,
        "erased cells take the current background"
    );
    assert_ne!(
        cell(fixed.term(), 0, 0).bg,
        alacritty_terminal::vte::ansi::Color::Named(
            alacritty_terminal::vte::ansi::NamedColor::Background
        )
    );
}

#[test]
fn ed2_on_the_alternate_screen_is_unchanged() {
    let script = "p1\r\np2\x1b[?1049hq\r\nr\x1b[2J";
    let raw = with(ed2_off(), 3, script);
    let fixed = with(Switches::default(), 3, script);
    assert_eq!(fixed.term().history_size(), raw.term().history_size());
    assert_eq!(screen(fixed.term()), screen(raw.term()));
    // Back on the primary screen the content is what it was.
    let back = format!("{script}\x1b[?1049l");
    let (r, f) = (
        with(ed2_off(), 3, &back),
        with(Switches::default(), 3, &back),
    );
    assert_eq!(screen(f.term()), screen(r.term()));
    assert_eq!(screen(f.term())[0], "p1");
}

#[test]
fn ed0_ed1_and_ed3_are_not_intercepted() {
    for script in [
        "a\r\nb\r\nc\x1b[2;1H\x1b[J",
        "a\r\nb\r\nc\x1b[2;1H\x1b[1J",
        "a\r\nb\r\nc\r\nd\r\ne\x1b[3J",
    ] {
        let (r, f) = (
            with(ed2_off(), 3, script),
            with(Switches::default(), 3, script),
        );
        assert_eq!(screen(f.term()), screen(r.term()), "{script:?}");
        assert_eq!(
            f.term().history_size(),
            r.term().history_size(),
            "{script:?}"
        );
    }
}

#[test]
fn sgr21_selects_double_underline_and_leaves_bold() {
    let script = "\x1b[1m\x1b[21mx";
    let raw = with(sgr21_off(), 2, script);
    let rc = cell(raw.term(), 0, 0);
    assert!(!rc.flags.contains(Flags::BOLD), "raw engine cancels bold");
    assert!(
        !rc.flags.intersects(Flags::ALL_UNDERLINES),
        "and draws no underline"
    );
    let fixed = with(Switches::default(), 2, script);
    let fc = cell(fixed.term(), 0, 0);
    assert!(fc.flags.contains(Flags::DOUBLE_UNDERLINE));
    assert!(fc.flags.contains(Flags::BOLD));
}

#[test]
fn sgr21_does_not_disturb_neighbouring_attributes() {
    // 22 still cancels bold; 24 still cancels underline; 4:2 is still double underline.
    let f = with(
        Switches::default(),
        2,
        "\x1b[1m\x1b[22ma\x1b[21m\x1b[24mb\x1b[4:2mc",
    );
    assert!(!cell(f.term(), 0, 0).flags.contains(Flags::BOLD));
    assert!(!cell(f.term(), 0, 1).flags.intersects(Flags::ALL_UNDERLINES));
    assert!(cell(f.term(), 0, 2).flags.contains(Flags::DOUBLE_UNDERLINE));
    // 21 inside a multi-parameter SGR.
    let g = with(Switches::default(), 2, "\x1b[1;21;31mx");
    let gc = cell(g.term(), 0, 0);
    assert!(gc.flags.contains(Flags::BOLD | Flags::DOUBLE_UNDERLINE));
}

/// The five ED 2 probes and three SGR 21 probes of the bake-off REPORT, check 2
/// (xt/misc.mjs: name, columns, rows, bytes), run unchanged. xterm.js and
/// ghostty keep nothing of the screen in scrollback on ED 2; the raw engine does.
const ED2_PROBES: [(&str, usize, &str); 5] = [
    (
        "ed2-empty-screen-styled",
        3,
        "\x1b[3;48;5;99m\x1b[2J\x1b[0mz",
    ),
    ("ed2-empty-screen-plain", 3, "\x1b[2Jz"),
    ("ed2-after-two-lines", 4, "line1\r\nline2\r\n\x1b[2Jx"),
    (
        "ed2-after-full-screen-scrolled",
        4,
        "a\r\nb\r\nc\r\nd\r\ne\r\nf\r\n\x1b[2Jx",
    ),
    ("ed2-home-then-ed2", 4, "a\r\nb\x1b[H\x1b[2Jx"),
];

#[test]
fn report_ed2_probes() {
    for (name, rows, script) in ED2_PROBES {
        let mut raw = core(rows, 20, 100, ed2_off());
        raw.feed(script.as_bytes());
        let mut fixed = core(rows, 20, 100, Switches::default());
        fixed.feed(script.as_bytes());
        let before_ed2 = {
            let cut = script.rfind("\x1b[2J").expect("probe has ED 2");
            let mut c = core(rows, 20, 100, Switches::default());
            c.feed(&script.as_bytes()[..cut]);
            c.term().history_size()
        };
        assert_eq!(
            fixed.term().history_size(),
            before_ed2,
            "{name}: ED 2 must add nothing to scrollback"
        );
        assert!(
            raw.term().history_size() > before_ed2,
            "{name}: the raw engine pushes rows (the reason for the intercept): {} vs {before_ed2}",
            raw.term().history_size()
        );
        assert_eq!(
            screen(fixed.term()),
            screen(raw.term()),
            "{name}: visible screen is identical"
        );
        assert_eq!(
            fixed.term().grid().cursor.point,
            raw.term().grid().cursor.point,
            "{name}: cursor"
        );
    }
}

#[test]
fn report_sgr21_probes() {
    let f = |bytes: &str| with(Switches::default(), 3, bytes);
    let dbl = |c: &VtCore, col: usize| {
        cell(c.term(), 0, col)
            .flags
            .contains(Flags::DOUBLE_UNDERLINE)
    };
    let single = |c: &VtCore, col: usize| cell(c.term(), 0, col).flags.contains(Flags::UNDERLINE);
    // sgr21-then-text: x is double underlined, y (after SGR 24) is not.
    let a = f("\x1b[21mx\x1b[24my");
    assert!(dbl(&a, 0) && !dbl(&a, 1));
    // sgr4-then-sgr21-then-24: single, then double (replacing it), then none.
    let b = f("\x1b[4ma\x1b[21mb\x1b[24mc");
    assert!(single(&b, 0) && !dbl(&b, 0));
    assert!(dbl(&b, 1) && !single(&b, 1));
    assert!(!dbl(&b, 2) && !single(&b, 2));
    // sgr21-then-22: bold and double underline, then 22 cancels bold only.
    let c = f("\x1b[1m\x1b[21ma\x1b[22mb");
    assert!(cell(c.term(), 0, 0).flags.contains(Flags::BOLD) && dbl(&c, 0));
    assert!(!cell(c.term(), 0, 1).flags.contains(Flags::BOLD) && dbl(&c, 1));
    // And the raw engine fails each of them, which is why the intercept exists.
    let raw = with(sgr21_off(), 3, "\x1b[21mx");
    assert!(!cell(raw.term(), 0, 0)
        .flags
        .contains(Flags::DOUBLE_UNDERLINE));
}
