// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use waylode_term_core::grid::TermGrid;
use waylode_term_vt::Mods;

use crate::pane::{Notice, Options, Pane, Pointer, SEARCHED, ScrollTo};

const CELL_W: f64 = 10.0;
const CELL_H: f64 = 20.0;
const ROWS: usize = 10;
const NONE: Mods = Mods(0);
const SHIFT: Mods = Mods(Mods::SHIFT);

/// 20x10 cells of 10x20 px, focused, with the notices of opening it taken.
fn pane() -> Pane {
    let mut pane = Pane::new(20, ROWS, 1000);
    assert!(pane.set_metrics(CELL_W as u32, CELL_H as u32, 512));
    pane.set_options(
        Options {
            meta_is_alt: false,
            smooth: false,
            mac: true,
            ligatures: false,
        },
        1000,
    );
    pane.set_focus(true, 0.0);
    pane.take_notices();
    pane
}

fn filled(lines: usize) -> Pane {
    let mut pane = pane();
    for line in 0..lines {
        pane.feed(format!("line {line}\r\n").as_bytes(), 0.0);
    }
    pane.take_notices();
    pane
}

/// What was sent to the program since the last call.
fn sent(pane: &mut Pane) -> Vec<u8> {
    pane.take_notices()
        .into_iter()
        .fold(Vec::new(), |mut all, notice| {
            if let Notice::Data(bytes) | Notice::Binary(bytes) = notice {
                all.extend(bytes);
            }
            all
        })
}

fn selected(pane: &mut Pane) -> Option<String> {
    pane.take_notices()
        .into_iter()
        .rev()
        .find_map(|notice| match notice {
            Notice::Selection { text, .. } => Some(text),
            _ => None,
        })
}

fn rows_up(pane: &Pane) -> usize {
    pane.view.position().rows
}

fn drag(pane: &mut Pane, from: (f64, f64), to: (f64, f64), clicks: u32) {
    pane.pointer(Pointer::Down, 0, (from.0, from.1), NONE, clicks, 0.0);
    pane.pointer(Pointer::Move, 0, (to.0, to.1), NONE, 0, 0.0);
    pane.pointer(Pointer::Up, 0, (to.0, to.1), NONE, clicks, 0.0);
}

#[test]
fn a_key_returns_to_the_prompt_and_drops_the_selection() {
    let mut pane = filled(50);
    pane.select_all();
    pane.scroll(ScrollTo::By(-12), 1.0);
    assert_eq!(rows_up(&pane), 12);
    pane.take_notices();
    assert!(pane.key("Enter", "Enter", NONE, 2.0));
    assert_eq!(rows_up(&pane), 0);
    assert!(!pane.term.has_selection());
    let notices = pane.take_notices();
    assert!(notices.contains(&Notice::Selection {
        text: String::new(),
        range: None
    }));
    assert!(notices.contains(&Notice::Data(b"\r".to_vec())));
}

#[test]
fn a_key_the_terminal_does_not_take_changes_nothing() {
    let mut pane = filled(50);
    pane.scroll(ScrollTo::By(-5), 1.0);
    pane.take_notices();
    assert!(!pane.key("Shift", "ShiftLeft", SHIFT, 2.0));
    assert_eq!(rows_up(&pane), 5);
    assert_eq!(pane.take_notices(), []);
}

#[test]
fn a_trackpad_moves_by_the_exact_pixels_and_rests_on_a_whole_one() {
    let mut pane = filled(50);
    pane.wheel((-30.5, -30.5), false, (5.0, 5.0), NONE, 1.0);
    assert_eq!(pane.view.position().px(CELL_H), 30.5);
    assert_eq!(pane.state().0[10], (10.5_f64 - CELL_H).round() as i32);
    pane.draw(200.0);
    assert_eq!(pane.view.position().px(CELL_H).fract(), 0.0);
}

