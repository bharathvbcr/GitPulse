// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What `differential.ts` cannot compare with xterm.js: what the engine does otherwise on purpose, and
//! what only the page around xterm.js provides, like selection.

use waylode_term_core::grid::{PALETTE_SLOTS, RgbColor, RowBuf, TermColor, TermGrid};
use waylode_term_vt::{Event, Terminal, Unit};

fn term(cols: usize, rows: usize, output: &str) -> Terminal {
    let mut term = Terminal::new(cols, rows, 100);
    term.feed(output.as_bytes());
    term
}

fn row(term: &Terminal, index: usize) -> (String, bool) {
    let mut text = String::new();
    let wrapped = term.row_text(index, false, &mut text, &mut Vec::new());
    (text, wrapped.expect("a row"))
}

/// The events since the last call, one word each.
fn events(term: &mut Terminal) -> Vec<String> {
    let mut out = Vec::new();
    term.drain_events(|event| {
        out.push(match event {
            Event::Reply(bytes) => format!(
                "reply {}",
                String::from_utf8_lossy(bytes).replace('\x1b', "^")
            ),
            Event::Osc {
                code,
                payload,
                anchor,
                row,
            } => {
                format!(
                    "osc {code} {} #{anchor} @{row}",
                    String::from_utf8_lossy(payload)
                )
            }
            Event::Title(title) => format!("title {title}"),
            Event::Bell => "bell".to_owned(),
            Event::Anchor { id, row } => format!("anchor #{id} {row:?}"),
        });
    });
    out
}

/* ------------------------------------------- on purpose not as in xterm.js */

#[test]
fn erasing_to_the_cursor_ends_the_wrapping_of_the_next_row() {
    // The rows above keep xterm from finding the right one.
    let mut t = term(4, 3, "\r\n\r\n\r\n\r\nabcdefgh\x1b[A\x1b[4G\x1b[1J");
    assert_eq!(row(&t, t.history_rows() + 1), (String::new(), false));
    assert_eq!(row(&t, t.history_rows() + 2), ("efgh".to_owned(), false));
    t.feed(b"\x1b[2J");
}

#[test]
fn sgr_59_takes_the_underline_back_to_the_text_colour() {
    let t = term(4, 1, "\x1b[4;58;5;3ma\x1b[59mb");
    let mut buf = RowBuf::default();
    t.read_row(0, &mut buf);
    let colors = [0, 1].map(|col| buf.style(buf.cells[col]).underline);
    assert_eq!(colors, [Some(TermColor::Indexed(3)), None]);
}

#[test]
fn a_reset_shows_the_cursor_and_ends_newline_mode() {
    let t = term(9, 3, "\x1b[?25l\x1b[20h\x1bcab\n");
    assert!(t.cursor().visible);
    assert_eq!(t.cursor().col, 2);
}

/* --------------------------------------------------------------- selection */

fn selected(output: &str, unit: Unit, from: (i32, usize, bool), to: (i32, usize, bool)) -> String {
    let mut t = term(10, 4, output);
    t.select_begin(from.0, from.1, from.2, unit);
    t.select_extend(to.0, to.1, to.2);
    t.selection_text()
}

#[test]
fn cells_are_selected_from_their_nearer_side() {
    let text = "0123456789abc\r\nxyz";
    let cell = |from, to| selected(text, Unit::Cell, from, to);
    assert_eq!(cell((0, 1, false), (0, 3, false)), "12");
    assert_eq!(cell((0, 1, true), (0, 3, true)), "23");
    assert_eq!(cell((0, 3, true), (0, 1, true)), "23");
    assert_eq!(cell((0, 2, false), (0, 2, true)), "2");
    assert_eq!(cell((0, 2, true), (0, 2, true)), "");
    // Row 1 goes on from row 0; row 2 is a line of its own.
    assert_eq!(cell((0, 8, false), (2, 1, false)), "89abc\nx");
    assert_eq!(cell((2, 0, true), (0, 9, false)), "9abc\nx");
}

#[test]
fn words_and_lines_grow_by_their_own_kind() {
    let text = "ab (cd-ef) \u{4e2d}\u{6587}x  end";
    assert_eq!(
        selected(text, Unit::Word, (0, 5, false), (0, 5, false)),
        "cd-ef"
    );
    assert_eq!(
        selected(text, Unit::Word, (0, 3, false), (0, 3, false)),
        "("
    );
    // Over the end of the row, from either half of a wide character.
    for col in 1..5 {
        assert_eq!(
            selected(text, Unit::Word, (1, col, false), (1, col, true)),
            "\u{4e2d}\u{6587}x",
            "{col}"
        );
    }
    assert_eq!(
        selected(text, Unit::Word, (0, 5, false), (0, 0, false)),
        "ab (cd-ef"
    );
    assert_eq!(
        selected(text, Unit::Word, (0, 0, false), (0, 5, false)),
        "ab (cd-ef"
    );
    assert_eq!(
        selected(
            "wrapped word over\r\nnext",
            Unit::Word,
            (0, 8, false),
            (0, 8, false)
        ),
        "word"
    );
    assert_eq!(
        selected(
            "wrapped word over\r\nnext",
            Unit::Line,
            (1, 0, false),
            (1, 0, false)
        ),
        "wrapped word over"
    );
    assert_eq!(
        selected(
            "one\r\ntwo\r\nsix",
            Unit::Line,
            (2, 0, false),
            (1, 2, false)
        ),
        "two\nsix"
    );
}

#[test]
fn a_block_takes_the_same_columns_of_every_row() {
    let text = "0123\r\nab\r\n4567";
    assert_eq!(
        selected(text, Unit::Block, (0, 1, false), (2, 2, true)),
        "12\nb\n56"
    );
    assert_eq!(
        selected(text, Unit::Block, (2, 2, true), (0, 1, false)),
        "12\nb\n56"
    );
    assert_eq!(
        selected(text, Unit::Block, (0, 2, true), (2, 1, false)),
        "12\nb\n56"
    );
    assert_eq!(
        selected("0123456789ab", Unit::Block, (0, 0, false), (1, 1, true)),
        "01\nab"
    );
}

#[test]
fn the_selection_stays_on_its_text() {
    let mut t = Terminal::new(5, 2, 2);
    t.feed(b"one\r\ntwo");
    t.select_rows(0, 1);
    assert_eq!(t.selection_range(), Some((0, 0, 1, 5)));
    t.feed(b"\r\nsix\r\nten");
    assert_eq!(
        (t.selection_text(), t.history_rows()),
        ("one\ntwo".to_owned(), 2)
    );
    assert_eq!(
        (t.selected_cols(-1), t.selected_cols(0)),
        (Some((0, 5)), None)
    );
    // The oldest row goes, and with it its part of the selection.
    t.feed(b"\r\n");
    assert_eq!(
        (t.selection_text(), t.selection_range()),
        ("two".to_owned(), Some((0, 0, 0, 5)))
    );
    t.feed(b"\r\n");
    assert!(!t.has_selection());
    assert_eq!(
        (t.selection_text(), t.selection_range()),
        (String::new(), None)
    );
}

