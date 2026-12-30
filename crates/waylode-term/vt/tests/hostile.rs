// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Output meant to break the terminal, or that no program meant at all. A panic here would stop every
//! pane of the app: one module serves them all, and it aborts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use waylode_term_core::grid::{RowBuf, TermGrid};
use waylode_term_vt::{Mods, MouseEvent, MouseKind, Terminal, Unit};

/// Counts what is allocated.
struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: passes every call on to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(now, Relaxed);
        // SAFETY: the caller keeps `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        // SAFETY: the caller keeps `dealloc`'s contract.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Tests share the counter, so they take turns.
static TURN: Mutex<()> = Mutex::new(());

/// Most bytes `run` held above what there was before it.
fn peak(run: impl FnOnce()) -> usize {
    let before = NOW.load(Relaxed);
    PEAK.store(before, Relaxed);
    run();
    PEAK.load(Relaxed) - before
}

/// mulberry32.
struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ self.0 >> 15).wrapping_mul(1 | self.0);
        t = t.wrapping_add((t ^ t >> 7).wrapping_mul(61 | t)) ^ t;
        t ^ t >> 14
    }

    fn below(&mut self, most: usize) -> usize {
        self.next() as usize % most
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }
}

const PIECES: [&str; 41] = [
    "\x1b]133;A\x07",
    "\x1b",
    "\x1b[",
    "\x1b]",
    "\x1bP",
    "\x1b_",
    "\x1b^",
    "\x1b\\",
    "\x07",
    "\x18",
    "\r\n",
    "\n",
    "\t",
    "\x08",
    ";",
    ":",
    "?",
    "0",
    "1",
    "2",
    "99999999999999999999",
    "4294967295",
    "2147483648",
    "m",
    "H",
    "J",
    "K",
    "L",
    "M",
    "P",
    "@",
    "r",
    "h",
    "l",
    "b",
    "\u{4e2d}",
    "\u{301}",
    "\u{1f468}\u{200d}",
    "text",
    "\u{9b}",
    "8;;http://x",
];

fn garbage(random: &mut Random, len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < len {
        match random.below(12) {
            0 => out.extend((0..random.below(9)).map(|_| random.0.rotate_left(7) as u8)),
            1 => out.push(random.next() as u8),
            2..=6 => {
                // A sequence that is mostly in order.
                out.extend(b"\x1b[");
                if random.below(5) == 0 {
                    out.push(*random.pick(b"?>!$ '\"="));
                }
                for _ in 0..random.below(4) {
                    let number =
                        *random.pick(&[0, 1, 2, 3, 7, 80, 1047, 1049, 2004, 65_535, u32::MAX]);
                    out.extend(format!("{number}").bytes());
                    out.push(*random.pick(b";;;:"));
                }
                out.push(0x40 + random.below(63) as u8);
            }
            _ => out.extend(random.pick(&PIECES).bytes()),
        }
    }
    out
}

/// Reads all there is, and checks that it fits together.
fn examine(term: &Terminal) {
    let (cols, rows) = (term.columns(), term.screen_rows());
    let cursor = term.cursor();
    assert!(
        cursor.col < cols && cursor.line < rows,
        "{cursor:?} in {cols}x{rows}"
    );
    assert_eq!(
        term.origin() as u64,
        term.evicted() + term.history_rows() as u64
    );
    let mut buf = RowBuf::default();
    let (mut text, mut cells) = (String::new(), Vec::new());
    for line in -(term.history_rows() as i32)..rows as i32 {
        term.read_row(line, &mut buf);
        assert_eq!(buf.cells.len(), cols);
        assert_ne!(term.row_stamp(line), 0);
        let index = (line + term.history_rows() as i32) as usize;
        text.clear();
        cells.clear();
        assert!(term.row_text(index, false, &mut text, &mut cells).is_some());
        assert!(cells.is_empty() || cells.len() == text.chars().count());
        term.link_spans(index, |from, to, _, _| assert!(from < to && to <= cols));
        term.matches_on(line, |from, to, _| assert!(from < to && to <= cols));
        if let Some((from, to)) = term.selected_cols(line) {
            assert!(from < to && to <= cols);
        }
    }
    assert!(
        term.row_text(term.history_rows() + rows, false, &mut text, &mut cells)
            .is_none()
    );
}