#[test]
fn a_wheel_over_the_alternate_screen_is_arrows_one_for_each_event_past_a_row() {
    let mut pane = pane();
    pane.feed(b"\x1b[?1049h", 0.0);
    pane.take_notices();
    pane.wheel((-CELL_H / 2.0, -CELL_H / 2.0), false, (5.0, 5.0), NONE, 1.0);
    assert_eq!(sent(&mut pane), b"");
    pane.wheel((-CELL_H / 2.0, -CELL_H / 2.0), false, (5.0, 5.0), NONE, 2.0);
    assert_eq!(sent(&mut pane), b"\x1b[A");
    pane.wheel((CELL_H * 5.0, CELL_H * 5.0), true, (5.0, 5.0), NONE, 3.0);
    assert_eq!(sent(&mut pane), b"\x1b[B");
}

#[test]
fn a_wheel_is_reported_to_a_program_that_tracks_the_mouse_unless_shift_is_held() {
    let mut pane = filled(50);
    pane.feed(b"\x1b[?1000h\x1b[?1006h", 0.0);
    pane.take_notices();
    pane.wheel((-CELL_H, -CELL_H), true, (15.0, 25.0), NONE, 1.0);
    assert_eq!(sent(&mut pane), b"\x1b[<64;2;2M");
    assert_eq!(rows_up(&pane), 0);
    pane.wheel(
        (-CELL_H * 3.0, -CELL_H * 3.0),
        true,
        (15.0, 25.0),
        SHIFT,
        2.0,
    );
    assert_eq!(sent(&mut pane), b"");
    assert_eq!(rows_up(&pane), 3);
}

#[test]
fn a_click_is_reported_down_and_up_to_a_program_that_tracks_the_mouse() {
    let mut pane = pane();
    pane.feed(b"\x1b[?1000h\x1b[?1006h", 0.0);
    pane.take_notices();
    drag(&mut pane, (0.0, 0.0), (45.0, 60.0), 1);
    assert_eq!(sent(&mut pane), b"\x1b[<0;1;1M\x1b[<0;5;4m");
    assert!(!pane.term.has_selection());
}

#[test]
fn a_drag_selects_and_says_so_once_it_ends() {
    let mut pane = pane();
    pane.feed(b"hello world", 0.0);
    pane.take_notices();
    drag(&mut pane, (1.0, 5.0), (49.0, 5.0), 1);
    assert_eq!(selected(&mut pane).as_deref(), Some("hello"));
    pane.pointer(Pointer::Down, 0, (75.0, 5.0), NONE, 2, 0.0);
    pane.pointer(Pointer::Up, 0, (75.0, 5.0), NONE, 2, 0.0);
    assert_eq!(selected(&mut pane).as_deref(), Some("world"));
}

#[test]
fn a_drag_held_past_the_top_scrolls_and_selects_until_it_is_released() {
    let mut pane = filled(100);
    pane.draw(0.0);
    pane.pointer(Pointer::Down, 0, (5.0, 100.0), NONE, 1, 0.0);
    pane.pointer(Pointer::Move, 0, (5.0, -40.0), NONE, 0, 0.0);
    assert_eq!(
        pane.wake(0.0),
        Some(0.0),
        "it must keep drawing with no event arriving"
    );
    pane.draw(16.0);
    let first = pane.view.position().px(CELL_H);
    pane.draw(32.0);
    assert!(first > 0.0 && pane.view.position().px(CELL_H) > first);
    pane.pointer(Pointer::Up, 0, (5.0, -40.0), NONE, 1, 33.0);
    let end = pane.view.position().px(CELL_H).ceil();
    pane.draw(1000.0);
    assert_eq!(pane.view.position().px(CELL_H), end);
    assert!(selected(&mut pane).is_some_and(|text| text.lines().count() > 5));
}

#[test]
fn the_scrollbar_shows_on_a_scroll_fades_and_then_asks_for_no_more_frames() {
    let mut pane = filled(100);
    pane.set_focus(false, 0.0);
    pane.draw(10_000.0);
    assert_eq!(pane.thumb().height, 0.0);
    assert_eq!(pane.wake(10_000.0), None);
    pane.scroll(ScrollTo::By(-3), 10_000.0);
    assert!(pane.draw(10_001.0));
    assert!(pane.thumb().height > 0.0);
    assert!(
        pane.wake(10_001.0).is_some_and(|ms| ms > 100.0),
        "held, it needs no frames"
    );
    assert_eq!(pane.wake(11_000.0), Some(0.0), "fading, it needs every one");
    assert!(pane.draw(11_200.0));
    assert_eq!(pane.thumb().height, 0.0);
    assert_eq!(pane.wake(11_200.0), None);
}