#[test]
fn what_replaces_the_rows_ends_the_selection() {
    for change in ["\x1b[?1049h", "\x1bc"] {
        let mut t = term(5, 2, "one\r\ntwo\r\nsix");
        t.select_all();
        assert_eq!(t.selection_text(), "one\ntwo\nsix");
        t.feed(change.as_bytes());
        assert!(!t.has_selection(), "{change:?}");
    }
    let mut t = term(5, 2, "one");
    t.select_all();
    t.resize(5, 3);
    assert!(t.has_selection());
    t.resize(4, 3);
    assert!(!t.has_selection());
    // Rows cut off the bottom leave the selection too.
    let mut t = term(5, 4, "one\x1b[Htop");
    t.select_all();
    t.resize(5, 2);
    assert_eq!(t.selection_range(), Some((0, 0, 1, 5)));
    t.select_rows(9, 7);
    t.select_none();
    assert!(!t.has_selection());
}

#[test]
fn selection_and_search_ask_for_a_new_frame() {
    let mut t = term(9, 2, "one two");
    let mut last = t.revision();
    let mut moved = |t: &Terminal| {
        let moved = t.revision() != last;
        last = t.revision();
        moved
    };
    t.select_begin(0, 0, false, Unit::Word);
    assert!(moved(&t));
    t.select_extend(0, 5, false);
    assert!(moved(&t));
    t.select_none();
    assert!(moved(&t));
    t.find("one", true, false, false, false, false);
    assert!(moved(&t));
    assert!(!moved(&t));
}

/* ------------------------------------------------------------------ search */

#[test]
fn matches_show_on_every_row_they_touch() {
    let mut t = term(4, 3, "xxabcdefab");
    let found = t.find("abcdef", true, false, false, false, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 1, Some((0, 2, 1, 4)), false)
    );
    let on = |t: &Terminal, line| {
        let mut out = Vec::new();
        t.matches_on(line, |from, to, active| out.push((from, to, active)));
        out
    };
    assert_eq!(
        (on(&t, 0), on(&t, 1), on(&t, 2)),
        (vec![(2, 4, true)], vec![(0, 4, true)], vec![])
    );
    // Another query starts from where the last one was found; the next one back is the last of all.
    assert_eq!(t.find("ab", true, true, false, false, false).index, 0);
    assert_eq!(t.find("ab", true, true, false, false, false).index, 1);
    assert_eq!(
        (on(&t, 0), on(&t, 2)),
        (vec![(2, 4, false)], vec![(0, 2, true)])
    );
    let found = t.find("", true, false, false, false, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (-1, 0, None, false)
    );
    assert!(on(&t, 0).is_empty());
}

#[test]
fn typing_on_keeps_the_match_it_still_fits() {
    let mut t = term(20, 2, "car cat cats");
    assert_eq!(t.find("ca", true, false, true, false, false).index, 0);
    assert_eq!(
        t.find("cat", true, false, true, false, false).range,
        Some((0, 4, 0, 7))
    );
    assert_eq!(
        t.find("cat", true, false, true, false, false).range,
        Some((0, 4, 0, 7))
    );
    assert_eq!(
        t.find("cat", true, false, false, false, false).range,
        Some((0, 8, 0, 11))
    );
    assert_eq!(
        t.find("cats", true, true, true, false, false).range,
        Some((0, 8, 0, 12))
    );
}

#[test]
fn regex_and_whole_word_search_respect_case_boundaries_wrapping_and_wide_chars() {
    // Regex matching + case sensitivity.
    let mut t = term(30, 3, "err 404 WARN 500\r\nerr 200");
    let found = t.find(r"err \d+", true, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 2, Some((0, 0, 0, 7)), false)
    );
    let found = t.find(r"warn \d+", false, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 1, Some((0, 8, 0, 16)), false)
    );
    let found = t.find(r"warn \d+", true, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (-1, 0, None, false)
    );

    // Whole-word boundaries using xterm SEPARATORS (space, parens, quotes, etc.).
    let mut t = term(40, 2, "cat caterpillar (cat) foo_cat 'cat'");
    let found = t.find("cat", true, false, false, false, true);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 3, Some((0, 0, 0, 3)), false)
    );
    let found = t.find("cat", true, false, false, false, true);
    assert_eq!(found.range, Some((0, 17, 0, 20)));
    let found = t.find("cat", true, false, false, false, true);
    assert_eq!(found.range, Some((0, 31, 0, 34)));

    // Combined regex + whole-word.
    let found = t.find(r"c.t", true, false, false, true, true);
    assert_eq!((found.count, found.invalid), (3, false));

    // Wrapped line regex + whole-word.
    let mut t = term(6, 3, "hi abcdef ok");
    let found = t.find(r"abc[a-z]+", true, false, false, true, true);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 1, Some((0, 3, 1, 3)), false)
    );

    // Wide characters: end column must cover both cells of the wide character.
    let mut t = term(20, 2, "a \u{4e2d}\u{6587} b");
    let found = t.find(r"\u{4e2d}.", true, false, false, true, true);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 1, Some((0, 2, 0, 6)), false)
    );
}

#[test]
fn regex_zero_length_and_invalid_patterns_never_panic() {
    let mut t = term(20, 2, "baab");
    // Zero-length matches are skipped; non-empty matches from the same pattern still work.
    let found = t.find("^", true, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (-1, 0, None, false)
    );
    let found = t.find("a*", true, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 1, Some((0, 1, 0, 3)), false)
    );

    // Invalid syntax clears prior matches and flags `invalid`.
    let found = t.find("[unclosed", true, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (-1, 0, None, true)
    );
    let mut remaining = Vec::new();
    t.matches_on(0, |from, to, active| remaining.push((from, to, active)));
    assert!(remaining.is_empty());

    // Size-limit exceeded is also reported as invalid instead of panicking or OOMing.
    let found = t.find("a{100000}", true, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (-1, 0, None, true)
    );

    // Returning to a valid query clears `invalid`.
    let found = t.find("aa", true, false, false, true, false);
    assert_eq!(
        (found.index, found.count, found.range, found.invalid),
        (0, 1, Some((0, 1, 0, 3)), false)
    );
}

/* -------------------------------------------------------- events and rows */

#[test]
fn events_come_in_order_with_the_row_they_happened_on() {
    let mut t = Terminal::new(9, 2, 1);
    t.feed(b"\x1b]7;file://h/\x07a\r\nb\r\nc\r\nd\x1b]133;A\x1b\\\x07\x1b]2;x\x07\x1b]2;y\x07\x1b[6n\x1b]52;c;?\x07");
    let expected = [
        "osc 7 file://h/ #0 @0",
        "osc 133 A #1 @3",
        "bell",
        "title y",
        "reply ^[2;2R",
        "osc 52 c;? #0 @3",
    ];
    assert_eq!(events(&mut t), expected);
    assert_eq!((t.evicted(), t.origin()), (1, 2));
}

