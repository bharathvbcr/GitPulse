//! Interactive `VtCore<EventQueue>` integration tests: event delivery (DSR, DA,
//! OSC 11, XTWINOPS, ClipboardStore, ClipboardLoad, Bell, Wakeup), scrollback,
//! selection, regex/semantic search, incremental damage, and `ed2_in_place`
//! full-damage + selection-clearing reporting.

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{ClipboardType, Config, Osc52, TermDamage};
use alacritty_terminal::vte::ansi::Rgb;
use waylode_vt::{EventQueue, Switches, VtCore};

#[test]
fn event_queue_delivers_interactive_events() {
    let queue = EventQueue::new();
    let config = Config {
        osc52: Osc52::CopyPaste,
        scrolling_history: 100,
        ..Config::default()
    };
    let mut core =
        VtCore::with_config_and_listener(10, 40, config, Switches::default(), queue.clone());
    assert!(core.listener().is_empty());

    // DSR status (5n), DSR cursor position (6n), Primary DA (c), OSC 11 background query,
    // XTWINOPS text area size in chars (18t) and pixels (14t), OSC 52 store & load, Bell.
    core.feed(b"\x1b[5n\x1b[6n\x1b[c\x1b]11;?\x07\x1b[18t\x1b[14t\x1b]52;c;aGVsbG8=\x07\x1b]52;c;?\x07\x07");
    core.listener().send_event(Event::Wakeup);

    let events = queue.drain();
    assert!(queue.is_empty());

    let pty_writes: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::PtyWrite(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        pty_writes.contains(&"\x1b[0n"),
        "expected DSR 5n reply in {pty_writes:?}"
    );
    assert!(
        pty_writes.contains(&"\x1b[1;1R"),
        "expected DSR 6n CPR reply in {pty_writes:?}"
    );
    assert!(
        pty_writes.iter().any(|s| s.starts_with("\x1b[?6")),
        "expected DA reply in {pty_writes:?}"
    );

    assert!(
        pty_writes.contains(&"\x1b[8;10;40t"),
        "expected XTWINOPS 18t reply in {pty_writes:?}"
    );

    let mut saw_color = false;
    let mut size_requests = 0usize;
    let mut saw_clipboard_store = false;
    let mut saw_clipboard_load = false;
    let mut saw_bell = false;
    let mut saw_wakeup = false;

    for event in &events {
        match event {
            Event::ColorRequest(index, fmt) => {
                saw_color = true;
                assert_eq!(*index, 257); // NamedColor::Background
                let formatted = fmt(Rgb {
                    r: 0x10,
                    g: 0x20,
                    b: 0x30,
                });
                assert!(formatted.contains("rgb:1010/2020/3030"), "{formatted:?}");
            }
            Event::TextAreaSizeRequest(fmt) => {
                size_requests += 1;
                let formatted = fmt(WindowSize {
                    num_lines: 10,
                    num_cols: 40,
                    cell_width: 8,
                    cell_height: 16,
                });
                assert_eq!(formatted, "\x1b[4;160;320t");
            }
            Event::ClipboardStore(ClipboardType::Clipboard, text) => {
                saw_clipboard_store = true;
                assert_eq!(text, "hello");
            }
            Event::ClipboardLoad(ClipboardType::Clipboard, fmt) => {
                saw_clipboard_load = true;
                let formatted = fmt("world");
                assert!(formatted.contains("d29ybGQ="), "{formatted:?}");
            }
            Event::Bell => saw_bell = true,
            Event::Wakeup => saw_wakeup = true,
            _ => {}
        }
    }

    assert!(saw_color, "expected OSC 11 ColorRequest");
    assert_eq!(
        size_requests, 1,
        "expected XTWINOPS 14t TextAreaSizeRequest"
    );
    assert!(saw_clipboard_store, "expected OSC 52 ClipboardStore");
    assert!(saw_clipboard_load, "expected OSC 52 ClipboardLoad");
    assert!(saw_bell, "expected Bell");
    assert!(saw_wakeup, "expected Wakeup");
}

#[test]
fn with_config_and_listener_respects_custom_config_and_switches() {
    let config = Config {
        scrolling_history: 5,
        ..Config::default()
    };
    let mut core =
        VtCore::with_config_and_listener(3, 20, config, Switches::default(), EventQueue::new());
    for i in 0..20 {
        core.feed(format!("row-{i}\r\n").as_bytes());
    }
    assert_eq!(core.history_size(), 5);
}

#[test]
fn scrollback_navigation_and_history_size() {
    let mut core = VtCore::with_listener(3, 20, 50, EventQueue::new());
    assert_eq!(core.history_size(), 0);
    assert_eq!(core.display_offset(), 0);

    for i in 0..10 {
        core.feed(format!("line-{i}\r\n").as_bytes());
    }
    assert!(core.history_size() >= 8);
    assert_eq!(core.display_offset(), 0);

    core.scroll_display(Scroll::Delta(4));
    assert_eq!(core.display_offset(), 4);

    core.scroll_display(Scroll::Top);
    assert_eq!(core.display_offset(), core.history_size());

    core.scroll_display(Scroll::Bottom);
    assert_eq!(core.display_offset(), 0);

    let history_point = Point::new(Line(-(core.history_size() as i32)), Column(0));
    core.scroll_to_point(history_point);
    assert!(core.display_offset() > 0);
}