#[test]
fn dragging_the_scrollbar_to_the_top_shows_the_oldest_row() {
    let mut pane = filled(100);
    pane.scroll(ScrollTo::By(-1), 0.0);
    pane.draw(1.0);
    let (x, y) = (195.0, f64::from(pane.thumb().top) + 1.0);
    pane.pointer(Pointer::Down, 0, (x, y), NONE, 1, 1.0);
    pane.pointer(Pointer::Move, 0, (x, -500.0), NONE, 0, 2.0);
    pane.pointer(Pointer::Up, 0, (x, -500.0), NONE, 1, 3.0);
    assert_eq!(rows_up(&pane), pane.term.history_rows());
    assert!(!pane.term.has_selection());
}

#[test]
fn a_cursor_blinks_while_focused_and_an_idle_pane_stops_drawing() {
    let mut pane = pane();
    pane.feed(b"\x1b[1 q", 0.0);
    pane.draw(0.0);
    assert_eq!(pane.wake(0.0), Some(600.0));
    assert!(pane.draw(600.0), "the dark half is a new picture");
    assert!(!pane.draw(601.0));
    assert_eq!(pane.wake(10.0 * 60_000.0), None);
    pane.set_focus(false, 700.0);
    assert_eq!(pane.wake(701.0), None);
}

#[test]
fn nothing_new_is_nothing_to_draw() {
    let mut pane = filled(3);
    assert!(pane.draw(0.0));
    assert!(!pane.draw(1.0));
}

#[test]
fn text_from_the_page_goes_out_in_the_order_it_came() {
    let mut pane = pane();
    pane.feed(b"\x1b[?2004h", 0.0);
    pane.take_notices();
    pane.input("a", true, 1.0);
    assert!(pane.paste("b\nc", true, 2.0));
    pane.input("d", true, 3.0);
    assert_eq!(sent(&mut pane), b"a\x1b[200~b\rc\x1b[201~d");
}

#[test]
fn a_mark_names_the_row_it_was_printed_on_though_later_bytes_scrolled_it() {
    let mut pane = pane();
    let output = format!("one\r\n\x1b]133;A\x07$ {}", "\r\n".repeat(ROWS * 2));
    pane.feed(output.as_bytes(), 0.0);
    let mark = pane
        .take_notices()
        .into_iter()
        .find_map(|notice| match notice {
            Notice::Osc {
                code: 133,
                anchor,
                row,
                payload,
            } => Some((anchor, row, payload)),
            _ => None,
        });
    let (anchor, row, payload) = mark.expect("the mark is reported");
    assert!(anchor != 0);
    assert_eq!((row, payload.as_slice()), (1, b"A".as_slice()));
}