#[test]
fn anchors_are_told_of_only_when_they_move_or_end() {
    let mut t = Terminal::new(8, 2, 3);
    t.feed(b"12345678ab\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
    events(&mut t);
    assert_eq!(t.anchor_row(1), Some(2));
    t.feed(b"\r\nout\r\n");
    assert!(events(&mut t).is_empty());
    // The ten characters above take three rows instead of two.
    t.resize(4, 2);
    assert_eq!(events(&mut t), ["anchor #1 Some(3)", "anchor #2 Some(3)"]);
    assert_eq!(
        row(&t, (t.anchor_row(1).unwrap() - t.evicted()) as usize).0,
        "$ "
    );
    t.feed(b"\r\n\r\n\r\n");
    assert_eq!(events(&mut t), ["anchor #1 None", "anchor #2 None"]);
    let id = t.anchor_at(t.evicted());
    t.drop_anchor(id);
    assert_eq!(t.anchor_row(id), None);
    assert!(events(&mut t).is_empty());
}

#[test]
fn the_normal_rows_can_be_read_behind_the_alternate_screen() {
    let mut t = term(9, 2, "one\r\ntwo\r\nsix");
    t.feed(b"\x1b[?1049h\x1b[Halt");
    assert_eq!(row(&t, 0).0, "alt");
    let mut text = String::new();
    for index in 0.. {
        if t.row_text(index, true, &mut text, &mut Vec::new())
            .is_none()
        {
            break;
        }
        text.push('|');
    }
    assert_eq!(text, "one|two|six|");
}

#[test]
fn rows_tell_the_cells_of_their_characters() {
    let t = term(20, 1, "a\u{4e2d}e\u{301}\x1b[Cz");
    let (mut text, mut cells) = (String::from("|"), vec![9]);
    assert_eq!(t.row_text(0, false, &mut text, &mut cells), Some(false));
    assert_eq!(
        (text.as_str(), cells),
        ("|a\u{4e2d}e\u{301} z", vec![9, 1, 2, 1, 0, 1, 1])
    );
    let mut cells = Vec::new();
    term(20, 1, "plain").row_text(0, false, &mut String::new(), &mut cells);
    assert!(cells.is_empty());
}

#[test]
fn clear_keeps_the_row_of_the_cursor() {
    let mut t = term(9, 3, "1\r\n2\r\n3\r\n4\r\n$ cmd\x1b[A");
    let numbering = t.numbering();
    t.clear();
    assert_eq!(
        (t.history_rows(), t.cursor().line, t.cursor().col),
        (0, 0, 5)
    );
    assert_eq!(
        (row(&t, 0).0, row(&t, 1).0),
        ("4".to_owned(), String::new())
    );
    assert_eq!(t.evicted(), 3);
    assert_ne!(t.numbering(), numbering);
}

#[test]
fn a_shorter_history_drops_the_oldest_rows() {
    let mut t = term(9, 1, "1\r\n2\r\n3\r\n4");
    t.set_history(1);
    assert_eq!(
        (t.history_rows(), t.evicted(), row(&t, 0).0),
        (1, 2, "3".to_owned())
    );
    t.set_history(0);
    t.feed(b"\r\n5");
    assert_eq!((t.history_rows(), t.evicted()), (0, 4));
}

#[test]
fn stamps_change_with_the_row_and_only_then() {
    let mut t = term(9, 3, "1\r\n2\r\n3");
    let stamps = |t: &Terminal| [0, 1, 2].map(|line| t.row_stamp(line));
    let before = stamps(&t);
    assert_eq!(stamps(&t), before);
    t.feed(b"!");
    let after = stamps(&t);
    assert_eq!(after[..2], before[..2]);
    assert_ne!(after[2], before[2]);
    // Deleting a row moves the others with their stamps, and the new one has its own.
    t.feed(b"\x1b[H\x1b[M");
    let moved = stamps(&t);
    assert_eq!(moved[..2], after[1..]);
    assert!(!after.contains(&moved[2]));
}

#[test]
fn colours_are_told_once_the_theme_is_known() {
    let mut t = term(9, 1, "\x1b]11;?\x07\x1b]4;1;?\x07\x1b[?996n");
    assert!(events(&mut t).is_empty());
    let mut colors = [RgbColor::new(0, 0, 0); PALETTE_SLOTS];
    colors[256] = RgbColor::new(0xe0, 0xe0, 0xe0);
    colors[1] = RgbColor::new(1, 2, 0xff);
    t.set_base_colors(&colors);
    t.feed(b"\x1b]11;?\x07\x1b]4;1;?;2;#112233;2;?\x07\x1b[?996n\x1b]10;?;?\x07");
    let expected = "reply ^]11;rgb:0000/0000/0000^\\^]4;1;rgb:0101/0202/ffff^\\^]4;2;rgb:1111/2222/3333^\\^[?997;1n^]10;rgb:e0e0/e0e0/e0e0^\\^]11;rgb:0000/0000/0000^\\";
    assert_eq!(events(&mut t), [expected]);
    assert_eq!(t.palette_override(2), Some(RgbColor::new(0x11, 0x22, 0x33)));
    // A program that asked to hear of themes hears of the new one, but not of the same one again.
    t.feed(b"\x1b[?2031h");
    t.set_base_colors(&colors);
    assert!(events(&mut t).is_empty());
    colors[257] = RgbColor::new(255, 255, 255);
    t.set_base_colors(&colors);
    assert_eq!(events(&mut t), ["reply ^[?997;2n"]);
}

#[test]
fn focus_is_told_at_once_and_then_on_change() {
    let mut t = term(9, 1, "");
    let mut out = Vec::new();
    t.focus(true, &mut out);
    assert!(out.is_empty());
    t.feed(b"\x1b[?1004h");
    assert_eq!(events(&mut t), ["reply ^[I"]);
    t.focus(false, &mut out);
    assert_eq!(out, b"\x1b[O");
}

#[test]
fn output_can_be_taken_up_to_the_update_it_opens() {
    let mut t = term(9, 1, "");
    let bytes = b"one\x1b[?25;2026htwo\x1b[?2026l";
    let used = t.feed_to_update(bytes);
    assert_eq!(&bytes[used..], b"two\x1b[?2026l");
    assert!(t.open_update().is_some() && !t.is_torn());
    assert_eq!(t.feed_to_update(&bytes[used..]), bytes.len() - used);
    assert_eq!((t.open_update(), t.is_torn()), (None, false));
    // The opening sequence may itself arrive in pieces, and an open update does not stop it again.
    assert_eq!(t.feed_to_update(b"\x1b[?20"), 5);
    assert_eq!(t.feed_to_update(b"26hx\x1b[?2026hy"), 3);
    assert_eq!(t.feed_to_update(b"x\x1b[?2026hy"), 10);
}

#[test]
fn an_update_is_open_until_it_ends() {
    let mut t = term(9, 1, "\x1b[?2026h");
    let first = t.open_update();
    // Nothing has been drawn over the picture from before it yet.
    assert!(first.is_some() && !t.is_torn());
    t.feed(b"x");
    assert!(t.open_update() == first && t.is_torn());
    t.feed(b"\x1b[?2026h");
    assert_eq!(t.open_update(), first);
    t.feed(b"\x1b[?2026l\x1b[?2026h");
    assert_ne!(t.open_update(), first);
    t.end_update();
    assert_eq!((t.open_update(), t.is_torn()), (None, false));
}

#[test]
fn a_line_is_found_again_after_a_resize() {
    // Every character once, so that each names its place: one cell wide, or two, which leave a gap
    // at the end of a row with an odd number of columns.
    let mut t = Terminal::new(80, 24, 60_000);
    let (narrow, wide) = (0x1_0400..0x1_0450, 0x4e00..0x9000);
    let (mut narrow, mut wide) = (narrow.cycle(), wide);
    for line in 0..400 {
        let text: String = (0..1 + line * 37 % 400)
            .filter_map(|at| match (line + at / 7) % 3 {
                0 => narrow.next(),
                _ => wide.next(),
            })
            .filter_map(char::from_u32)
            .collect();
        t.feed(format!("{text}\r\n").as_bytes());
    }
    let mut seed = 1usize;
    let mut next = |below: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % below
    };
    let mut checked = 0;
    for _ in 0..400 {
        let (cols, rows) = (9 + next(120), 1 + next(50));
        let line = -1 - next(t.history_rows()) as i32;
        let text = row(&t, (t.history_rows() as i32 + line) as usize).0;
        let at = t
            .resize_from(cols, rows, line, None)
            .expect("still there")
            .0;
        let shown = row(&t, (t.history_rows() as i32 + at) as usize).0;
        let Some(first) = text
            .chars()
            .next()
            .filter(|c| ('\u{4e00}'..).contains(c) && *c < '\u{9000}')
        else {
            continue;
        };
        checked += 1;
        assert!(
            shown.contains(first),
            "{first} not in {shown:?} at {cols}x{rows}"
        );
    }
    assert!(checked > 200, "{checked}");
    // What the limit of the history took is gone.
    let mut t = Terminal::new(80, 5, 20);
    t.feed("x".repeat(70).as_bytes());
    for _ in 0..24 {
        t.feed(format!("\r\n{}", "y".repeat(70)).as_bytes());
    }
    assert_eq!(t.resize_from(10, 5, -20, None), None);
    t.feed(b"\x1b[?1049h");
    assert_eq!(t.resize_from(20, 5, 0, None), None);
}