/// All that shows, for comparing two terminals.
fn shown(term: &Terminal) -> String {
    let mut out = format!("{:?} {:?}", term.cursor(), term.modes());
    let mut buf = RowBuf::default();
    for line in -(term.history_rows() as i32)..term.screen_rows() as i32 {
        term.read_row(line, &mut buf);
        for cell in &buf.cells {
            out += &format!("{:?}{:?}", buf.text(*cell), buf.style(*cell));
        }
    }
    out
}

#[test]
fn nothing_panics_and_the_state_fits_together() {
    let _turn = TURN.lock();
    let sides = [0, 1, 2, 3, 5, 17, 80, 300];
    for seed in 0..400 {
        let mut random = Random(seed);
        let (cols, rows) = (*random.pick(&sides), *random.pick(&sides));
        let mut term = Terminal::new(cols, rows, *random.pick(&[0, 0, 1, 7, 500]));
        for _ in 0..12 {
            let len = random.below(700);
            term.feed(&garbage(&mut random, len));
            let line = random.below(700) as i32 - 350;
            let (col, half) = (random.below(320), random.below(2) == 0);
            match random.below(14) {
                0..=2 => term.resize(*random.pick(&sides), *random.pick(&sides)),
                3 => term.set_history(*random.pick(&[0, 1, 7, 500])),
                4 => term.clear(),
                5 => term.reset(),
                6 => term.drain_events(|_| ()),
                7 => {
                    let unit = *random.pick(&[Unit::Cell, Unit::Word, Unit::Line, Unit::Block]);
                    term.select_begin(line, col, half, unit);
                }
                8 => term.select_extend(line, col, half),
                9 => term.select_rows(random.below(600), random.below(600)),
                10 => {
                    let query = *random.pick(&[
                        "",
                        "t",
                        "text",
                        "\u{4e2d}",
                        " ",
                        "\u{301}",
                        "a*",
                        "[unclosed",
                        "(?:t|e)+",
                    ]);
                    let regex = random.below(2) == 0;
                    let whole_word = random.below(2) == 0;
                    let found = term.find(query, half, line > 0, col > 160, regex, whole_word);
                    assert_eq!(found.index < 0, found.range.is_none());
                    if found.invalid {
                        assert_eq!((found.index, found.count, found.range), (-1, 0, None));
                    }
                }
                11 => {
                    let mut out = Vec::new();
                    let kind = *random.pick(&[
                        MouseKind::Down,
                        MouseKind::Up,
                        MouseKind::Move,
                        MouseKind::WheelUp,
                    ]);
                    let mods = Mods(random.below(16) as u8);
                    let button = random.next() as u8;
                    term.mouse(
                        MouseEvent {
                            kind,
                            button,
                            col,
                            row: usize::MAX,
                            x: 0,
                            y: 0,
                            mods,
                        },
                        &mut out,
                    );
                    term.mouse(
                        MouseEvent {
                            kind,
                            button,
                            col,
                            row: 0,
                            x: u32::MAX,
                            y: 0,
                            mods,
                        },
                        &mut out,
                    );
                    term.key(
                        random.pick(&PIECES),
                        random.pick(&PIECES),
                        mods,
                        half,
                        &mut out,
                    );
                }
                12 => {
                    let copy = term.serialize();
                    let mut other = Terminal::new(term.columns(), term.screen_rows(), 500);
                    other.feed(&copy);
                    examine(&other);
                }
                _ => drop(term.selection_text()),
            }
            examine(&term);
        }
    }
}