#[test]
fn a_find_shows_its_match_and_reports_where_it_is() {
    let mut pane = filled(100);
    pane.find("line 7", false, false, false, false, false, 1.0);
    let found = pane
        .take_notices()
        .into_iter()
        .find_map(|notice| match notice {
            Notice::Found {
                count,
                range,
                invalid,
                ..
            } => Some((count, range, invalid)),
            _ => None,
        });
    let (count, range, invalid) = found.expect("answered");
    assert!(!invalid);
    assert_eq!(count, 11, "7 and 70 to 79");
    let [row, from, end_row, to] = range.expect("a match");
    assert_eq!((from, end_row, to), (0, row, 6));
    let [.., first, _, _, _, _, _, _, _] = pane.state().0;
    assert!((first..first + ROWS as i32).contains(&row));

    // Whole-word restricts "line 7" to only row 7, excluding 70..=79.
    pane.find("line 7", false, false, false, false, true, 2.0);
    let found = pane
        .take_notices()
        .into_iter()
        .find_map(|notice| match notice {
            Notice::Found {
                count,
                range,
                invalid,
                ..
            } => Some((count, range, invalid)),
            _ => None,
        });
    let (count, range, invalid) = found.expect("whole-word answered");
    assert!(!invalid);
    assert_eq!(count, 1);
    assert!(range.is_some());

    // Regex matches digits, and invalid regex reports invalid without panicking.
    pane.find(r"line 7[0-4]", false, false, false, true, true, 3.0);
    let found = pane
        .take_notices()
        .into_iter()
        .find_map(|notice| match notice {
            Notice::Found { count, invalid, .. } => Some((count, invalid)),
            _ => None,
        });
    assert_eq!(found, Some((5, false)));

    pane.find("[invalid", false, false, false, true, false, 4.0);
    let found = pane
        .take_notices()
        .into_iter()
        .find_map(|notice| match notice {
            Notice::Found {
                index,
                count,
                range,
                invalid,
            } => Some((index, count, range, invalid)),
            _ => None,
        });
    assert_eq!(found, Some((-1, 0, None, true)));
}

#[test]
fn hostile_arguments_are_clamped_not_trusted() {
    let mut pane = filled(30);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1e300, 1e300] {
        pane.wheel((value, value), false, (value, value), NONE, value);
        pane.wheel((value, value), true, (value, value), NONE, value);
        for kind in [Pointer::Down, Pointer::Move, Pointer::Up] {
            pane.pointer(kind, 9, (value, value), Mods(255), u32::MAX, value);
        }
        pane.scroll(ScrollTo::Line(i32::MIN), value);
        pane.scroll(ScrollTo::By(i32::MIN), value);
        pane.draw(value);
        pane.wake(value);
        pane.state();
    }
    pane.set_theme(&[0; 3]);
    pane.underline(i32::MAX, i32::MIN, i32::MIN, i32::MAX);
    pane.select_rows(usize::MAX, 0);
    pane.resize(0, 0);
    pane.draw(1.0);
    assert!(!pane.set_metrics(0, 0, 0));
}

/// A program's whole screen as one synchronized update, every row naming the frame.
fn update(frame: usize) -> Vec<u8> {
    let rows: String = (1..=ROWS)
        .map(|row| format!("\x1b[{row};1Hframe {frame:03}"))
        .collect();
    format!("\x1b[?2026h{rows}\x1b[?2026l").into_bytes()
}

/// The frame every row on screen belongs to, if it is the same one.
fn whole(pane: &mut Pane) -> Option<String> {
    let text = String::from_utf8(pane.term.serialize()).unwrap();
    let mut names: Vec<_> = text
        .match_indices("frame ")
        .map(|(at, _)| &text[at + 6..at + 9])
        .collect();
    assert_eq!(names.len(), ROWS);
    names.dedup();
    (names.len() == 1).then(|| names[0].to_owned())
}

#[test]
fn updates_that_never_pause_are_all_drawn_and_never_in_part() {
    let size = update(0).len();
    for cut in 1..size {
        let mut pane = pane();
        let output: Vec<u8> = (0..6).flat_map(update).collect();
        pane.feed(&output[..size + cut], 0.0);
        assert!(pane.draw(1.0), "cut {cut}");
        assert_eq!(whole(&mut pane).as_deref(), Some("000"), "cut {cut}");
        for frame in 1..5 {
            let now = frame as f64 * 17.0;
            pane.feed(&output[frame * size + cut..(frame + 1) * size + cut], now);
            assert!(pane.draw(now), "cut {cut}, frame {frame}");
            assert_eq!(whole(&mut pane), Some(format!("{frame:03}")), "cut {cut}");
        }
    }
}