/// How often `word` is in the text, wrapped rows joined.
fn times(term: &Terminal, word: &str) -> usize {
    let (mut text, mut index) = (String::new(), 0);
    let mut line = String::new();
    while let Some(wrapped) = term.row_text(index, false, &mut line, &mut Vec::new()) {
        if !wrapped {
            text.push('\n');
        }
        text.push_str(&line);
        line.clear();
        index += 1;
    }
    text.matches(word).count()
}

const LONG_LINE: &str = "echo TYPED abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi ab \r\x1b[Kc\rcdefghi abcdefghi ";
const LONG_LINE_AGAIN: &str = "\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[JPROMPT echo TYPED abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi abcdefghi";
const TWO_LINES: &str =
    "PROMPT ~/some/long/path/of/a/project/folder on branch feature/terminal-engine\r\n";

/// What zsh 5.9 prints, recorded: on a new size it goes up the rows its prompt and line took at the old one.
#[test]
fn a_prompt_that_its_shell_draws_again_is_there_once_after_a_resize() {
    let start = "before\r\n\x1b]133;A\x07\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[J";
    let mut t = term(
        120,
        30,
        &format!("{start}PROMPT \x1b[K\x1b[?2004h{LONG_LINE}"),
    );
    for (cols, up, end) in [
        (59, "\x1b[A", "\x1b[K\x1b[1C"),
        (100, "\x1b[A\x1b[A", " \r\r\n\x1b[K\x1b[A\x1b[38C"),
    ] {
        t.resize(cols, 30);
        t.feed(format!("{up}{LONG_LINE_AGAIN}{end}").as_bytes());
        assert_eq!(
            [times(&t, "before"), times(&t, "PROMPT"), times(&t, "TYPED")],
            [1, 1, 1],
            "{cols}"
        );
    }
    let mut t = term(
        120,
        30,
        &format!("{start}{TWO_LINES}\x1b[K\x1b[?2004h\x1b[Ke\recho TYPED"),
    );
    for (cols, up) in [(59, "\x1b[A"), (100, "\x1b[A\x1b[A")] {
        t.resize(cols, 30);
        t.feed(format!("\r\r{up}\x1b[0m\x1b[27m\x1b[24m\x1b[J{TWO_LINES}echo TYPED").as_bytes());
        assert_eq!(
            [times(&t, "before"), times(&t, "PROMPT"), times(&t, "TYPED")],
            [1, 1, 1],
            "{cols}"
        );
    }
}

/// Recorded from bash 5.3: it draws the last line of its prompt and all of a text of several lines, which it
/// clears row by row on its way up.
#[test]
fn a_text_of_several_lines_in_bash_is_there_once_after_a_resize() {
    let first = format!("PLAST% echo 'TYPED {}", "abcdefghi ".repeat(9));
    let second = "second row ".repeat(8);
    let text = format!("{first}\r\n\r{second}\r\n\rTAIL'");
    let mut t = term(
        120,
        30,
        &format!("before\r\n\x1b]133;A\x07\x1b[?2004h{TWO_LINES}{text}"),
    );
    let mut rows = 3;
    for cols in [59, 40, 120] {
        t.resize(cols, 30);
        t.feed(format!("\r\x1b[K{}\r{text}", "\r\x1b[A\x1b[K".repeat(rows - 1)).as_bytes());
        for word in ["before", "PROMPT", "engine", "PLAST", "TYPED", "TAIL"] {
            assert_eq!(times(&t, word), 1, "{word} at {cols}");
        }
        assert_eq!(times(&t, &second), 1, "{cols}");
        rows = first.len().div_ceil(cols) + second.len().div_ceil(cols) + 1;
    }
    assert_eq!(row(&t, 4).0, "TAIL'");
}

/// Recorded from fish 4.10: it goes up over all of its prompt, whose first line it shortens to the window,
/// marks it again and clears nothing above the cursor but one row.
#[test]
fn a_fish_prompt_is_there_once_after_a_resize() {
    let modes = "\x1b[?2004l\x1b[?2031l\x1b[>4;0m\x1b>\x1b]0;~\x1b\\\x1b[m\x1b[?2004h\x1b[?2031h\x1b[>4;1m\x1b=";
    let draw = |info: &str| {
        format!(
            "\x1b[K\x1b]133;A;click_events=1\x1b\\{info}\r\nPLAST% \x1b]133;B\x1b\\echo TYPED\x1b[J\r\x1b[17C"
        )
    };
    let info = TWO_LINES.trim_end();
    let short = "\u{2026}path/of/a/project/folder on branch feature/terminal-engine";
    let mut t = term(120, 30, &format!("before\r\n\x1b]133;A\x07{}", draw(info)));
    for (cols, info) in [(59, short), (120, info), (59, short)] {
        t.resize(cols, 30);
        t.feed(format!("{modes}\r\r\x1b[A{}", draw(info)).as_bytes());
        let shown = [row(&t, 0).0, row(&t, 1).0, row(&t, 2).0, row(&t, 3).0];
        assert_eq!(shown, ["before", info, "PLAST% echo TYPED", ""], "{cols}");
    }
}

