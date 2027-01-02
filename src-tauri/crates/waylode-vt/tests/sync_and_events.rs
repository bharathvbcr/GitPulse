// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Synchronized-update handling (a flag, expired only through stop_sync), the
//! byte counters, and the listener's drop-replies rule.

mod common;

use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::term::Config;
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::{Processor, Timeout};
use common::{screen, Size};
use waylode_vt::{Listener, Switches, VtCore};

const BSU: &str = "\x1b[?2026h";
const ESU: &str = "\x1b[?2026l";

fn fresh() -> VtCore {
    VtCore::new(3, 20, 100)
}

#[test]
fn bytes_inside_an_open_update_are_held_until_esu() {
    let mut c = fresh();
    c.feed(b"A");
    let open = [BSU, "BCD"].concat();
    c.feed(open.as_bytes());
    assert_eq!(c.fed(), 1 + open.len() as u64);
    assert_eq!(
        c.applied(),
        1 + BSU.len() as u64,
        "the BSU is consumed (applied); only BCD is held"
    );
    assert_eq!(screen(c.term())[0], "A");
    assert!(c.sync_deadline().is_some());
    c.feed(ESU.as_bytes());
    assert_eq!(screen(c.term())[0], "ABCD");
    assert_eq!(c.applied(), c.fed());
    assert!(c.sync_deadline().is_none());
}

#[test]
fn stop_sync_applies_the_held_bytes_and_later_bytes_follow_them() {
    let mut c = fresh();
    c.feed([BSU, "xyz"].concat().as_bytes());
    assert_eq!(screen(c.term())[0], "");
    c.stop_sync();
    assert_eq!(screen(c.term())[0], "xyz");
    assert_eq!(c.applied(), c.fed());
    assert!(c.sync_deadline().is_none());
    c.feed(b"w");
    assert_eq!(screen(c.term())[0], "xyzw");
    c.stop_sync(); // nothing open: a no-op
    assert_eq!(screen(c.term())[0], "xyzw");
}

#[test]
fn an_expired_deadline_applies_buffered_bytes_before_new_ones() {
    let mut c = fresh();
    c.feed([BSU, "AAA"].concat().as_bytes());
    let deadline = c.sync_deadline().expect("update open");
    assert!(
        !c.expire_sync(deadline - Duration::from_millis(1)),
        "not yet due"
    );
    assert_eq!(screen(c.term())[0], "");
    assert!(c.expire_sync(deadline), "due at the deadline");
    c.feed(b"B");
    assert_eq!(
        screen(c.term())[0],
        "AAAB",
        "buffered bytes first, then the new one"
    );
    assert_eq!(c.applied(), c.fed());
    assert!(
        !c.expire_sync(Instant::now() + Duration::from_secs(60)),
        "nothing open"
    );
}

/// A Timeout that answers from a clock, as a naive implementation would.
#[derive(Default)]
struct ClockSync {
    deadline: Option<Instant>,
}

impl Timeout for ClockSync {
    fn set_timeout(&mut self, _: Duration) {
        self.deadline = Some(Instant::now() + Duration::from_millis(1));
    }

    fn clear_timeout(&mut self) {
        self.deadline = None;
    }

    fn pending_timeout(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() < d)
    }
}

/// Upstream characterization, not a test of this crate: it exercises only vte and a
/// test-local clock-based `Timeout`, to document why expiry must go through `stop_sync`
/// and never through `pending_timeout` (a lapsed clock makes the parser take new bytes
/// ahead of the bytes it is still holding).
#[test]
fn upstream_characterization_a_clock_based_timeout_reorders_bytes() {
    let mut term: Term<Listener> = Term::new(
        Config::default(),
        &Size { rows: 3, cols: 20 },
        Listener::default(),
    );
    let mut p: Processor<ClockSync> = Processor::new();
    p.advance(&mut term, [BSU, "AAA"].concat().as_bytes());
    std::thread::sleep(Duration::from_millis(20));
    p.advance(&mut term, b"B");
    assert_eq!(
        screen(&term)[0],
        "B",
        "B is applied while AAA is still held"
    );
    assert_eq!(p.sync_bytes_count(), 3);
}

#[test]
fn the_flag_does_not_expire_on_its_own() {
    let mut c = fresh();
    c.feed([BSU, "AAA"].concat().as_bytes());
    std::thread::sleep(Duration::from_millis(200));
    c.feed(b"B");
    assert_eq!(
        screen(c.term())[0],
        "",
        "B joins the held bytes; nothing is applied out of order"
    );
    c.stop_sync();
    assert_eq!(screen(c.term())[0], "AAAB");
}

#[test]
fn oversized_update_is_flushed_by_vte_and_counters_stay_consistent() {
    let mut c = VtCore::new(3, 20, 10);
    c.feed(BSU.as_bytes());
    let big = vec![b'x'; 2 * 1024 * 1024 + 10];
    c.feed(&big);
    assert!(c.applied() <= c.fed());
    assert_eq!(c.fed(), (BSU.len() + big.len()) as u64);
    assert!(
        c.sync_deadline().is_none(),
        "vte closed the update at its 2 MiB cap"
    );
    assert_eq!(c.applied(), c.fed());
}