#[test]
fn an_update_that_stays_open_is_shown_as_it_stands() {
    let mut pane = pane();
    pane.feed(b"before\x1b[?2026h\r\nafter", 0.0);
    pane.draw(0.0);
    assert!(
        !String::from_utf8(pane.term.serialize())
            .unwrap()
            .contains("after")
    );
    assert_eq!(pane.wake(0.0), Some(150.0), "no frames for nothing");
    pane.draw(100.0);
    assert!(
        !String::from_utf8(pane.term.serialize())
            .unwrap()
            .contains("after")
    );
    assert!(pane.draw(200.0));
    assert!(
        String::from_utf8(pane.term.serialize())
            .unwrap()
            .contains("after")
    );

    // The same for one too large to hold back, and for whoever asks for everything.
    let mut large = b"\x1b[?2026h".to_vec();
    large.resize(200 * 1024, b'x');
    pane.feed(&large, 300.0);
    assert!(
        String::from_utf8(pane.term.serialize())
            .unwrap()
            .contains("xxx")
    );
    pane.feed(b"\x1b[?2026l\x1b[?2026hlast", 400.0);
    assert!(
        String::from_utf8(pane.serialize())
            .unwrap()
            .contains("last")
    );
}

#[test]
fn holding_output_back_changes_nothing_in_the_end() {
    let output: Vec<u8> = [
        &update(1)[..],
        b"text\r\n\x1b[?25;2026hmore\x1b[6n\x1b[?2026l",
        &update(2),
        b"\x1b[?2026h\x1b[?2026h\x1b]0;name\x07\x1b[?2026l",
    ]
    .concat();
    let mut plain = waylode_term_vt::Terminal::new(20, ROWS, 1000);
    plain.feed(&output);
    for step in 1..output.len() {
        let mut pane = pane();
        output.chunks(step).for_each(|part| pane.feed(part, 0.0));
        assert_eq!(
            pane.term.serialize(),
            plain.serialize(),
            "in pieces of {step}"
        );
        assert_eq!(sent(&mut pane), b"\x1b[10;5R", "in pieces of {step}");
    }
}

#[test]
fn a_pointer_that_stays_in_its_cell_is_told_once() {
    let moves = |pane: &mut Pane, at: &[(f64, f64)]| {
        for point in at {
            pane.pointer(Pointer::Move, 0, *point, NONE, 0, 0.0);
        }
        String::from_utf8(sent(pane)).unwrap()
    };
    let mut pane = pane();
    pane.feed(b"\x1b[?1003h\x1b[?1006h", 0.0);
    // The second is another pixel of the same cell; coming back to a cell is news again.
    assert_eq!(
        moves(
            &mut pane,
            &[(12.0, 5.0), (15.0, 9.0), (25.0, 5.0), (12.0, 5.0)]
        ),
        "\x1b[<35;2;1M\x1b[<35;3;1M\x1b[<35;2;1M"
    );
    pane.pointer(Pointer::Move, 0, (12.0, 5.0), SHIFT, 0, 0.0);
    assert_eq!(
        sent(&mut pane),
        b"\x1b[<39;2;1M",
        "another modifier is news"
    );
    // A program that asked for pixels is told each one.
    pane.feed(b"\x1b[?1016h", 0.0);
    assert_eq!(
        moves(&mut pane, &[(13.0, 5.0), (13.0, 5.0), (14.0, 5.0)]),
        "\x1b[<35;13;5M\x1b[<35;14;5M"
    );
    // A second press on the same cell is always news.
    for _ in 0..2 {
        pane.pointer(Pointer::Down, 0, (14.0, 5.0), NONE, 1, 0.0);
        pane.pointer(Pointer::Up, 0, (14.0, 5.0), NONE, 1, 0.0);
    }
    assert_eq!(
        String::from_utf8(sent(&mut pane))
            .unwrap()
            .matches('M')
            .count(),
        2
    );
}

#[test]
fn an_update_that_stays_open_ends_in_a_pane_nobody_sees() {
    let mut pane = pane();
    pane.feed(b"\x1b[?2026h\r\nafter\x1b[6n\x07\x1b]0;name\x07", 0.0);
    assert_eq!(pane.idle(1.0), Some(150.0));
    assert!(pane.take_notices().is_empty());
    assert_eq!(pane.idle(151.0), None);
    let told = pane.take_notices();
    assert!(
        told.contains(&Notice::Data(b"\x1b[2;6R".to_vec())),
        "{told:?}"
    );
    assert!(told.contains(&Notice::Bell) && told.contains(&Notice::Title("name".to_owned())));
}