/// With the prompt at the bottom of a full window the rows above it are in history.
#[test]
fn a_prompt_at_the_bottom_of_a_full_window_is_there_once() {
    let before: String = (0..20).map(|n| format!("line {n}\r\n")).collect();
    let mut t = term(80, 6, &format!("{before}\x1b]133;A\x07{DRAW}{INFO}% "));
    for cols in [30, 80, 20] {
        t.resize(cols, 6);
        let up = if cols == 20 || cols == 30 { 1 } else { 2 };
        t.feed(format!("\r\r{}{DRAW}{INFO}% ", "\x1b[A".repeat(up)).as_bytes());
        assert_eq!(
            [times(&t, "INFO"), times(&t, "line 19"), times(&t, "line 0")],
            [1, 1, 1],
            "{cols}"
        );
    }
}

/// A view that is replaced, by xterm.js or a new pane, gets the screen as output.
#[test]
fn a_prompt_brought_back_from_its_output_is_there_once_after_a_resize() {
    let first = term(80, 10, &format!("before\r\n\x1b]133;A\x07{DRAW}{INFO}% "));
    let mut t = term(80, 10, "");
    t.feed(&first.serialize());
    t.resize(30, 10);
    t.feed(format!("\r\r\x1b[A{DRAW}{INFO}% ").as_bytes());
    assert_eq!([times(&t, "before"), times(&t, "INFO")], [1, 1]);
    // One that runs a command has no prompt to say.
    let running = term(80, 10, "\x1b]133;A\x07% ls\r\n\x1b]133;C\x07");
    assert!(!running.serialize().windows(5).any(|at| at == b"]133;"));
}

/// IND and NEL end the shell's way up in either of their forms, C1 or escape.
#[test]
fn both_forms_of_a_line_down_end_the_count_of_old_rows() {
    for [c1, esc] in [["\u{84}", "\x1bD"], ["\u{85}", "\x1bE"]] {
        let rows = [c1, esc].map(|down| {
            let mut t = term(5, 2, "\x1b]133;A\x07\r\n");
            t.resize(2, 3);
            t.feed(format!("\x1b[A{down}\n").as_bytes());
            t.cursor().line
        });
        assert_eq!(rows, [2, 2], "{esc:?}");
    }
}

/// Only the first moves after a resize count the rows there were.
#[test]
fn moves_after_the_shell_has_drawn_or_with_no_prompt_are_plain() {
    let wide = "abcdefghij".repeat(7);
    for (start, then) in [
        ("\x1b]133;A\x07", "x"),
        ("\x1b]133;A\x07", "\x1b]133;C\x07"),
        ("\x1b]133;A\x07\x1b]133;C\x07", ""),
        ("", ""),
    ] {
        let mut t = term(80, 10, &format!("{start}{wide}\r\n% "));
        t.resize(30, 10);
        t.feed(format!("{then}\r\x1b[A@").as_bytes());
        assert_eq!(row(&t, 2).0, "@bcdefghij", "{start:?} {then:?}");
    }
    // A program on the other screen has no prompt to draw.
    let mut t = term(80, 10, &format!("\x1b]133;A\x07{wide}\r\n% "));
    t.resize(30, 10);
    t.feed(b"\x1b[?1049h\x1b[A@");
    assert_eq!(row(&t, 2).0.trim_end(), "  @");
    // Down stays in the rows there were, and a line feed below the last scrolls.
    let mut t = term(80, 3, &format!("\x1b]133;A\x07{wide}\r\n% "));
    t.resize(30, 3);
    t.feed(b"\x1b[99B\n\n\n\n@");
    assert_eq!(times(&t, "@"), 1);
}

/// bash draws only the last line of its prompt again, so none of the others may be cut.
#[test]
fn a_prompt_that_its_shell_leaves_alone_keeps_its_text_when_it_gets_narrower() {
    let mut t = term(120, 30, &format!("\x1b]133;A\x07{TWO_LINES}% echo TYPED"));
    t.resize(59, 30);
    t.feed(b"\r\x1b[K% echo TYPED");
    assert_eq!(
        [
            times(&t, "PROMPT"),
            times(&t, "feature/terminal-engine"),
            times(&t, "TYPED")
        ],
        [1, 1, 1]
    );
}

#[test]
fn a_command_ends_the_prompt_and_its_output_is_laid_out_again() {
    let wide = "abcdefghij".repeat(10);
    for end in [
        "\x1b]133;C\x07",
        "\x1b]133;D;0\x07",
        "\x1b]133;A\x07",
        "\x1bc",
    ] {
        let mut t = term(
            120,
            30,
            &format!("\x1b]133;A\x07% x\r\n{end}{wide}\r\nlast"),
        );
        t.resize(60, 30);
        assert_eq!(times(&t, &wide), 1, "{end:?}");
    }
}

const DRAW: &str = "\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[J";
const INFO: &str = "INFO a line that is longer than the narrow window\r\n";

/// A zsh prompt of a line and `% `, after what a hook of the reader's printed.
fn two_line_prompt(before: &str) -> Terminal {
    term(
        80,
        10,
        &format!("\x1b]133;A\x07{before}{DRAW}{INFO}% \x1b[K\x1b[?2004h"),
    )
}

#[test]
fn a_prompt_is_there_once_after_a_drag_and_after_the_screen_was_cleared() {
    // Several sizes before the shell answers the first.
    let mut t = two_line_prompt("");
    for cols in [70, 60, 45, 30, 40] {
        t.resize(cols, 10);
    }
    t.feed(format!("\r\r\x1b[A{DRAW}{INFO}% ").as_bytes());
    assert_eq!(times(&t, "INFO"), 1);
    // Ctrl-L draws the prompt at the top without a new mark.
    for clear in ["\x1b[H\x1b[2J", "\x1b[H\x1b[J"] {
        let mut t = two_line_prompt("\r\n\r\n");
        t.feed(format!("{clear}{DRAW}{INFO}% ").as_bytes());
        t.resize(30, 10);
        t.feed(format!("\r\r\x1b[A{DRAW}{INFO}% ").as_bytes());
        assert_eq!(times(&t, "INFO"), 1, "{clear:?}");
    }
}

#[test]
fn what_others_printed_around_a_prompt_is_laid_out_anew() {
    let wide = "abcdefghij".repeat(7);
    // Before the prompt, by a hook.
    let mut t = two_line_prompt(&format!("{wide}\r\n"));
    t.resize(30, 10);
    assert_eq!(times(&t, &wide), 1);
    // Below it, by a job in the background.
    for lines in 1..4 {
        let mut t = two_line_prompt("");
        t.feed(format!("{wide}\r\n").repeat(lines).as_bytes());
        t.resize(30, 10);
        assert_eq!(times(&t, &wide), lines);
    }
}