#[test]
fn a_cursor_outside_its_region_is_written_out() {
    let mut term = Terminal::new(6, 7, 0);
    term.feed(b"\x1b[?6h\x1b[3r");
    term.clear();
    assert_eq!(term.cursor().line, 0);
    let mut copy = Terminal::new(6, 7, 0);
    copy.feed(&term.serialize());
    assert_eq!(copy.cursor().line, 2);
}

#[test]
fn a_cell_a_wide_character_left_stays_empty() {
    let mut term = Terminal::new(3, 2, 0);
    term.feed("\x1b[4m [\u{1f469}\re\x1b[?45h".as_bytes());
    let mut copy = Terminal::new(3, 2, 0);
    copy.feed(&term.serialize());
    for term in [&mut term, &mut copy] {
        term.feed(b"\x08\x08");
        assert_eq!((term.cursor().line, term.cursor().col), (0, 1));
    }
}

#[test]
fn a_row_that_ends_in_half_a_character_still_wraps() {
    let mut term = Terminal::new(5, 2, 0);
    term.feed("\u{4e2d}039m\x1b[H\x1b[C\x1b[3@".as_bytes());
    let mut copy = Terminal::new(5, 2, 0);
    copy.feed(&term.serialize());
    for term in [&term, &copy] {
        assert_eq!(
            term.row_text(1, true, &mut String::new(), &mut Vec::new()),
            Some(true)
        );
    }
}

#[test]
fn where_the_output_is_cut_does_not_matter() {
    let _turn = TURN.lock();
    for seed in 0..300 {
        let mut random = Random(seed + 10_000);
        let bytes = garbage(&mut random, 400);
        let mut whole = Terminal::new(20, 5, 50);
        whole.feed(&bytes);
        let mut single = Terminal::new(20, 5, 50);
        bytes.iter().for_each(|byte| single.feed(&[*byte]));
        assert_eq!(shown(&whole), shown(&single), "seed {seed}");
        let cut = random.below(bytes.len());
        let mut two = Terminal::new(20, 5, 50);
        two.feed(&bytes[..cut]);
        two.feed(&bytes[cut..]);
        assert_eq!(shown(&whole), shown(&two), "seed {seed} cut at {cut}");
    }
}

#[test]
fn huge_sizes_are_brought_down() {
    let _turn = TURN.lock();
    let used = peak(|| {
        let mut term = Terminal::new(usize::MAX, usize::MAX, usize::MAX);
        assert_eq!((term.columns(), term.screen_rows()), (4096, 4096));
        term.feed(b"text\x1b[99999;99999Hx\r\n\x1b[2147483647b");
        term.resize(usize::MAX, 1);
        term.resize(1, 1);
        assert_eq!((term.columns(), term.screen_rows()), (2, 1));
        term.feed("\u{4e2d}\u{4e2d}\r\n".as_bytes());
        term.resize(300, 300);
        term.set_history(0);
        examine(&term);
    });
    println!("4096x4096: {} KiB", used >> 10);
    assert!(used < 16 << 20, "{used}");
}

/// Feeds 50 MB in pieces of 64 KiB, draining events as the app does; returns the peak.
fn flood(what: &str, history: usize, mut piece: impl FnMut(&mut Vec<u8>)) -> usize {
    let mut bytes = Vec::with_capacity(1 << 17);
    let used = peak(|| {
        let mut term = Terminal::new(120, 40, history);
        for _ in 0..800 {
            bytes.clear();
            while bytes.len() < 1 << 16 {
                piece(&mut bytes);
            }
            term.feed(&bytes);
            term.drain_events(|_| ());
        }
    });
    println!("{what}: {} KiB", used >> 10);
    used
}

/// `head` once, then the payload.
fn endless(head: &'static str) -> impl FnMut(&mut Vec<u8>) {
    let mut head = Some(head);
    move |out| {
        out.extend(head.take().unwrap_or_default().bytes());
        out.extend([b'A'; 4096]);
    }
}