#[test]
fn a_paste_for_the_wrong_mode_is_refused_whole() {
    let mut pane = pane();
    pane.feed(b"\x1b[?2004h", 0.0);
    assert!(!pane.paste("one\ntwo", false, 1.0));
    assert_eq!(sent(&mut pane), b"");
    assert!(pane.paste("one\ntwo", true, 1.0));
    assert_eq!(sent(&mut pane), b"\x1b[200~one\rtwo\x1b[201~");
    pane.feed(b"\x1b[?2004l", 2.0);
    assert!(!pane.paste("one\ntwo", true, 3.0));
    assert_eq!(sent(&mut pane), b"");
}

#[test]
fn long_work_is_done_in_steps_and_ends_the_same() {
    let hostile = "\u{6f22}\x1b[99999b\x1b[6n".repeat(3000);
    let wrapped = format!("\x1b[?2026h{hostile}\x1b[?2026l\x1b[?2026h{hostile}");
    let mut plain = waylode_term_vt::Terminal::new(20, ROWS, 1000);
    plain.feed(wrapped.as_bytes());
    let mut pane = pane();
    let (mut steps, mut answers) = (0, 0);
    let mut work = |pane: &mut Pane| {
        while pane.is_busy() {
            pane.go_on();
            steps += 1;
            // Between two steps the person's key is sent at once.
            pane.input("\x03", true, 0.0);
            let out = sent(pane);
            assert_eq!(out.last(), Some(&3));
            answers += out.iter().filter(|byte| **byte == b'R').count();
        }
    };
    for part in wrapped.as_bytes().chunks(60_000) {
        pane.feed(part, 0.0);
        work(&mut pane);
    }
    pane.settle();
    work(&mut pane);
    pane.idle(0.0);
    assert!(steps > 100, "{steps}");
    assert_eq!(
        answers + sent(&mut pane).iter().filter(|byte| **byte == b'R').count(),
        6000
    );
    assert_eq!(pane.term.serialize(), plain.serialize());
}

#[test]
fn many_updates_are_searched_for_their_end_once() {
    // Each is closed in a way that is not looked for, so the only end there is stands at the very end.
    let mut bytes = b"\x1b[?2026h\x1b[?2026;1l".repeat(6000);
    bytes.extend(b"\x1b[?2026l");
    assert!(bytes.len() < 128 * 1024);
    let mut pane = pane();
    SEARCHED.set(0);
    pane.feed(&bytes, 0.0);
    while pane.is_busy() {
        pane.go_on();
    }
    assert!(SEARCHED.get() <= bytes.len(), "{}", SEARCHED.get());
}

#[test]
fn the_work_of_many_updates_counts_as_one() {
    // One of these is just short of a step's work.
    let update = format!("\x1b[?2026h{}\x1b[?2026l", "\x1b#8".repeat(34));
    let mut pane = Pane::new(300, 100, 0);
    pane.feed(update.as_bytes(), 0.0);
    assert!(!pane.is_busy());
    pane.feed(update.repeat(20).as_bytes(), 0.0);
    let mut steps = 1;
    while pane.is_busy() {
        pane.go_on();
        steps += 1;
    }
    assert!((15..=25).contains(&steps), "{steps}");
}

#[test]
fn someone_who_reads_further_up_keeps_the_text_through_a_resize() {
    let mut pane = Pane::new(60, ROWS, 1000);
    assert!(pane.set_metrics(CELL_W as u32, CELL_H as u32, 512));
    for line in 0..200 {
        let text = "word ".repeat(1 + line % 15);
        pane.feed(format!("#{line} {text}\r\n").as_bytes(), 0.0);
    }
    let top = |pane: &Pane| {
        let mut text = String::new();
        let row = pane.term.history_rows() - rows_up(pane);
        pane.term.row_text(row, false, &mut text, &mut Vec::new());
        text.split(' ').next().unwrap().to_owned()
    };
    while !top(&pane).starts_with("#100") {
        pane.scroll(ScrollTo::By(-1), 0.0);
    }
    pane.wheel((-7.0, -7.0), false, (5.0, 5.0), NONE, 0.0);
    let offset = pane.view.position().sub_px;
    assert!(offset > 0.0);
    for cols in (20..60).rev().chain(20..90) {
        pane.resize(cols, 4 + cols % 9);
        assert_eq!(top(&pane), "#100", "{cols} columns");
        assert_eq!(pane.view.position().sub_px, offset);
    }
    // The last rows come onto the screen of a taller window, and then it is at the bottom.
    pane.resize(90, 500);
    assert_eq!(rows_up(&pane), 0);
}