/// What zsh does on a finished job: the notice, and the prompt again without a new mark.
#[test]
fn a_prompt_that_was_drawn_again_lower_down_does_not_cut_what_stands_above_it() {
    let notice = format!("[1]  + done       {}", "sleep-".repeat(9));
    let mut t = two_line_prompt("");
    t.feed(format!("x\r\r\n{notice}\r\n{DRAW}{INFO}% x").as_bytes());
    t.resize(30, 10);
    assert_eq!([times(&t, &notice), times(&t, INFO.trim_end())], [1, 2]);
}

/* ------------------------------------------- Unicode 15+ graphemes & Mode 2027 */

fn cell_widths(t: &Terminal, line: i32, cols: usize) -> Vec<u8> {
    let mut buf = RowBuf::default();
    t.read_row(line, &mut buf);
    (0..cols)
        .map(|col| {
            let cell = buf.cells[col];
            if cell.is_wide() {
                2
            } else if cell.is_wide_tail() {
                0
            } else {
                1
            }
        })
        .collect()
}

fn replies(t: &mut Terminal) -> Vec<String> {
    let mut out = Vec::new();
    t.drain_events(|event| {
        if let Event::Reply(bytes) = event {
            out.push(String::from_utf8_lossy(bytes).into_owned());
        }
    });
    out
}

#[test]
fn mode_2027_stage1_parity_fixtures() {
    // All 11 cases from crates/waylode-gpui-term/fixtures/stage1-parity-fixtures.json (graphemes_mode_2027).
    let width_cases: &[(&str, &str, usize, &[u8])] = &[
        ("zwj_family_emoji_clustered", "👨‍👩‍👧‍👦x", 3, &[2, 0, 1]),
        ("vs16_heart_widened", "❤️x", 3, &[2, 0, 1]),
        ("regional_indicator_flag_pair", "🇺🇸x", 3, &[2, 0, 1]),
        ("fitzpatrick_skin_tone_modifier", "👍🏽x", 3, &[2, 0, 1]),
        (
            "combining_acute_clustered",
            "cafe\u{0301}x",
            5,
            &[1, 1, 1, 1, 1],
        ),
        (
            "mode_2027_unset_falls_back_to_single_scalar_zwj",
            "\x1b[?2027l👨‍👩‍👧‍👦x",
            9,
            &[2, 0, 2, 0, 2, 0, 2, 0, 1],
        ),
        (
            "mode_2027_unset_falls_back_to_single_scalar_vs16",
            "\x1b[?2027l❤️x",
            2,
            &[1, 1],
        ),
        (
            "mode_2027_toggle_off_then_on",
            "\x1b[?2027l\x1b[?2027h👨‍👩‍👧‍👦x",
            3,
            &[2, 0, 1],
        ),
    ];

    for &(name, stream, expected_x, expected_widths) in width_cases {
        let t = term(40, 4, stream);
        assert_eq!(t.cursor().col, expected_x, "{name}: cursor_x");
        assert_eq!(
            cell_widths(&t, 0, expected_x),
            expected_widths,
            "{name}: widths"
        );
    }

    let reply_cases: &[(&str, &str, &str)] = &[
        (
            "decrqm_mode_2027_default_set",
            "\x1b[?2027$p",
            "\x1b[?2027;1$y",
        ),
        (
            "decrqm_mode_2027_after_unset",
            "\x1b[?2027l\x1b[?2027$p",
            "\x1b[?2027;2$y",
        ),
        (
            "decrqm_mode_2027_after_re_enable",
            "\x1b[?2027l\x1b[?2027h\x1b[?2027$p",
            "\x1b[?2027;1$y",
        ),
    ];

    for &(name, stream, expected_reply) in reply_cases {
        let mut t = term(40, 4, stream);
        assert_eq!(replies(&mut t), vec![expected_reply.to_owned()], "{name}");
    }
}

#[test]
fn mode_2027_additional_clusters_and_unicode_15_emoji() {
    // Unicode 14/15 emoji U+1FAE0 (melting face): width 2 when Mode 2027 is on, width 1 when off.
    let on = term(20, 2, "\u{1fae0}x");
    assert_eq!(on.cursor().col, 3);
    assert_eq!(cell_widths(&on, 0, 3), vec![2, 0, 1]);

    let off = term(20, 2, "\x1b[?2027l\u{1fae0}x");
    assert_eq!(off.cursor().col, 2);
    assert_eq!(cell_widths(&off, 0, 2), vec![1, 1]);

    // Keycap sequence: 1 + VS16 + U+20E3 -> width 2.
    let keycap = term(20, 2, "1\u{fe0f}\u{20e3}x");
    assert_eq!(keycap.cursor().col, 3);
    assert_eq!(cell_widths(&keycap, 0, 3), vec![2, 0, 1]);

    // Subdivision flag tag sequence (Scotland): U+1F3F4 + tags + cancel tag -> width 2.
    let scotland = term(
        20,
        2,
        "🏴\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}x",
    );
    assert_eq!(scotland.cursor().col, 3);
    assert_eq!(cell_widths(&scotland, 0, 3), vec![2, 0, 1]);

    // Adjacent flag pairs pair cleanly without merging across pairs.
    let flags = term(20, 2, "🇺🇸🇯🇵x");
    assert_eq!(flags.cursor().col, 5);
    assert_eq!(cell_widths(&flags, 0, 5), vec![2, 0, 2, 0, 1]);
}

#[test]
fn mode_2027_right_margin_widening_autowrap_and_no_autowrap() {
    // Autowrap ON: 1-cell base at col 3 (cols=4) widened by VS16 wraps cleanly to row 1.
    let wrapped = term(4, 3, "abc❤️z");
    assert_eq!(wrapped.cursor().line, 1);
    assert_eq!(wrapped.cursor().col, 3);
    assert_eq!(row(&wrapped, 0), ("abc".to_owned(), false));
    assert_eq!(row(&wrapped, 1), ("❤️z".to_owned(), true));
    assert_eq!(cell_widths(&wrapped, 1, 3), vec![2, 0, 1]);

    // Same when split across feed() calls at the VS16 boundary.
    let mut split = Terminal::new(4, 3, 10);
    split.feed("abc❤".as_bytes());
    split.feed("\u{fe0f}z".as_bytes());
    assert_eq!(split.cursor().line, 1);
    assert_eq!(split.cursor().col, 3);
    assert_eq!(row(&split, 0), ("abc".to_owned(), false));
    assert_eq!(row(&split, 1), ("❤️z".to_owned(), true));
    assert_eq!(cell_widths(&split, 1, 3), vec![2, 0, 1]);

    // Autowrap ON: Regional Indicator pair at col 3 wraps cleanly to row 1.
    let ri_wrapped = term(4, 3, "abc🇺🇸z");
    assert_eq!(ri_wrapped.cursor().line, 1);
    assert_eq!(ri_wrapped.cursor().col, 3);
    assert_eq!(row(&ri_wrapped, 1), ("🇺🇸z".to_owned(), true));
    assert_eq!(cell_widths(&ri_wrapped, 1, 3), vec![2, 0, 1]);

    // Autowrap OFF: widening scalar at col 3 must not overflow row bounds or wrap.
    let no_wrap = term(4, 3, "\x1b[?7labc❤️");
    assert_eq!(no_wrap.cursor().line, 0);
    assert!(no_wrap.cursor().col <= 4);
    assert_eq!(row(&no_wrap, 0), ("abc❤️".to_owned(), false));
    assert_eq!(cell_widths(&no_wrap, 0, 4)[3], 1);
}

