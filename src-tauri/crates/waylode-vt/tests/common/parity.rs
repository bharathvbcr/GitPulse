//! Extractor parity: run vt100 (the oracle) and `VtCore` over the same bytes and classify
//! every difference by cause.
//!
//! The cause is attributed by evidence, not by label. A stream whose outputs differ is first
//! re-run at 4000 columns; agreement there means the difference lives at the right margin
//! (pending wrap; DECAWM, which only acts at the margin, is tested before that). Otherwise it is re-run with a group of constructs removed from the bytes;
//! when the outputs then agree (up to trailing spaces), the removed group is the cause (groups
//! are tried alone, then in pairs and triples). Failing that, the constructs are all removed
//! and the stream widened. Anything left is `Unexplained`, which the hand and synthetic tests
//! assert is empty and the corpus run prints.

use super::oracle::{extract_parser_logical_lines, parser};
use waylode_vt::VtCore;

/// One feeding step of a stream.
#[derive(Clone, Debug)]
pub enum Step<'a> {
    Bytes(&'a [u8]),
    Resize(usize, usize),
}

const CHUNK: usize = 16 * 1024;

pub fn run_oracle_steps(rows: usize, cols: usize, steps: &[Step]) -> Vec<String> {
    let mut p = parser(rows, cols, super::oracle::PARSER_SCROLLBACK_ROWS);
    for step in steps {
        match step {
            Step::Bytes(b) => {
                for piece in b.chunks(CHUNK) {
                    p.process(piece);
                }
            }
            Step::Resize(r, c) => p
                .screen_mut()
                .set_size(super::oracle::nz_u16(*r), super::oracle::nz_u16(*c)),
        }
    }
    extract_parser_logical_lines(&p)
}

/// `close_sync`: apply any held synchronized-update bytes before reading, as the app's
/// reader would after the 150 ms deadline.
pub fn run_ours_steps(rows: usize, cols: usize, steps: &[Step], close_sync: bool) -> Vec<String> {
    let mut c = VtCore::new(rows, cols, super::oracle::PARSER_SCROLLBACK_ROWS);
    for step in steps {
        match step {
            Step::Bytes(b) => {
                for piece in b.chunks(CHUNK) {
                    c.feed(piece);
                }
            }
            Step::Resize(r, cc) => c.resize(*r, *cc),
        }
    }
    if close_sync {
        c.stop_sync();
    }
    c.logical_lines()
}

pub fn run_oracle(rows: usize, cols: usize, bytes: &[u8]) -> Vec<String> {
    run_oracle_steps(rows, cols, &[Step::Bytes(bytes)])
}

/// `run_ours` with an explicit set of wrapper corrections.
pub fn run_ours_with(
    switches: waylode_vt::Switches,
    rows: usize,
    cols: usize,
    bytes: &[u8],
) -> Vec<String> {
    let mut c = VtCore::with_switches(rows, cols, super::oracle::PARSER_SCROLLBACK_ROWS, switches);
    for piece in bytes.chunks(CHUNK) {
        c.feed(piece);
    }
    c.stop_sync();
    c.logical_lines()
}

pub fn run_ours(rows: usize, cols: usize, bytes: &[u8]) -> Vec<String> {
    run_ours_steps(rows, cols, &[Step::Bytes(bytes)], true)
}