#[test]
fn title_is_recorded_and_replies_are_dropped() {
    let mut c = fresh();
    c.feed(b"\x1b]0;build\x07");
    assert_eq!(c.title().as_deref(), Some("build"));
    assert_eq!(c.dropped_requests(), 0);
    // DA, DSR, CPR, colour query, text-area size in chars and pixels.
    c.feed(b"\x1b[c\x1b[5n\x1b[6n\x1b]11;?\x07\x1b[18t\x1b[14t");
    assert!(c.dropped_requests() >= 4, "got {}", c.dropped_requests());
    assert_eq!(c.title().as_deref(), Some("build"));
}

#[test]
fn title_reset_event_clears_the_title() {
    let mut c = fresh();
    c.feed(b"\x1b]2;x\x07");
    assert_eq!(c.title().as_deref(), Some("x"));
    let l = Listener::default();
    l.send_event(Event::Title("t".into()));
    assert_eq!(l.title().as_deref(), Some("t"));
    l.send_event(Event::ResetTitle);
    assert_eq!(l.title(), None);
    l.send_event(Event::PtyWrite("x".into()));
    assert_eq!(l.dropped_requests(), 1);
}

#[test]
fn counters_without_any_sync() {
    let mut c = fresh();
    c.feed(b"hello");
    c.feed(b"");
    assert_eq!((c.fed(), c.applied()), (5, 5));
    assert_eq!(c.switches(), Switches::default());
}

#[test]
fn a_bsu_after_an_esu_in_the_same_chunk_stays_held_and_applied_sits_before_it() {
    let mut c = fresh();
    // The first BSU is consumed; XY, the ESU and Z are one update; the second BSU opens another.
    let chunk = [BSU, "XY", ESU, "Z", BSU, "W"].concat();
    c.feed(chunk.as_bytes());
    assert_eq!(
        screen(c.term())[0],
        "XYZ",
        "the closed update is applied, W is held"
    );
    let held = (BSU.len() + "W".len()) as u64;
    assert_eq!(c.fed() - c.applied(), held, "the new BSU is held with W");
    assert_eq!(c.applied(), c.fed() - held);
    assert!(c.sync_deadline().is_some(), "a new update is open");
    c.feed(ESU.as_bytes());
    assert_eq!(screen(c.term())[0], "XYZW");
    assert_eq!(c.applied(), c.fed());
}

#[test]
fn osc52_clipboard_store_is_captured_with_bounded_queue_and_load_stays_dropped() {
    use alacritty_terminal::term::ClipboardType;
    use std::sync::Arc;
    use waylode_vt::{MAX_CLIPBOARD_PAYLOAD_BYTES, MAX_CLIPBOARD_QUEUE_LEN};

    let mut c = fresh();
    // OSC 52 write ("hello" = aGVsbG8=, "world" = d29ybGQ=).
    c.feed(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;c;d29ybGQ=\x1b\\");
    assert_eq!(
        c.drain_clipboard_writes(),
        vec!["hello".to_owned(), "world".to_owned()]
    );
    // Draining again returns empty.
    assert!(c.drain_clipboard_writes().is_empty());

    // Queue is bounded: pushing more than MAX_CLIPBOARD_QUEUE_LEN evicts the oldest entries.
    let l = Listener::default();
    let total = MAX_CLIPBOARD_QUEUE_LEN + 5;
    for i in 0..total {
        l.send_event(Event::ClipboardStore(
            ClipboardType::Clipboard,
            format!("item-{i}"),
        ));
    }
    let drained = l.drain_clipboard_writes();
    assert_eq!(drained.len(), MAX_CLIPBOARD_QUEUE_LEN);
    assert_eq!(drained.first().map(String::as_str), Some("item-5"));
    assert_eq!(
        drained.last().map(String::as_str),
        Some(format!("item-{}", total - 1).as_str())
    );

    // Empty, NUL-containing, and oversized payloads are rejected.
    l.send_event(Event::ClipboardStore(
        ClipboardType::Clipboard,
        String::new(),
    ));
    l.send_event(Event::ClipboardStore(
        ClipboardType::Clipboard,
        "bad\0payload".to_owned(),
    ));
    l.send_event(Event::ClipboardStore(
        ClipboardType::Clipboard,
        "x".repeat(MAX_CLIPBOARD_PAYLOAD_BYTES + 1),
    ));
    assert!(l.drain_clipboard_writes().is_empty());

    // ClipboardLoad remains dropped and increments dropped_requests.
    let dropped_before = l.dropped_requests();
    l.send_event(Event::ClipboardLoad(
        ClipboardType::Clipboard,
        Arc::new(|s| s.to_owned()),
    ));
    assert_eq!(l.dropped_requests(), dropped_before + 1);
    assert!(l.drain_clipboard_writes().is_empty());
}