#[test]
fn mode_2027_pack_unpack_and_serialize_round_trip() {
    // Scroll clustered & Unicode 15+ rows into packed history, then verify unpacked widths and text.
    let payload = "👨‍👩‍👧‍👦|❤️|🇺🇸|👍🏽|\u{1fae0}|x";
    let mut t = Terminal::new(40, 2, 10);
    t.feed(format!("{payload}\r\nline1\r\nline2").as_bytes());
    assert_eq!(t.history_rows(), 1);
    assert_eq!(row(&t, 0), (payload.to_owned(), false));
    assert_eq!(
        cell_widths(&t, -1, 16),
        vec![2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 1]
    );

    // Serialize round-trip with Mode 2027 enabled.
    let bytes = t.serialize();
    let mut restored = Terminal::new(40, 2, 10);
    restored.feed(&bytes);
    assert_eq!(restored.history_rows(), 1);
    assert_eq!(row(&restored, 0), (payload.to_owned(), false));
    assert_eq!(
        cell_widths(&restored, -1, 16),
        vec![2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 2, 0, 1, 1]
    );
    restored.feed(b"\x1b[?2027$p");
    assert_eq!(replies(&mut restored), vec!["\x1b[?2027;1$y".to_owned()]);

    // Serialize round-trip with Mode 2027 disabled.
    let mut off = Terminal::new(40, 2, 10);
    off.feed(b"\x1b[?2027l");
    off.feed("❤️|\u{1fae0}|x".as_bytes());
    let off_col = off.cursor().col;
    assert_eq!(off_col, 5);
    let off_bytes = off.serialize();
    let mut off_restored = Terminal::new(40, 2, 10);
    off_restored.feed(&off_bytes);
    assert_eq!(off_restored.cursor().col, off_col);
    assert_eq!(cell_widths(&off_restored, 0, off_col), vec![1, 1, 1, 1, 1]);
    off_restored.feed(b"\x1b[?2027$p");
    assert_eq!(
        replies(&mut off_restored),
        vec!["\x1b[?2027;2$y".to_owned()]
    );
}

/* ------------------------------------------- kitty keyboard & modifyOtherKeys */

fn encode_key(t: &Terminal, key: &str, code: &str, mods: u8) -> String {
    let mut out = Vec::new();
    t.key(key, code, waylode_term_vt::Mods(mods), true, &mut out);
    String::from_utf8(out).expect("utf-8 key sequence")
}

#[test]
fn kitty_keyboard_stack_query_push_pop_set_alt_and_resets() {
    let mut t = term(80, 24, "\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?0u"]);

    // Push, query, push again, pop.
    t.feed(b"\x1b[>1u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?1u"]);

    t.feed(b"\x1b[>31u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?31u"]);

    t.feed(b"\x1b[<1u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?1u"]);

    // Set modes: 1=replace, 2=or, 3=clear.
    t.feed(b"\x1b[=4;2u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?5u"]);

    t.feed(b"\x1b[=1;3u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?4u"]);

    t.feed(b"\x1b[=9;1u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?9u"]);

    // Alternate screen has an independent stack.
    t.feed(b"\x1b[?1049h\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?0u"]);

    t.feed(b"\x1b[>7u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?7u"]);

    t.feed(b"\x1b[?1049l\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?9u"]);

    // Stack cap at 16 entries evicts oldest.
    t.feed(b"\x1b[<99u");
    for i in 1..=20u8 {
        t.feed(format!("\x1b[>{}u", i & 0x1f).as_bytes());
    }
    t.feed(b"\x1b[<15u\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?5u"]);

    // DECSTR clears Kitty stack.
    t.feed(b"\x1b[!p\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?0u"]);

    // RIS clears Kitty stack.
    t.feed(b"\x1b[>3u\x1bc\x1b[?u");
    assert_eq!(events(&mut t), vec!["reply ^[?0u"]);
}

#[test]
fn kitty_flag_1_disambiguates_keys_without_breaking_plain_text() {
    use waylode_term_vt::Mods;
    let t = term(80, 24, "\x1b[>1u");

    assert_eq!(encode_key(&t, "Escape", "Escape", 0), "\x1b[27u");
    assert_eq!(encode_key(&t, "Enter", "Enter", Mods::SHIFT), "\x1b[13;2u");
    assert_eq!(encode_key(&t, "Enter", "Enter", Mods::CTRL), "\x1b[13;5u");
    assert_eq!(encode_key(&t, "i", "KeyI", Mods::CTRL), "\x1b[105;5u");
    assert_eq!(encode_key(&t, "m", "KeyM", Mods::CTRL), "\x1b[109;5u");
    assert_eq!(encode_key(&t, "[", "BracketLeft", Mods::CTRL), "\x1b[91;5u");
    assert_eq!(
        encode_key(&t, "A", "KeyA", Mods::CTRL | Mods::SHIFT),
        "\x1b[97;6u"
    );
    assert_eq!(encode_key(&t, ";", "Semicolon", Mods::CTRL), "\x1b[59;5u");
    assert_eq!(encode_key(&t, "Tab", "Tab", Mods::SHIFT), "\x1b[9;2u");
    assert_eq!(encode_key(&t, "Tab", "Tab", Mods::CTRL), "\x1b[9;5u");

    // Plain keys remain legacy under flag 1 alone.
    assert_eq!(encode_key(&t, "Enter", "Enter", 0), "\r");
    assert_eq!(encode_key(&t, "Tab", "Tab", 0), "\t");
    assert_eq!(encode_key(&t, "Backspace", "Backspace", 0), "\x7f");
    assert_eq!(encode_key(&t, "a", "KeyA", 0), "a");
    assert_eq!(encode_key(&t, "A", "KeyA", Mods::SHIFT), "A");
}

