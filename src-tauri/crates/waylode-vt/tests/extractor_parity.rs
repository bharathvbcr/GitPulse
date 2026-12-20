// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The logical-line extractor against the app's current one (vt100 0.18.1,
//! `extract_parser_logical_lines`, orchestrate.rs:3465-3504), with every difference classed.
//!
//! * hand cases: the streams the app's own tests push through the extractor, at the sizes
//!   those tests use (orchestrate.rs:6872-6919, 8306, 8706-8760, 8806-8860, 8876, and the
//!   command-block fragments of `render_fragment`, :691-706);
//! * pinned differences: one minimal stream per cause, with both outputs written out;
//! * synthetic streams from construct alphabets, every difference attributed or the test fails;
//! * resize and synchronized-update behaviour;
//! * the private corpus (ignored; `WAYLODE_VT_CORPUS=<dir> cargo test --release --test
//!   extractor_parity -- --ignored --nocapture`), counts only.

mod common;

use std::collections::{BTreeMap, HashMap};

use common::oracle::{MAX_READ_LINES, PARSER_SCROLLBACK_ROWS};
use common::parity::{
    classify, run_oracle, run_oracle_steps, run_ours, run_ours_core, run_ours_steps, run_ours_with,
    Class, Step,
};
use common::Rng;
use waylode_vt::Switches;

