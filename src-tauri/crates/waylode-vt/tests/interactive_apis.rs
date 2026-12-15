//! Integration tests for `VtCore<L>`, `EventQueue`, interactive viewport,
//! selection, search, rendering, and `ed2_in_place` damage/selection handling.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::{ClipboardType, Config, Osc52, TermDamage, TermMode};
use alacritty_terminal::vte::ansi::Rgb;
use waylode_vt::{EventQueue, Switches, VtCore};

fn interactive_core(rows: usize, cols: usize, scrollback: usize) -> VtCore<EventQueue> {
    VtCore::with_listener(
        rows,
        cols,
        scrollback,
        Switches::default(),
        EventQueue::new(),
    )
}

#[test]
fn event_queue_delivers_dsr_da_color_size_clipboard_and_bell() {
    let config = Config {
        scrolling_history: 100,
        osc52: Osc52::CopyPaste,
        ..Config::default()
    };
    let mut core =
        VtCore::with_config_and_listener(5, 20, config, Switches::default(), EventQueue::new());

    // Move cursor to row 2, col 3 (1-based) and emit queries + clipboard + bell:
    // - DSR CPR (`ESC [ 6 n`) -> PtyWrite("\x1b[2;3R")
    // - DSR status (`ESC [ 5 n`) -> PtyWrite("\x1b[0n")
    // - DA (`ESC [ c`) -> PtyWrite("\x1b[?6c")
    // - OSC 11 background query -> ColorRequest(257, fmt)
    // - XTWINOPS pixel size (`ESC [ 14 t`) -> TextAreaSizeRequest(fmt)
    // - XTWINOPS char size (`ESC [ 18 t`) -> PtyWrite("\x1b[8;5;20t")
    // - OSC 52 store ("hello" in base64 = "aGVsbG8=") -> ClipboardStore
    // - OSC 52 load ("?") -> ClipboardLoad
    // - BEL (`\x07`) -> Bell
    core.feed(
        b"\x1b[2;3H\x1b[6n\x1b[5n\x1b[c\x1b]11;?\x07\x1b[14t\x1b[18t\x1b]52;c;aGVsbG8=\x07\x1b]52;c;?\x07\x07",
    );

    let events = core.listener().drain_events();
    assert!(
        core.listener().drain_events().is_empty(),
        "drain_events must empty the queue"
    );

    let mut pty_writes = Vec::new();
    let mut color_reply = None;
    let mut size_reply = None;
    let mut clipboard_store = None;
    let mut clipboard_load_reply = None;
    let mut bell_count = 0usize;

    for event in events {
        match event {
            Event::PtyWrite(text) => pty_writes.push(text),
            Event::ColorRequest(_index, formatter) => {
                color_reply = Some(formatter(Rgb {
                    r: 0x11,
                    g: 0x22,
                    b: 0x33,
                }));
            }
            Event::TextAreaSizeRequest(formatter) => {
                size_reply = Some(formatter(WindowSize {
                    num_lines: 5,
                    num_cols: 20,
                    cell_width: 8,
                    cell_height: 16,
                }));
            }
            Event::ClipboardStore(ty, text) => {
                clipboard_store = Some((ty, text));
            }
            Event::ClipboardLoad(ty, formatter) => {
                clipboard_load_reply = Some((ty, formatter("world")));
            }
            Event::Bell => bell_count += 1,
            _ => {}
        }
    }

    assert!(
        pty_writes.iter().any(|s| s == "\x1b[2;3R"),
        "expected CPR reply in {pty_writes:?}"
    );
    assert!(
        pty_writes.iter().any(|s| s == "\x1b[0n"),
        "expected DSR status reply in {pty_writes:?}"
    );
    assert!(
        pty_writes.iter().any(|s| s.starts_with("\x1b[?")),
        "expected DA reply in {pty_writes:?}"
    );
    assert!(
        pty_writes.iter().any(|s| s == "\x1b[8;5;20t"),
        "expected XTWINOPS 18t char-size reply in {pty_writes:?}"
    );

    let color_reply = color_reply.expect("expected OSC 11 ColorRequest");
    assert!(
        color_reply.contains("rgb:1111/2222/3333"),
        "unexpected color reply: {color_reply:?}"
    );

    let size_reply = size_reply.expect("expected XTWINOPS 14t TextAreaSizeRequest");
    assert_eq!(size_reply, "\x1b[4;80;160t");

    assert_eq!(
        clipboard_store,
        Some((ClipboardType::Clipboard, "hello".to_string()))
    );

    let (load_ty, load_reply) = clipboard_load_reply.expect("expected OSC 52 ClipboardLoad");
    assert_eq!(load_ty, ClipboardType::Clipboard);
    assert!(
        load_reply.contains("d29ybGQ="),
        "expected base64('world') in OSC 52 reply: {load_reply:?}"
    );

    assert_eq!(bell_count, 1);
}