#[test]
fn kitty_flags_4_8_and_16_encode_alternates_all_keys_modifiers_and_text() {
    use waylode_term_vt::Mods;

    // Flag 4: shifted alternate key.
    let t4 = term(80, 24, "\x1b[>5u"); // 1 | 4
    assert_eq!(
        encode_key(&t4, "A", "KeyA", Mods::CTRL | Mods::SHIFT),
        "\x1b[97:65;6u"
    );

    // Flag 8: report all keys including plain characters and standalone modifiers.
    let t8 = term(80, 24, "\x1b[>8u");
    assert_eq!(encode_key(&t8, "a", "KeyA", 0), "\x1b[97u");
    assert_eq!(encode_key(&t8, "Enter", "Enter", 0), "\x1b[13u");
    assert_eq!(
        encode_key(&t8, "Shift", "ShiftLeft", Mods::SHIFT),
        "\x1b[57441;2u"
    );
    assert_eq!(
        encode_key(&t8, "Control", "ControlLeft", Mods::CTRL),
        "\x1b[57442;5u"
    );

    // Flag 16: associated text with flag 8 (+ flag 4).
    let t_all = term(80, 24, "\x1b[>29u"); // 1 | 4 | 8 | 16
    assert_eq!(encode_key(&t_all, "a", "KeyA", 0), "\x1b[97;1;97u");
    assert_eq!(
        encode_key(&t_all, "A", "KeyA", Mods::SHIFT),
        "\x1b[97:65;2;65u"
    );
    // Ctrl+a produces no printable associated text.
    assert_eq!(encode_key(&t_all, "a", "KeyA", Mods::CTRL), "\x1b[97;5u");
}

#[test]
fn modify_other_keys_modes_query_and_kitty_precedence() {
    use waylode_term_vt::Mods;
    let mut t = term(80, 24, "\x1b[?4m");
    assert_eq!(events(&mut t), vec!["reply ^[>4;0m"]);

    // Mode 1: disambiguates keys without standard legacy encoding.
    t.feed(b"\x1b[>4;1m\x1b[?4m");
    assert_eq!(events(&mut t), vec!["reply ^[>4;1m"]);
    assert_eq!(
        encode_key(&t, "Enter", "Enter", Mods::SHIFT),
        "\x1b[27;2;13~"
    );
    assert_eq!(
        encode_key(&t, "A", "KeyA", Mods::CTRL | Mods::SHIFT),
        "\x1b[27;6;65~"
    );
    assert_eq!(
        encode_key(&t, ";", "Semicolon", Mods::CTRL),
        "\x1b[27;5;59~"
    );
    // Ctrl+I stays legacy in mode 1.
    assert_eq!(encode_key(&t, "i", "KeyI", Mods::CTRL), "\t");

    // Mode 2: encodes Shift+Enter and Ctrl+I as CSI 27 ; mod ; code ~.
    t.feed(b"\x1b[>4;2m\x1b[?4m");
    assert_eq!(events(&mut t), vec!["reply ^[>4;2m"]);
    assert_eq!(
        encode_key(&t, "Enter", "Enter", Mods::SHIFT),
        "\x1b[27;2;13~"
    );
    assert_eq!(encode_key(&t, "i", "KeyI", Mods::CTRL), "\x1b[27;5;105~");

    // Kitty flags take precedence over modifyOtherKeys.
    t.feed(b"\x1b[>1u");
    assert_eq!(encode_key(&t, "Enter", "Enter", Mods::SHIFT), "\x1b[13;2u");
    assert_eq!(encode_key(&t, "i", "KeyI", Mods::CTRL), "\x1b[105;5u");

    // Popping Kitty restores modifyOtherKeys; DECSTR/RIS resets modifyOtherKeys to 0.
    t.feed(b"\x1b[<1u");
    assert_eq!(encode_key(&t, "i", "KeyI", Mods::CTRL), "\x1b[27;5;105~");
    t.feed(b"\x1b[!p\x1b[?4m");
    assert_eq!(events(&mut t), vec!["reply ^[>4;0m"]);
    assert_eq!(encode_key(&t, "Enter", "Enter", Mods::SHIFT), "\r");
}

#[test]
fn kitty_flag_2_event_types_and_flag_4_base_layout_codepoints() {
    use waylode_term_vt::{KeyEvent, KeyEventType, Mods};

    let encode_ev = |t: &Terminal, ev: KeyEvent<'_>| -> String {
        let mut out = Vec::new();
        t.key_event(ev, true, &mut out);
        String::from_utf8(out).expect("utf-8")
    };

    // Without flag 2, release events emit nothing.
    let t1 = term(80, 24, "\x1b[>1u");
    assert_eq!(
        encode_ev(
            &t1,
            KeyEvent {
                key: "a",
                code: "KeyA",
                mods: Mods(Mods::CTRL),
                event_type: KeyEventType::Release,
                shifted_key: 0,
                base_layout_key: 0,
                text: "",
            }
        ),
        ""
    );

    // With all 5 flags (31), press/repeat/release, shifted, base-layout, and associated text work.
    let t31 = term(80, 24, "\x1b[>31u");
    // Press, repeat, release on plain 'a'.
    assert_eq!(
        encode_ev(&t31, KeyEvent::press("a", "KeyA", Mods(0))),
        "\x1b[97;1;97u"
    );
    assert_eq!(
        encode_ev(
            &t31,
            KeyEvent {
                key: "a",
                code: "KeyA",
                mods: Mods(0),
                event_type: KeyEventType::Repeat,
                shifted_key: 0,
                base_layout_key: 0,
                text: "a",
            }
        ),
        "\x1b[97;1:2;97u"
    );
    assert_eq!(
        encode_ev(
            &t31,
            KeyEvent {
                key: "a",
                code: "KeyA",
                mods: Mods(0),
                event_type: KeyEventType::Release,
                shifted_key: 0,
                base_layout_key: 0,
                text: "a",
            }
        ),
        "\x1b[97;1:3u"
    );

    // Non-US layout (Cyrillic 'с' U+0441 = 1089 on KeyC -> base 'c' = 99).
    assert_eq!(
        encode_ev(
            &t31,
            KeyEvent {
                key: "с",
                code: "KeyC",
                mods: Mods(Mods::CTRL),
                event_type: KeyEventType::Press,
                shifted_key: 0,
                base_layout_key: b'c' as u32,
                text: "",
            }
        ),
        "\x1b[1089::99;5u"
    );
    assert_eq!(
        encode_ev(
            &t31,
            KeyEvent {
                key: "С",
                code: "KeyC",
                mods: Mods(Mods::CTRL | Mods::SHIFT),
                event_type: KeyEventType::Press,
                shifted_key: 'С' as u32,
                base_layout_key: b'c' as u32,
                text: "",
            }
        ),
        "\x1b[1089:1057:99;6u"
    );

    // Arrow key repeat & release with flag 2.
    assert_eq!(
        encode_ev(
            &t31,
            KeyEvent {
                key: "ArrowUp",
                code: "ArrowUp",
                mods: Mods(0),
                event_type: KeyEventType::Repeat,
                shifted_key: 0,
                base_layout_key: 0,
                text: "",
            }
        ),
        "\x1b[1;1:2A"
    );
    assert_eq!(
        encode_ev(
            &t31,
            KeyEvent {
                key: "ArrowUp",
                code: "ArrowUp",
                mods: Mods(Mods::CTRL),
                event_type: KeyEventType::Release,
                shifted_key: 0,
                base_layout_key: 0,
                text: "",
            }
        ),
        "\x1b[1;5:3A"
    );
}