/// What the callers do with the extractor's output before using it
/// (orchestrate.rs:3547-3553, 703-705): drop trailing blank lines.
fn compact(mut lines: Vec<String>) -> Vec<String> {
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn feed_in_odd_chunks(rows: usize, cols: usize, bytes: &[u8]) -> (Vec<String>, Vec<String>) {
    // The app's screen worker feeds <= 16 KiB batches split anywhere (orchestrate.rs:8818-8825).
    let mut p = common::oracle::parser(rows, cols, PARSER_SCROLLBACK_ROWS);
    let mut c = waylode_vt::VtCore::new(rows, cols, PARSER_SCROLLBACK_ROWS);
    let (mut at, mut size) = (0usize, 1usize);
    while at < bytes.len() {
        let end = (at + size).min(bytes.len());
        p.process(&bytes[at..end]);
        c.feed(&bytes[at..end]);
        at = end;
        size = size % 4_099 + 7;
    }
    c.stop_sync();
    (
        common::oracle::extract_parser_logical_lines(&p),
        c.logical_lines(),
    )
}

#[test]
fn scrollback_read_of_120_rows_in_a_28x120_viewport() {
    // orchestrate.rs:6872-6919: 120 rows, all of them returned, earliest first.
    let stream: String = (1..=120)
        .map(|i| format!("SCROLL_ROW_{i:03}\r\n"))
        .collect();
    let (a, b) = feed_in_odd_chunks(28, 120, stream.as_bytes());
    assert_eq!(a, b);
    let lines = compact(b);
    assert_eq!(lines.len(), 120);
    assert_eq!(lines[0], "SCROLL_ROW_001");
    assert_eq!(lines[119], "SCROLL_ROW_120");
}

#[test]
fn flood_of_40000_rows_is_capped_by_scrollback_and_the_reader_cap() {
    // orchestrate.rs:8806-8860: 40_000 rows, then the reader asks for MAX_READ_LINES.
    let rows = 40_000usize;
    let stream: String = (1..=rows).map(|n| format!("ROW{n:07}\r\n")).collect();
    let (a, b) = feed_in_odd_chunks(28, 120, stream.as_bytes());
    assert_eq!(a, b);
    assert_eq!(
        b.len(),
        PARSER_SCROLLBACK_ROWS + 28,
        "history is capped at the scrollback the core was given, plus the viewport"
    );
    let lines = compact(b);
    let tail = &lines[lines.len() - MAX_READ_LINES..];
    let seen: Vec<usize> = tail
        .iter()
        .map(|l| l.strip_prefix("ROW").unwrap().parse().unwrap())
        .collect();
    assert_eq!(*seen.last().unwrap(), rows);
    assert!(seen.windows(2).all(|w| w[1] == w[0] + 1));
}

#[test]
fn flood_with_a_tail_marker_wraps_64k_lines_and_keeps_the_marker() {
    // orchestrate.rs:8730-8760: 64 KiB of 'f' ending in a marker, repeated.
    let mut flood = vec![b'f'; 64 * 1024];
    let last = flood.len() - 16;
    flood[last..].copy_from_slice(b"\r\nTAIL_MARKER\r\n!");
    let stream: Vec<u8> = flood.repeat(4);
    let (a, b) = feed_in_odd_chunks(28, 120, &stream);
    assert_eq!(a, b);
    assert!(compact(b).iter().any(|l| l == "TAIL_MARKER"));
}

#[test]
fn command_block_stream_and_fragments() {
    // orchestrate.rs:8296-8304 (OSC 133 around plain lines, a secret-shaped token).
    let stream = concat!(
        "\x1b]133;B\x07old cmd\r\n\x1b]133;C\x07FIRST_BLOCK_LINE\r\n\x1b]133;D;0\x07",
        "\x1b]133;B\x07cargo test\r\n\x1b]133;C\x07",
        "LINE_01 alpha\r\n",
        "LINE_02 match me\r\n",
        "LINE_03 secret sk-ant-api03-1234567890abcdefghijklmnopqrstuvwxyz\r\n",
        "LINE_04 match two\r\n",
        "LINE_05 match three\r\n",
        "\x1b]133;D;0\x07",
    );
    let (a, b) = feed_in_odd_chunks(28, 120, stream.as_bytes());
    assert_eq!(a, b);
    assert_eq!(compact(b).len(), 8);
    // render_fragment: rows.max(4)/cols.max(20) parsers over a block's raw bytes (:691-706),
    // 8 rows for the command, 24 for the output, at the 100-column default (:77).
    for (rows, cols, raw) in [
        (8usize, 100usize, &b"cargo test\r\n"[..]),
        (24, 100, &b"LINE_01 alpha\r\nLINE_02 match me\r\n"[..]),
        (
            24,
            20,
            &b"a very long output line that wraps at twenty columns\r\n"[..],
        ),
    ] {
        let (a, b) = feed_in_odd_chunks(rows, cols, raw);
        assert_eq!(a, b, "{rows}x{cols}");
    }
    let (a, b) = feed_in_odd_chunks(28, 120, b"USER_SHELL_OUTPUT_55\r\n");
    assert_eq!(a, b);
}

/// One minimal stream per cause. Equal cases pin agreement; the others pin the class and both
/// outputs (trailing blank lines dropped), so a change in either engine moves a value.
struct Pinned {
    name: &'static str,
    rows: usize,
    cols: usize,
    bytes: Vec<u8>,
    class: Class,
    /// (vt100, ours) when they differ.
    outputs: Option<(Vec<String>, Vec<String>)>,
}

fn pinned() -> Vec<Pinned> {
    let fill19 = "x".repeat(19);
    let eq = |name, rows, cols, bytes: &[u8]| Pinned {
        name,
        rows,
        cols,
        bytes: bytes.to_vec(),
        class: Class::Equal,
        outputs: None,
    };
    let diff = |name, rows, cols, bytes: &[u8], class: Class, vt: &[&str], ours: &[&str]| Pinned {
        name,
        rows,
        cols,
        bytes: bytes.to_vec(),
        class,
        outputs: Some((strs(vt), strs(ours))),
    };
    let c = |g: &[&'static str]| Class::Constructs(g.to_vec());
    vec![
        eq("plain", 6, 20, b"hello\r\nworld\r\n"),
        eq("wrap60", 6, 20, "a".repeat(60).as_bytes()),
        eq("space-at-a-wrap-boundary", 6, 10, b"aaaaaaaaa bbb"),
        eq(
            "wrapped-words-keep-the-spaces-at-the-boundaries",
            6,
            10,
            b"aaaa bbbb cccc dddd eeee ffff",
        ),
        eq("wide-mid", 6, 20, "ab\u{4e16}cd".as_bytes()),
        eq("combining", 6, 20, "e\u{301}x".as_bytes()),
        eq("tab-mid", 6, 20, b"a\tb\r\n"),
        eq(
            "colon-sgr-has-no-text-effect",
            6,
            20,
            b"\x1b[38:2::1:2:3mhi\x1b[0m",
        ),
        eq("sgr21-has-no-text-effect", 6, 20, b"\x1b[21mhi\x1b[0m"),
        eq("alt-1049", 6, 20, b"main\x1b[?1049halt\x1b[?1049lback"),
        eq("ri", 6, 20, b"x\x1bMabc"),
        eq(
            "emoji-fe0f-at-margin-free-width",
            6,
            10,
            "\u{2764}\u{fe0f}abcdefghij".as_bytes(),
        ),
        eq(
            "ed1-on-row-1-clears-row-0",
            6,
            10,
            b"aaaaaaaaaabbb\x1b[2;2H\x1b[1J",
        ),
        eq("ed2-in-place", 6, 20, b"a\r\nb\x1b[2J\x1b[Hc"),
        eq("ed3", 6, 20, b"a\r\nb\x1b[3J"),
        eq(
            "el1-on-a-wrapped-row",
            6,
            10,
            b"aaaaaaaaaabbb\x1b[1;5H\x1b[1K",
        ),
        eq(
            "scrollback",
            4,
            10,
            (1..=30)
                .map(|i| format!("line{i}\r\n"))
                .collect::<String>()
                .as_bytes(),
        ),
        eq("sync-closed", 6, 10, b"\x1b[?2026hab\x1b[?2026lcd"),
        diff(
            "written-trailing-space",
            6,
            20,
            b"user% ",
            Class::TrailingSpace,
            &["user% "],
            &["user%"],
        ),
        diff(
            "wide-glyph-wraps-at-the-margin",
            6,
            20,
            format!("{fill19}\u{4e16}z").as_bytes(),
            Class::WideWrapFlag,
            &["xxxxxxxxxxxxxxxxxxx", "\u{4e16}z"],
            &["xxxxxxxxxxxxxxxxxxx\u{4e16}z"],
        ),
        diff(
            "emoji-modifier-wraps-alone-in-vt100",
            8,
            20,
            "hello world\u{1f600}\u{2764}\u{fe0f}\u{1f600}\u{1f44d}\u{1f3fd}".as_bytes(),
            Class::Margin,
            &[
                "hello world\u{1f600}\u{2764}\u{fe0f}\u{1f600}\u{1f44d}",
                "\u{1f3fd}",
            ],
            &["hello world\u{1f600}\u{2764}\u{fe0f}\u{1f600}\u{1f44d}\u{1f3fd}"],
        ),
        diff(
            "decawm-off-overwrites-the-last-column",
            6,
            10,
            b"\x1b[?7laaaaaaaaaaaaaaa",
            c(&["decawm"]),
            &["aaaaaaaaaaaaaaa"],
            &["aaaaaaaaaa"],
        ),
        diff(
            "line-drawing-charset",
            6,
            10,
            b"\x1b(0lqk\x1b(Bab",
            c(&["charset"]),
            &["lqkab"],
            &["\u{250c}\u{2500}\u{2510}ab"],
        ),
        diff(
            "alt-screen-47",
            6,
            20,
            b"main\x1b[?47halt\x1b[?47lback",
            c(&["alt-screen"]),
            &["mainback"],
            &["mainaltback"],
        ),
        diff(
            "decstbm-homes-to-region-top-in-vt100",
            6,
            20,
            b"\x1b[2;4rabc",
            c(&["scroll-region/index"]),
            &["", "abc"],
            &["abc"],
        ),
        diff(
            "ind-is-not-handled-by-vt100",
            6,
            20,
            b"\x1bDabc",
            c(&["scroll-region/index"]),
            &["abc"],
            &["", "abc"],
        ),
        diff(
            "tab-at-a-pending-wrap",
            6,
            10,
            b"aaaaaaaaaa\tb",
            Class::Margin,
            &["aaaaaaaaab"],
            &["aaaaaaaaaab"],
        ),
        diff(
            "lf-ends-the-pending-wrap-as-xterm-does",
            6,
            10,
            b"aaaaaaaaaa\nb",
            Class::Margin,
            &["aaaaaaaaaa", "", "b"],
            &["aaaaaaaaaa", "         b"],
        ),
        diff(
            "erase-inside-a-wide-glyph-leaves-half-of-it-in-the-engine",
            4,
            8,
            "\u{4e16}\x1b[D\x1b[2P".as_bytes(),
            Class::WideGlyphHalf,
            &[],
            &["\u{4e16}"],
        ),
        diff(
            "dch-at-a-pending-wrap-deletes-the-last-cell",
            6,
            10,
            b"aaaaaaaaaa\x1b[2P",
            Class::Margin,
            &["aaaaaaaaaa"],
            &["aaaaaaaaa"],
        ),
    ]
}

#[test]
fn every_pinned_case_has_its_class_and_outputs() {
    for case in pinned() {
        let got = classify(case.rows, case.cols, &case.bytes);
        assert_eq!(got, case.class, "{}", case.name);
        let a = compact(run_oracle(case.rows, case.cols, &case.bytes));
        let b = compact(run_ours(case.rows, case.cols, &case.bytes));
        match &case.outputs {
            None => assert_eq!(a, b, "{}", case.name),
            Some((vt, ours)) => {
                assert_eq!(&a, vt, "{}: vt100 output", case.name);
                assert_eq!(&b, ours, "{}: engine output", case.name);
            }
        }
    }
}

#[test]
fn resize_truncates_in_vt100_and_reflows_in_the_engine() {
    let steps = [
        Step::Bytes(b"aaaaaaaaaabbbbbbbbbb\r\nshort\r\n"),
        Step::Resize(6, 10),
    ];
    let a = compact(run_oracle_steps(6, 20, &steps));
    let b = compact(run_ours_steps(6, 20, &steps, true));
    assert_eq!(
        a,
        strs(&["aaaaaaaaaa", "short"]),
        "vt100 drops the cut-off columns"
    );
    assert_eq!(
        b,
        strs(&["aaaaaaaaaabbbbbbbbbb", "short"]),
        "the engine reflows"
    );

    let steps = [
        Step::Bytes(b"aaaaaaaaaabbbbbbbbbbcccc\r\nx"),
        Step::Resize(6, 40),
    ];
    assert_eq!(
        compact(run_oracle_steps(6, 20, &steps)),
        strs(&["aaaaaaaaaabbbbbbbbbb", "cccc", "x"]),
        "vt100 does not rejoin on growth"
    );
    assert_eq!(
        compact(run_ours_steps(6, 20, &steps, true)),
        strs(&["aaaaaaaaaabbbbbbbbbbcccc", "x"])
    );

    // Fewer rows only: no difference.
    let steps = [
        Step::Bytes(b"1\r\n2\r\n3\r\n4\r\n5\r\n"),
        Step::Resize(3, 20),
    ];
    assert_eq!(
        run_oracle_steps(6, 20, &steps),
        run_ours_steps(6, 20, &steps, true)
    );
}

/// vt100 has no synchronized updates: it shows bytes at once. The engine holds the bytes of an
/// open DEC 2026 block, so a read in that window is behind until the block closes or the owner
/// calls `stop_sync` at the deadline. M2 must make its Wait/Read path expire the deadline
/// before extracting (DESIGN finding).
#[test]
fn bytes_in_an_open_synchronized_update_are_not_visible_until_stop_sync() {
    let steps = [Step::Bytes(b"before\r\n"), Step::Bytes(b"\x1b[?2026hHELD")];
    let a = compact(run_oracle_steps(6, 20, &steps));
    let open = compact(run_ours_steps(6, 20, &steps, false));
    let closed = compact(run_ours_steps(6, 20, &steps, true));
    assert_eq!(a, strs(&["before", "HELD"]));
    assert_eq!(open, strs(&["before"]));
    assert_eq!(closed, a);
}

#[test]
fn bare_lf_blocks_of_64k_wrap_across_a_28x120_viewport() {
    // orchestrate.rs:8876-8895 (the straddling-gap test): 64 KiB of 'o' and a bare LF, 48 times,
    // at 120 columns, so the cursor sits on the margin on some blocks.
    let mut flood = vec![b'o'; 64 * 1024];
    flood.extend_from_slice(b"\n");
    let stream = flood.repeat(48);
    let class = classify(28, 120, &stream);
    // vt100 and the wrapper still part ways at the margin on a bare LF (see the pinned lf case).
    assert_eq!(class, Class::Margin);
}

const BASE: &[&str] = &[
    "abc ",
    "hello world",
    "xxxxxxxxxxxxxxxxxxxxxxxxx",
    "\r\n",
    "\r",
    "\n",
    "\t",
    " ",
    "  ",
];
const ALPHABETS: &[(&str, &[&str])] = &[
    ("base", BASE),
    (
        "wide",
        &[
            "\u{4e16}",
            "\u{ff7a}",
            "e\u{301}",
            "\u{1f600}",
            "\u{1f44d}\u{1f3fd}",
            "\u{2764}\u{fe0f}",
            "\u{200b}",
            "ab\u{4e16}cd",
        ],
    ),
    (
        "erase-and-cursor",
        &[
            "\x1b[K",
            "\x1b[1K",
            "\x1b[2K",
            "\x1b[J",
            "\x1b[1J",
            "\x1b[3X",
            "\x1b[2P",
            "\x1b[2@",
            "\x1b[3C",
            "\x1b[2D",
            "\x1b[1;5H",
            "\x1b[2;1H",
            "\x1b[A",
            "\x1b[B",
            "\x08",
        ],
    ),
    ("decawm", &["\x1b[?7l", "\x1b[?7h"]),
    (
        "charset",
        &["\x1b(0", "\x1b(B", "\x0e", "\x0f", "\x1b)0", "lqqk", "x"],
    ),
    (
        "sgr",
        &[
            "\x1b[1m",
            "\x1b[0m",
            "\x1b[38:2::1:2:3m",
            "\x1b[4:3m",
            "\x1b[21m",
            "\x1b[48;5;9m",
            "\x1b[38:5:196m",
        ],
    ),
    ("ed2-ed3-ris", &["\x1b[2J", "\x1b[H", "\x1b[3J", "\x1bc"]),
    (
        "alt-screen",
        &["\x1b[?1049h", "\x1b[?1049l", "\x1b[?47h", "\x1b[?47l"],
    ),
    (
        "scroll-region",
        &[
            "\x1b[2;4r",
            "\x1b[r",
            "\x1bM",
            "\x1bD",
            "\x1b[2S",
            "\x1b[2T",
            "\x1b[1;1H",
            "\x1b[L",
            "\x1b[M",
        ],
    ),
    ("sync", &["\x1b[?2026h", "\x1b[?2026l"]),
    (
        "wide-and-erase",
        &[
            "\u{4e16}",
            "\u{ff7a}",
            "\u{1f600}",
            "\x1b[X",
            "\x1b[2X",
            "\x1b[1;1H",
            "\x1b[1;2H",
            "\x1b[1;3H",
            "\x1b[K",
            "\x1b[P",
            "\x1b[2P",
            "\x1b[@",
            "\x08",
            "\x1b[D",
            "\x1b[2C",
        ],
    ),
];

fn stream(rng: &mut Rng, alphabet: &[&str], tokens: usize) -> String {
    (0..tokens)
        .map(|_| {
            let pool = if rng.below(10) < 6 { BASE } else { alphabet };
            pool[rng.below(pool.len())]
        })
        .collect()
}

/// Every difference over 10 alphabets x 150 seeds x four geometries is attributed to a cause
/// by removing constructs or widening the terminal; none may be left unexplained.
#[test]
fn synthetic_streams_have_no_unexplained_difference() {
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    let mut unexplained = Vec::new();
    for (name, alphabet) in ALPHABETS {
        for seed in 1..=150u64 {
            let mut rng = Rng(seed * 7919 + 13);
            let (rows, cols) = [(6usize, 12usize), (8, 20), (28, 120), (4, 8)][rng.below(4)];
            let tokens = 40 + rng.below(80);
            let s = stream(&mut rng, alphabet, tokens);
            // (a) The extractor against an independent reader of the same grid, exactly, so a
            // bucket such as Margin can never hide an extractor mistake.
            let core = run_ours_core(rows, cols, s.as_bytes());
            assert_eq!(
                core.logical_lines(),
                common::independent_lines(core.term()),
                "[{name}] {rows}x{cols} {s:?}"
            );
            let class = classify(rows, cols, s.as_bytes());
            *tally.entry(format!("{class:?}")).or_default() += 1;
            if class == Class::Unexplained {
                unexplained.push(format!("[{name}] {rows}x{cols} {s:?}"));
            }
        }
    }
    for (class, n) in &tally {
        eprintln!("{n:5}  {class}");
    }
    assert!(
        unexplained.is_empty(),
        "unexplained differences ({}): {:#?}",
        unexplained.len(),
        &unexplained[..unexplained.len().min(5)]
    );
    // (c) The whole tally is pinned: the seeds are fixed, so any engine, wrapper or extractor
    // change that moves a stream between classes shows here and has to be read.
    let got: Vec<(String, usize)> = tally.into_iter().collect();
    let want: Vec<(String, usize)> = EXPECTED_TALLY
        .iter()
        .map(|(k, n)| (k.to_string(), *n))
        .collect();
    assert_eq!(got, want, "class tally moved");
}

/// 11 alphabets x 150 seeds = 1,650 streams. Margin is a location bucket: every Margin stream
/// has a physical row that differs from vt100 (`physical_witness`), and the pinned cases above
/// name its mechanisms.
const EXPECTED_TALLY: &[(&str, usize)] = &[
    ("Constructs([\"alt-screen\"])", 112),
    ("Constructs([\"charset\"])", 121),
    ("Constructs([\"decawm\"])", 89),
    ("Constructs([\"emoji-width\", \"zero-width\"])", 7),
    ("Constructs([\"emoji-width\"])", 42),
    ("Constructs([\"il/dl/su/sd\"])", 14),
    ("Constructs([\"scroll-region/index\", \"il/dl/su/sd\"])", 73),
    ("Constructs([\"scroll-region/index\"])", 37),
    ("Constructs([\"zero-width\"])", 1),
    ("Equal", 137),
    ("Margin", 186),
    ("MarginAndConstructs([\"alt-screen\"])", 23),
    ("MarginAndConstructs([\"charset\"])", 29),
    ("MarginAndConstructs([\"emoji-width\", \"zero-width\"])", 66),
    ("MarginAndConstructs([\"emoji-width\"])", 3),
    (
        "MarginAndConstructs([\"scroll-region/index\", \"il/dl/su/sd\"])",
        16,
    ),
    ("TrailingSpace", 679),
    ("WideGlyphHalf", 6),
    ("WideWrapFlag", 9),
];

/// `tests/common/oracle.rs` is a copy of the app's `extract_parser_logical_lines`; if the app's
/// function changes, the parity numbers describe a function nobody runs. Read both sources now
/// and compare their bodies with whitespace normalised. A missing file or function fails the
/// test: there is no skip.
#[test]
fn the_oracle_is_the_apps_extractor() {
    fn body(path: &str) -> String {
        let src = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("cannot read {path}: {e} (the oracle pin does not skip)"));
        let start = src
            .find("fn extract_parser_logical_lines(parser: &vt100::Parser) -> Vec<String> {")
            .unwrap_or_else(|| panic!("{path}: extract_parser_logical_lines not found"));
        let rest = &src[start..];
        let end = rest
            .find("\n}\n")
            .unwrap_or_else(|| panic!("{path}: end of extract_parser_logical_lines not found"));
        rest[..end + 2]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }
    let manifest = env!("CARGO_MANIFEST_DIR");
    let app = body(&format!("{manifest}/../../src/terminal/orchestrate.rs"));
    let oracle = body(&format!("{manifest}/tests/common/oracle.rs"));
    assert!(
        app.len() > 400,
        "the extracted body is implausibly short: {app}"
    );
    assert_eq!(
        oracle, app,
        "tests/common/oracle.rs drifted from orchestrate.rs"
    );
}

/// The wrapper's corrections only ever bring the engine toward vt100, never away: with a
/// correction off, no stream that differs from vt100 starts to agree. The counts show what each
/// correction is worth: ED 2 in place and the write-path wrap flag turn streams from
/// differing (raw engine) into agreeing (wrapper); SGR 21 has no text effect.
#[test]
fn wrapper_corrections_never_cause_a_difference_with_vt100() {
    let off: [(&str, Switches); 7] = [
        ("all corrections off", Switches::none()),
        (
            "keep_wrap_flag off",
            Switches {
                keep_wrap_flag: false,
                ..Switches::default()
            },
        ),
        (
            "ed2_in_place off",
            Switches {
                ed2_in_place: false,
                ..Switches::default()
            },
        ),
        (
            "sgr21 off",
            Switches {
                sgr21_double_underline: false,
                ..Switches::default()
            },
        ),
        (
            "ed1_first_row off",
            Switches {
                ed1_first_row: false,
                ..Switches::default()
            },
        ),
        (
            "end_pending_wrap off",
            Switches {
                end_pending_wrap: false,
                ..Switches::default()
            },
        ),
        (
            "dch_clamp_count off",
            Switches {
                dch_clamp_count: false,
                ..Switches::default()
            },
        ),
    ];
    let trim = common::parity::trimmed;
    let mut parted_not_at_margin: Vec<String> = Vec::new();
    let mut caused = [0usize; 7]; // differs from vt100 with the correction on, agrees with it off
    let mut fixed = [0usize; 7]; // agrees with vt100 with the correction on, differs with it off
    for (_, alphabet) in ALPHABETS {
        for seed in 1..=150u64 {
            let mut rng = Rng(seed * 7919 + 13);
            let (rows, cols) = [(6usize, 12usize), (8, 20), (28, 120), (4, 8)][rng.below(4)];
            let tokens = 40 + rng.below(80);
            let s = stream(&mut rng, alphabet, tokens);
            let vt = trim(&run_oracle(rows, cols, s.as_bytes()));
            let on = trim(&run_ours(rows, cols, s.as_bytes())) == vt;
            for (i, (_, sw)) in off.iter().enumerate() {
                let agrees = trim(&run_ours_with(*sw, rows, cols, s.as_bytes())) == vt;
                caused[i] += usize::from(!on && agrees);
                if i == 5 && !on && agrees {
                    let class = classify(rows, cols, s.as_bytes());
                    if !matches!(class, Class::Margin | Class::MarginAndConstructs(_)) {
                        parted_not_at_margin.push(format!("{class:?} {rows}x{cols} {s:?}"));
                    }
                }
                fixed[i] += usize::from(on && !agrees);
            }
        }
    }
    for (i, (name, _)) in off.iter().enumerate() {
        eprintln!(
            "{name}: streams it would bring to agree={} / streams it breaks={}",
            caused[i], fixed[i]
        );
    }
    // vt100 keeps a pending wrap across ICH/DCH/ECH/IL/DL, as the engine does; ending it
    // (xterm.js clamps the column first) is the one correction allowed to part from vt100, and
    // every stream where it does must be a margin difference.
    assert_eq!(
        [caused[1], caused[2], caused[3], caused[4], caused[6]],
        [0; 5],
        "a correction other than end_pending_wrap made a stream differ from vt100"
    );
    assert!(
        caused[5] > 0 && caused[5] <= caused[0],
        "end_pending_wrap should be the one that parts from vt100 ({caused:?})"
    );
    assert!(
        parted_not_at_margin.is_empty(),
        "end_pending_wrap parted from vt100 away from the margin: {parted_not_at_margin:?}"
    );
    assert!(
        fixed[2] > 0,
        "ED 2 in place never mattered: the alphabet does not exercise it"
    );
    assert!(
        fixed[1] > 0,
        "the write-path wrap flag never mattered: the alphabet does not exercise it"
    );
    assert_eq!(fixed[3], 0, "SGR 21 has no text effect");
    assert!(
        fixed[4] > 0,
        "ED 1 on row 1 never mattered: the alphabet does not exercise it"
    );
    // Not vacuous: ending the pending wrap makes some streams agree with vt100 that the
    // engine's kept pending wrap makes differ.
    assert!(
        fixed[5] > 0,
        "ending a pending wrap never mattered: the alphabet does not exercise it"
    );
    assert!(
        fixed[6] > 0,
        "DCH clamping never mattered: the alphabet does not exercise it"
    );
    // A bare LF at a pending wrap: the raw engine joins B onto a blank continued row; the
    // wrapper puts B in the last column of the next row (xterm, xterm.js).
    assert_eq!(
        run_ours_with(Switches::none(), 6, 10, b"aaaaaaaaaa\nb")[..2],
        strs(&["aaaaaaaaaa", "          b"])[..]
    );
    assert_eq!(
        run_ours_with(Switches::default(), 6, 10, b"aaaaaaaaaa\nb")[..2],
        strs(&["aaaaaaaaaa", "         b"])[..]
    );
}

/// Real transcripts are private and never committed: counts only, no paths, no content.
/// Ignored so a plain run reports it as ignored, not as passed. It prints, and does not
/// assert, the unexplained count: an unexplained difference is a finding for the report.
#[test]
#[ignore = "needs WAYLODE_VT_CORPUS=<dir of transcripts>; run with --ignored (release)"]
fn corpus_from_environment() {
    let dir = std::env::var_os("WAYLODE_VT_CORPUS")
        .expect("WAYLODE_VT_CORPUS must name a directory of transcript files");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("WAYLODE_VT_CORPUS {dir:?}: {e}"))
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "WAYLODE_VT_CORPUS {dir:?} holds no files"
    );
    for (rows, cols) in [(28usize, 100usize), (28, 120)] {
        let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
        let (mut bytes_total, mut lines_vt, mut lines_ours, mut lines_only_vt, mut lines_only_ours) =
            (0usize, 0usize, 0usize, 0usize, 0usize);
        let (mut exact_diff, mut length_mismatch_files) = (0usize, 0usize);
        for path in &files {
            let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
            bytes_total += bytes.len();
            let a = run_oracle(rows, cols, &bytes);
            let b = run_ours(rows, cols, &bytes);
            if a.len() == b.len() {
                exact_diff += a.iter().zip(&b).filter(|(x, y)| x != y).count();
            } else {
                length_mismatch_files += 1;
            }
            lines_vt += a.len();
            lines_ours += b.len();
            let mut counts: HashMap<&str, i64> = HashMap::new();
            for l in &a {
                *counts.entry(l.trim_end()).or_default() += 1;
            }
            for l in &b {
                *counts.entry(l.trim_end()).or_default() -= 1;
            }
            for n in counts.values() {
                if *n > 0 {
                    lines_only_vt += *n as usize;
                } else {
                    lines_only_ours += (-*n) as usize;
                }
            }
            *by_class
                .entry(format!("{:?}", classify(rows, cols, &bytes)))
                .or_default() += 1;
        }
        eprintln!(
            "corpus {rows}x{cols}: {} files, {bytes_total} bytes; logical lines vt100={lines_vt} \
             engine={lines_ours}; lines only in vt100 (trim-normalised)={lines_only_vt}, only in engine={lines_only_ours}; \
             position-aligned lines that differ exactly={exact_diff} (files with a different line count={length_mismatch_files})",
            files.len()
        );
        for (class, n) in &by_class {
            eprintln!("corpus {rows}x{cols}: {n:3} files  {class}");
        }
    }
}