#[test]
fn a_resize_that_takes_the_text_away_shows_the_oldest_row_and_the_bottom_stays_the_bottom() {
    let mut pane = Pane::new(60, ROWS, 100);
    let text = "word ".repeat(11);
    pane.feed(format!("{text}\r\n").repeat(150).as_bytes(), 0.0);
    pane.scroll(ScrollTo::Line(5), 0.0);
    pane.resize(20, ROWS);
    assert_eq!(rows_up(&pane), pane.term.history_rows());
    pane.key("a", "KeyA", NONE, 0.0);
    for cols in [90, 15, 60] {
        pane.resize(cols, 7 + cols % 4);
        pane.feed(b"more\r\n", 0.0);
        pane.state();
        assert!(pane.view.is_at_bottom(), "{cols} columns");
    }
}

#[test]
fn a_window_that_grew_under_a_full_screen_program_shows_the_same_rows_after_it() {
    for from in [0, 3, 50] {
        let mut pane = filled(100);
        pane.scroll(ScrollTo::Line(from), 0.0);
        pane.feed(b"\x1b[?1049h", 0.0);
        pane.state();
        pane.resize(20, ROWS + 6);
        pane.feed(b"\x1b[?1049l", 0.0);
        pane.state();
        assert_eq!(pane.term.history_rows() - rows_up(&pane), from as usize);
    }
}

#[test]
fn a_long_line_read_in_its_middle_does_not_creep_while_the_window_is_dragged() {
    let mut pane = Pane::new(59, ROWS, 5000);
    // Forty rows, each character once.
    let line: String = (0x4e00..0x4e00 + 40 * 29)
        .filter_map(char::from_u32)
        .collect();
    pane.feed(format!("before\r\n{line}\r\n").as_bytes(), 0.0);
    pane.feed("after\r\n".repeat(50).as_bytes(), 0.0);
    let top = |pane: &Pane| {
        let mut text = String::new();
        let row = pane.term.history_rows() - rows_up(pane);
        pane.term.row_text(row, false, &mut text, &mut Vec::new());
        text
    };
    pane.scroll(ScrollTo::Line(21), 0.0);
    let read = top(&pane);
    let first = read.chars().next().unwrap();
    assert!(line.contains(first) && !line.starts_with(first));
    for cols in (20..59).rev().chain(20..90).chain((59..89).rev()) {
        pane.resize(cols, ROWS);
        assert!(top(&pane).contains(first), "{cols} columns");
        // Output does not move it either.
        pane.feed(b"more\r\n", 0.0);
        pane.state();
    }
    assert_eq!(top(&pane), read);
    // Scrolled on: from there.
    pane.scroll(ScrollTo::By(1), 0.0);
    let next = top(&pane);
    pane.resize(30, ROWS);
    pane.resize(59, ROWS);
    assert_eq!(top(&pane), next);
}

#[test]
fn a_resize_on_the_way_to_the_bottom_does_not_stop_it() {
    let mut pane = filled(100);
    pane.scroll(ScrollTo::Line(50), 0.0);
    pane.view.glide_to_bottom(&pane.term, 0.0);
    pane.draw(16.0);
    assert!(!pane.view.is_at_bottom());
    pane.resize(15, ROWS);
    for frame in 2..60 {
        pane.feed(b"more\r\n", 0.0);
        pane.draw(f64::from(frame) * 16.0);
    }
    assert!(pane.view.is_at_bottom());
}