pub fn trimmed(lines: &[String]) -> Vec<String> {
    lines.iter().map(|l| l.trim_end().to_string()).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    /// Identical output.
    Equal,
    /// Identical once trailing spaces are trimmed from every line: vt100 keeps written
    /// trailing spaces, the engine cannot tell them from blank cells.
    TrailingSpace,
    /// Identical once the named construct groups are removed from the stream.
    Constructs(Vec<&'static str>),
    /// Different at this width, identical at 4000 columns, and no construct group
    /// explains it: a right-margin behaviour (pending wrap, wide glyph at the margin).
    Margin,
    /// Margin behaviour on a stream that also holds constructs from the named groups.
    MarginAndConstructs(Vec<&'static str>),
    /// Nothing above explains it.
    Unexplained,
}

/// Wide enough that no line of the streams used here reaches the right margin.
const MARGIN_FREE_COLS: usize = 4000;

type Matcher = fn(&[u8]) -> Option<usize>;

fn csi_private(b: &[u8], numbers: &[&str]) -> Option<usize> {
    let rest = b.strip_prefix(b"\x1b[?")?;
    let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
    let n = std::str::from_utf8(&rest[..digits]).ok()?;
    if !numbers.contains(&n) {
        return None;
    }
    matches!(rest.get(digits), Some(b'h' | b'l')).then_some(3 + digits + 1)
}

fn decawm(b: &[u8]) -> Option<usize> {
    csi_private(b, &["7"])
}

fn charset(b: &[u8]) -> Option<usize> {
    match b {
        [0x0e | 0x0f, ..] => Some(1),
        [0x1b, b'(' | b')' | b'*' | b'+', _, ..] => Some(3),
        _ => None,
    }
}

fn alt_screen(b: &[u8]) -> Option<usize> {
    csi_private(b, &["47", "1047", "1048", "1049"])
}

fn sync(b: &[u8]) -> Option<usize> {
    csi_private(b, &["2026"])
}

fn region_and_index(b: &[u8]) -> Option<usize> {
    if let [0x1b, b'D' | b'M' | b'E', ..] = b {
        return Some(2);
    }
    let rest = b.strip_prefix(b"\x1b[")?;
    let n = rest
        .iter()
        .take_while(|c| c.is_ascii_digit() || **c == b';')
        .count();
    (rest.get(n) == Some(&b'r')).then_some(2 + n + 1)
}

/// U+FE0F (vt100 widens the cell to two columns, the engine keeps one) and the skin-tone
/// modifiers U+1F3FB..U+1F3FF (vt100 gives them a cell of their own).
fn emoji_width(b: &[u8]) -> Option<usize> {
    match b {
        [0xef, 0xb8, 0x8f, ..] => Some(3),
        [0xf0, 0x9f, 0x8f, 0xbb..=0xbf, ..] => Some(4),
        _ => None,
    }
}

/// U+200B..U+200D, U+2060, U+FEFF: zero-width characters.
fn zero_width(b: &[u8]) -> Option<usize> {
    match b {
        [0xe2, 0x80, 0x8b..=0x8d, ..] | [0xe2, 0x81, 0xa0, ..] | [0xef, 0xbb, 0xbf, ..] => Some(3),
        _ => None,
    }
}

fn colon_sgr(b: &[u8]) -> Option<usize> {
    let rest = b.strip_prefix(b"\x1b[")?;
    let n = rest
        .iter()
        .take_while(|c| c.is_ascii_digit() || **c == b';' || **c == b':')
        .count();
    (rest.get(n) == Some(&b'm') && rest[..n].contains(&b':')).then_some(2 + n + 1)
}

fn line_ops(b: &[u8]) -> Option<usize> {
    let rest = b.strip_prefix(b"\x1b[")?;
    let n = rest.iter().take_while(|c| c.is_ascii_digit()).count();
    matches!(rest.get(n), Some(b'L' | b'M' | b'S' | b'T')).then_some(2 + n + 1)
}

fn ed1(b: &[u8]) -> Option<usize> {
    b.starts_with(b"\x1b[1J").then_some(4)
}

fn sgr21(b: &[u8]) -> Option<usize> {
    b.starts_with(b"\x1b[21m").then_some(5)
}

/// Index 0 must stay DECAWM: `classify` tests it before the margin re-run. Every group is a
/// construct with a known engine difference. There is deliberately no group for tabs or for
/// non-ASCII text as such: removing those hides a difference without naming its cause, so a
/// stream they alone would explain stays `Unexplained`.
const GROUPS: &[(&str, Matcher)] = &[
    ("decawm", decawm),
    ("charset", charset),
    ("alt-screen", alt_screen),
    ("scroll-region/index", region_and_index),
    ("sync", sync),
    ("colon-sgr", colon_sgr),
    ("sgr21", sgr21),
    ("ed1", ed1),
    ("il/dl/su/sd", line_ops),
    ("emoji-width", emoji_width),
    ("zero-width", zero_width),
];

fn strip(bytes: &[u8], groups: &[usize]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    'outer: while i < bytes.len() {
        for g in groups {
            if let Some(n) = (GROUPS[*g].1)(&bytes[i..]) {
                i += n;
                continue 'outer;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn bytes_have(bytes: &[u8], group: usize) -> bool {
    strip(bytes, &[group]).len() != bytes.len()
}

fn agree(rows: usize, cols: usize, bytes: &[u8]) -> bool {
    trimmed(&run_oracle(rows, cols, bytes)) == trimmed(&run_ours(rows, cols, bytes))
}

fn subsets(n: usize, k: usize) -> Vec<Vec<usize>> {
    fn rec(start: usize, n: usize, k: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if cur.len() == k {
            out.push(cur.clone());
            return;
        }
        for i in start..n {
            cur.push(i);
            rec(i + 1, n, k, cur, out);
            cur.pop();
        }
    }
    let mut out = Vec::new();
    rec(0, n, k, &mut Vec::new(), &mut out);
    out
}

pub fn classify(rows: usize, cols: usize, bytes: &[u8]) -> Class {
    let a = run_oracle(rows, cols, bytes);
    let b = run_ours(rows, cols, bytes);
    if a == b {
        return Class::Equal;
    }
    if trimmed(&a) == trimmed(&b) {
        return Class::TrailingSpace;
    }
    // DECAWM exists only at the margin, so the wide re-run cannot see it: test it first.
    if bytes_have(bytes, 0) && agree(rows, cols, &strip(bytes, &[0])) {
        return Class::Constructs(vec![GROUPS[0].0]);
    }
    // Margin before the other groups: removing a construct can move text away from the margin
    // and so hide a margin difference behind an innocent group.
    if agree(rows, MARGIN_FREE_COLS, bytes) {
        return Class::Margin;
    }
    let present: Vec<usize> = (0..GROUPS.len())
        .filter(|g| bytes_have(bytes, *g))
        .collect();
    for k in 1..=3.min(present.len()) {
        for subset in subsets(present.len(), k) {
            let groups: Vec<usize> = subset.iter().map(|i| present[*i]).collect();
            if agree(rows, cols, &strip(bytes, &groups)) {
                return Class::Constructs(groups.iter().map(|g| GROUPS[*g].0).collect());
            }
        }
    }
    let all: Vec<usize> = present.clone();
    if agree(rows, MARGIN_FREE_COLS, &strip(bytes, &all)) {
        return Class::MarginAndConstructs(all.iter().map(|g| GROUPS[*g].0).collect());
    }
    Class::Unexplained
}