#[test]
fn memory_stays_bounded() {
    let _turn = TURN.lock();
    assert!(flood("OSC 133 that never ends", 1000, endless("\x1b]133;")) < 2 << 20);
    assert!(flood("OSC 52 that never ends", 1000, endless("\x1b]52;c;")) < 6 << 20);
    assert!(
        flood("combining marks on one cell", 1000, |out| out
            .extend("\u{301}".bytes()))
            < 2 << 20
    );
    let mut at = 0;
    let marks = flood("combining marks on every cell", 1000, |out| {
        at += 1;
        out.extend(if at % 60 == 0 { "a" } else { "\u{301}" }.bytes());
    });
    assert!(marks < 24 << 20, "{marks}");
    let mut color = 0_u32;
    let rainbow = flood("a colour change in every cell", 5000, |out| {
        color = color.wrapping_mul(0x9e37_79b1).wrapping_add(0x1234_5677);
        let [r, g, b, a] = color.to_le_bytes();
        out.extend(format!("\x1b[38;2;{r};{g};{b};48;2;{g};{a};{r}mx").bytes());
    });
    assert!(rainbow < 24 << 20, "{rainbow}");
    let mut link = 0;
    let links = flood("a new link in every cell", 5000, |out| {
        link += 1;
        out.extend(format!("\x1b]8;id={link};http://example.org/{link}\x07x").bytes());
    });
    // 65,536 links are kept, with their names, and 5,000 rows that change links in every cell.
    assert!(links < 40 << 20, "{links}");
    assert!(flood("newlines", 100_000, |out| out.push(b'\n')) < 8 << 20);
}

#[test]
fn events_nobody_takes_are_bounded() {
    let _turn = TURN.lock();
    let mut clip = b"\x1b]52;c;".to_vec();
    clip.resize(1_000_000, b'A');
    clip.push(7);
    let used = peak(|| {
        let mut term = Terminal::new(80, 24, 100);
        for _ in 0..200 {
            term.feed(&clip);
            term.feed(b"\x1b[c\x1b]0;title\x07\x1b]133;A\x07\x07");
        }
    });
    println!("200 clipboards nobody takes: {} KiB", used >> 10);
    assert!(used < 40 << 20, "{used}");
}

#[test]
fn a_payload_over_the_limit_is_dropped_whole() {
    let _turn = TURN.lock();
    let events = |code: u32, len: usize| {
        let mut term = Terminal::new(80, 24, 0);
        term.feed(format!("\x1b]{code};{}\x07ok", "A".repeat(len)).as_bytes());
        let mut sizes = Vec::new();
        term.drain_events(|event| {
            if let waylode_term_vt::Event::Osc { payload, .. } = event {
                sizes.push(payload.len());
            }
        });
        let mut text = String::new();
        term.row_text(0, false, &mut text, &mut Vec::new());
        assert_eq!(text, "ok");
        sizes
    };
    assert_eq!(events(7701, 10), []);
    assert_eq!(events(7700, 60_000), [60_000]);
    assert_eq!(events(7700, 70_000), []);
    assert_eq!(events(52, 1_399_000), [1_399_000]);
    assert_eq!(events(52, 1_500_000), []);
}

/// One address in every other cell of a screen, which costs the program that address once.
fn one_link_in_every_other_cell(cols: usize, rows: usize, len: usize) -> Vec<u8> {
    let mut out = format!("\x1b]8;id=a;https://e.example/{}\x07", "a".repeat(len)).into_bytes();
    out.resize(out.len() + cols * rows, b'x');
    out.extend(b"\x1b]8;;\x07");
    for row in 1..=rows {
        for col in (2..=cols).step_by(2) {
            out.extend(format!("\x1b[{row};{col}Hy").bytes());
        }
    }
    out
}

#[test]
fn a_long_link_is_not_multiplied_by_the_cells_it_is_on() {
    let _turn = TURN.lock();
    for len in [1000, 8000, 60_000] {
        let mut term = Terminal::new(120, 40, 5000);
        term.feed(&one_link_in_every_other_cell(120, 40, len));
        let mut size = 0;
        let used = peak(|| size = term.serialize().len());
        println!(
            "an address of {len} bytes in 2400 places: {size} bytes, {} KiB held",
            used >> 10
        );
        assert!(size < 10 << 20, "{size}");
        assert!(used < 40 << 20, "{used}");
    }
}