#[test]
fn selection_lifecycle_and_bounds_to_string() {
    let mut core = VtCore::with_listener(4, 20, 50, EventQueue::new());
    core.feed(b"hello world\r\nsecond line");

    assert_eq!(core.selection_to_string(), None);

    let sel = Selection::new(
        SelectionType::Simple,
        Point::new(Line(0), Column(0)),
        Side::Left,
    );
    core.set_selection(sel);
    core.update_selection(Point::new(Line(0), Column(4)), Side::Right);
    assert_eq!(core.selection_to_string().as_deref(), Some("hello"));

    // Extend selection across lines.
    core.update_selection(Point::new(Line(1), Column(5)), Side::Right);
    assert_eq!(
        core.selection_to_string().as_deref(),
        Some("hello world\nsecond")
    );

    // Direct bounds_to_string extraction.
    let extracted = core.bounds_to_string(
        Point::new(Line(0), Column(6)),
        Point::new(Line(0), Column(10)),
    );
    assert_eq!(extracted, "world");

    // Selection is reflected in renderable_content().
    assert!(core.renderable_content().selection.is_some());

    core.clear_selection();
    assert_eq!(core.selection_to_string(), None);
    assert!(core.renderable_content().selection.is_none());
}

#[test]
fn regex_and_semantic_search() {
    let mut core = VtCore::with_listener(5, 30, 50, EventQueue::new());
    core.feed(b"alpha foo_bar omega\r\nrepeat foo_bar end");

    let mut regex = RegexSearch::new("foo_bar").expect("valid regex");
    let first = core
        .search_next(
            &mut regex,
            Point::new(Line(0), Column(0)),
            Direction::Right,
            Side::Left,
            None,
        )
        .expect("first match");
    assert_eq!(*first.start(), Point::new(Line(0), Column(6)));
    assert_eq!(*first.end(), Point::new(Line(0), Column(12)));

    let right = core
        .regex_search_right(
            &mut regex,
            Point::new(Line(1), Column(0)),
            Point::new(Line(1), Column(29)),
        )
        .expect("right search match");
    assert_eq!(*right.start(), Point::new(Line(1), Column(7)));
    assert_eq!(*right.end(), Point::new(Line(1), Column(13)));

    let left = core
        .regex_search_left(
            &mut regex,
            Point::new(Line(1), Column(29)),
            Point::new(Line(0), Column(0)),
        )
        .expect("left search match");
    assert_eq!(*left.start(), Point::new(Line(1), Column(7)));

    // Semantic search around `foo_bar` on line 0 (cols 6..=12).
    let mid = Point::new(Line(0), Column(9));
    assert_eq!(
        core.semantic_search_left(mid),
        Point::new(Line(0), Column(6))
    );
    assert_eq!(
        core.semantic_search_right(mid),
        Point::new(Line(0), Column(12))
    );
}

#[test]
fn incremental_damage_and_focus_state() {
    let mut core = VtCore::with_listener(4, 20, 50, EventQueue::new());
    // Initial state is fully damaged.
    assert!(matches!(core.damage(), TermDamage::Full));
    core.reset_damage();

    // Writing a single character produces partial damage on line 0.
    core.feed(b"x");
    match core.damage() {
        TermDamage::Partial(iter) => {
            let damaged: Vec<_> = iter.collect();
            assert!(!damaged.is_empty(), "expected partial damage for line 0");
            assert!(damaged.iter().any(|d| d.line == 0));
        }
        TermDamage::Full => panic!("expected partial damage after single char write"),
    }
    core.reset_damage();

    // Focus toggle is observable through `term().is_focused` and `renderable_content()`.
    core.set_focused(true);
    assert!(core.term().is_focused);
    core.set_focused(false);
    assert!(!core.term().is_focused);
}

#[test]
fn ed2_in_place_clears_selection_and_forces_full_damage_until_reset() {
    let mut core = VtCore::with_listener(4, 20, 50, EventQueue::new());
    core.feed(b"hello world\r\nsecond line");
    let _ = core.damage();
    core.reset_damage();

    // Set an active selection before ED 2.
    let mut sel = Selection::new(
        SelectionType::Simple,
        Point::new(Line(0), Column(0)),
        Side::Left,
    );
    sel.update(Point::new(Line(0), Column(4)), Side::Right);
    core.set_selection(sel);
    assert_eq!(core.selection_to_string().as_deref(), Some("hello"));

    // Primary-screen ED 2 (`ESC[2J`) goes through `Guard::clear_screen`'s `ed2_in_place` branch.
    core.feed(b"\x1b[2J");

    // Selection must be cleared.
    assert_eq!(core.selection_to_string(), None);
    assert!(core.renderable_content().selection.is_none());

    // `damage()` must report `TermDamage::Full` repeatedly until `reset_damage()`.
    assert!(matches!(core.damage(), TermDamage::Full));
    assert!(matches!(core.damage(), TermDamage::Full));

    core.reset_damage();

    // Subsequent small write returns to incremental partial damage.
    core.feed(b"a");
    assert!(
        matches!(core.damage(), TermDamage::Partial(_)),
        "expected partial damage after reset_damage()"
    );
}