#[test]
fn queries_inside_dec_2026_sync_update_emit_only_when_closed() {
    const BSU: &[u8] = b"\x1b[?2026h";
    const ESU: &[u8] = b"\x1b[?2026l";

    let mut core = interactive_core(4, 20, 100);
    core.feed(BSU);
    core.feed(b"abc\x1b[6n");
    assert!(
        core.listener().drain_events().is_empty(),
        "query inside open synchronized update must stay held"
    );

    core.feed(ESU);
    let events = core.listener().drain_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::PtyWrite(s) if s == "\x1b[1;4R")),
        "expected CPR reply after ESU, got {events:?}"
    );

    // Same behaviour when closed via stop_sync().
    core.feed(BSU);
    core.feed(b"\x1b[5n");
    assert!(core.listener().drain_events().is_empty());
    core.stop_sync();
    let events = core.listener().drain_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::PtyWrite(s) if s == "\x1b[0n")),
        "expected DSR reply after stop_sync, got {events:?}"
    );
}

#[test]
fn custom_listener_and_config_options_work() {
    #[derive(Clone, Default)]
    struct CountingListener {
        bells: Arc<AtomicUsize>,
    }

    impl EventListener for CountingListener {
        fn send_event(&self, event: Event) {
            if matches!(event, Event::Bell) {
                self.bells.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let config = Config {
        scrolling_history: 50,
        kitty_keyboard: true,
        ..Config::default()
    };
    let mut core = VtCore::with_config_and_listener(
        4,
        20,
        config,
        Switches::default(),
        CountingListener::default(),
    );
    // Enable kitty keyboard disambiguate mode (`CSI > 1 u`) and ring bell.
    core.feed(b"\x1b[>1u\x07\x07");
    assert_eq!(core.listener().bells.load(Ordering::Relaxed), 2);
    assert!(
        core.term()
            .mode()
            .contains(TermMode::DISAMBIGUATE_ESC_CODES),
        "kitty_keyboard config should allow CSI > 1 u"
    );
}

#[test]
fn viewport_scrollback_navigation_tracks_history_and_display_offset() {
    let mut core = interactive_core(3, 20, 50);
    for i in 0..10 {
        core.feed(format!("line-{i}\r\n").as_bytes());
    }

    assert!(core.history_size() >= 7, "history={}", core.history_size());
    assert_eq!(core.display_offset(), 0);

    core.scroll_display(Scroll::Delta(3));
    assert_eq!(core.display_offset(), 3);

    core.scroll_to_point(Point::new(Line(-5), Column(0)));
    assert!(
        core.display_offset() >= 5,
        "expected viewport to include line -5, display_offset={}",
        core.display_offset()
    );

    core.scroll_display(Scroll::Bottom);
    assert_eq!(core.display_offset(), 0);
}

#[test]
fn selection_and_bounds_extraction() {
    let mut core = interactive_core(4, 20, 50);
    core.feed(b"alpha beta gamma\r\nsecond line");

    assert_eq!(core.selection_to_string(), None);

    let sel = Selection::new(
        SelectionType::Simple,
        Point::new(Line(0), Column(6)),
        Side::Left,
    );
    core.set_selection(Some(sel));
    core.update_selection(Point::new(Line(0), Column(9)), Side::Right);

    assert_eq!(core.selection_to_string().as_deref(), Some("beta"));
    assert_eq!(
        core.bounds_to_string(
            Point::new(Line(0), Column(0)),
            Point::new(Line(0), Column(4))
        ),
        "alpha"
    );

    core.clear_selection();
    assert_eq!(core.selection_to_string(), None);
}

#[test]
fn regex_and_semantic_search() {
    let mut core = interactive_core(4, 30, 50);
    core.feed(b"foo bar_baz foo\r\nhello world");

    let mut regex = RegexSearch::new("foo").expect("valid regex");
    let first = core
        .search_next(
            &mut regex,
            Point::new(Line(0), Column(0)),
            Direction::Right,
            Side::Left,
            None,
        )
        .expect("first match");
    assert_eq!(*first.start(), Point::new(Line(0), Column(0)));
    assert_eq!(*first.end(), Point::new(Line(0), Column(2)));

    let right = core
        .regex_search_right(
            &mut regex,
            Point::new(Line(0), Column(4)),
            Point::new(Line(1), Column(29)),
        )
        .expect("second match to the right");
    assert_eq!(*right.start(), Point::new(Line(0), Column(12)));
    assert_eq!(*right.end(), Point::new(Line(0), Column(14)));

    let left = core
        .regex_search_left(
            &mut regex,
            Point::new(Line(0), Column(10)),
            Point::new(Line(0), Column(0)),
        )
        .expect("match to the left");
    assert_eq!(*left.start(), Point::new(Line(0), Column(0)));
    assert_eq!(*left.end(), Point::new(Line(0), Column(2)));

    let mid = Point::new(Line(0), Column(6)); // inside "bar_baz"
    let word_start = core.semantic_search_left(mid);
    let word_end = core.semantic_search_right(mid);
    assert_eq!(core.bounds_to_string(word_start, word_end), "bar_baz");
}

#[test]
fn renderable_content_focus_incremental_damage_and_ed2_in_place_full_damage() {
    let mut core = interactive_core(4, 20, 50);

    // Focus toggling.
    core.set_focused(true);
    assert!(core.term().is_focused);
    core.set_focused(false);
    assert!(!core.term().is_focused);

    // Newly created terminal starts fully damaged.
    assert!(matches!(core.damage(), TermDamage::Full));
    core.reset_damage();

    // Writing on row 0 produces partial damage covering row 0.
    core.feed(b"hello");
    match core.damage() {
        TermDamage::Partial(iter) => {
            let damaged: Vec<_> = iter.collect();
            assert!(
                damaged
                    .iter()
                    .any(|d| d.line == 0 && d.left == 0 && d.right >= 4),
                "expected row 0 damage covering 'hello', got {damaged:?}"
            );
        }
        TermDamage::Full => panic!("expected partial damage after single-line write"),
    }
    core.reset_damage();

    // Renderable content exposes the written text.
    {
        let content = core.renderable_content();
        let row0: String = content
            .display_iter
            .filter(|cell| cell.point.line == Line(0) && cell.point.column.0 < 5)
            .map(|cell| cell.c)
            .collect();
        assert_eq!(row0, "hello");
    }

    // Set an active selection, then trigger `ed2_in_place` (`ESC [ 2 J` on primary screen).
    let mut sel = Selection::new(
        SelectionType::Simple,
        Point::new(Line(0), Column(0)),
        Side::Left,
    );
    sel.update(Point::new(Line(0), Column(4)), Side::Right);
    core.set_selection(Some(sel));
    assert_eq!(core.selection_to_string().as_deref(), Some("hello"));

    core.feed(b"\x1b[2J");

    assert_eq!(
        core.selection_to_string(),
        None,
        "ed2_in_place must clear active selection"
    );
    assert!(
        matches!(core.damage(), TermDamage::Full),
        "ed2_in_place must report TermDamage::Full"
    );
    assert!(
        matches!(core.damage(), TermDamage::Full),
        "full damage must persist until reset_damage"
    );

    core.reset_damage();
    assert!(
        matches!(core.damage(), TermDamage::Partial(_)),
        "after reset_damage, damage should return to partial"
    );
}