#[test]
fn a_link_longer_than_any_address_is_plain_text() {
    let uri = |len: usize| {
        let mut term = Terminal::new(80, 24, 0);
        term.feed(format!("\x1b]8;;{}\x07ok\x1b]8;;\x07", "a".repeat(len)).as_bytes());
        let mut sizes = Vec::new();
        term.link_spans(0, |from, to, _, uri| sizes.push((from, to, uri.len())));
        sizes
    };
    assert_eq!(uri(8000), [(0, 2, 8000)]);
    assert_eq!(uri(9000), []);
}

#[test]
fn a_screen_kept_as_output_is_bounded_and_keeps_the_newest() {
    let _turn = TURN.lock();
    let mut term = Terminal::new(400, 50, 20_000);
    let mut color = 0_u32;
    for row in 0..12_000 {
        let mut out = format!("row {row} ").into_bytes();
        for _ in 0..380 {
            color = color.wrapping_mul(0x9e37_79b1).wrapping_add(0x1234_5677);
            let [r, g, b, _] = color.to_le_bytes();
            out.extend(format!("\x1b[38;2;{r};{g};{b}mx").bytes());
        }
        out.extend(b"\x1b[m\r\n");
        term.feed(&out);
    }
    let mut kept = Vec::new();
    let used = peak(|| kept = term.serialize());
    println!(
        "12,000 rows of colours: {} KiB, {} KiB held",
        kept.len() >> 10,
        used >> 10
    );
    assert!(kept.len() <= 32 << 20 && used <= 70 << 20);
    let mut again = Terminal::new(400, 50, 20_000);
    again.feed(&kept);
    let row = |term: &Terminal, back: usize| {
        let mut text = String::new();
        let index = term.history_rows() + 49 - back;
        term.row_text(index, false, &mut text, &mut Vec::new());
        text
    };
    assert!(again.history_rows() > 1000);
    for back in 0..again.history_rows() {
        assert_eq!(row(&again, back), row(&term, back), "{back} rows up");
    }
}

#[test]
fn output_that_asks_for_much_work_is_taken_in_steps() {
    let marked = format!("e{}\x1b[99999b", "\u{301}".repeat(48));
    for unit in [
        "x\x1b[99999b",
        "\u{6f22}\x1b[99999b",
        &marked,
        "\x1b#8",
        "\x1bc",
        "\x1b[41m\x1b[2J",
        "\x1b[41m\x1b[99T",
    ] {
        let bytes = unit.repeat(1 << 12);
        let (mut whole, mut steps) = (Terminal::new(300, 100, 100), Terminal::new(300, 100, 100));
        let (mut at, mut most, mut count) = (0, 0, 0);
        while at < bytes.len() {
            steps.rest();
            let used = steps.feed_to_update(&bytes.as_bytes()[at..]);
            (at, most, count) = (at + used, most.max(used), count + 1);
        }
        assert!(
            most <= 160 * unit.len(),
            "{unit:?}: {most} bytes in one step of {count}"
        );
        whole.feed(bytes.as_bytes());
        assert!(whole.serialize() == steps.serialize(), "{unit:?}");
    }
    // Ordinary output is not cut.
    let mut term = Terminal::new(300, 100, 100);
    let text = "\x1b[2J\x1b[H\x1b[1mhello\x1b[m \u{6f22}\r\n".repeat(20);
    assert_eq!(term.feed_to_update(text.as_bytes()), text.len());
}

#[test]
fn repeating_a_character_counts_its_marks() {
    let mut term = Terminal::new(20, 5, 1000);
    term.feed(format!("e{}\x1b[99999b", "\u{301}".repeat(40)).as_bytes());
    assert!(term.history_rows() < 5, "{}", term.history_rows());
}
