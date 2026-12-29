// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/// Trailing spaces only, as the extractor trims them (not all whitespace).
pub fn trimmed(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|l| l.trim_end_matches(' ').to_string())
        .collect()
}

/// vt100's physical rows (history then screen) as (text without trailing spaces, wrapped).
pub fn oracle_rows(rows: usize, cols: usize, bytes: &[u8]) -> Vec<(String, bool)> {
    let mut p = super::oracle::parser(rows, cols, super::oracle::PARSER_SCROLLBACK_ROWS);
    for piece in bytes.chunks(CHUNK) {
        p.process(piece);
    }
    let mut screen = p.screen().clone();
    let (rows_nz, cols_nz) = screen.size();
    let viewport = usize::from(rows_nz.get());
    let width = cols_nz.get();
    let history = screen.scrollback_len();
    let mut out = Vec::new();
    // Walk one viewport-sized window at a time from the oldest row.
    let mut next = 0usize;
    while next < history + viewport {
        let (offset, skip) = if next <= history {
            (history - next, 0)
        } else {
            (0, next - history)
        };
        screen.set_scrollback(offset);
        let window: Vec<(String, bool)> = screen
            .rows(0, width)
            .enumerate()
            .map(|(r, t)| {
                let wrapped = screen.row_wrapped(r as u16);
                let text = if wrapped {
                    t
                } else {
                    t.trim_end_matches(' ').to_string()
                };
                (text, wrapped)
            })
            .collect();
        let take = window.len().saturating_sub(skip);
        if take == 0 {
            break;
        }
        out.extend(window.into_iter().skip(skip));
        next += take;
    }
    out
}

/// Whether the grid holds half a wide glyph anywhere in history or on screen.
pub fn has_wide_glyph_half(core: &VtCore) -> bool {
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    let term = core.term();
    let cols = term.columns();
    for line in -(term.history_size() as i32)..term.screen_lines() as i32 {
        for col in 0..cols {
            let flags = term.grid()[Line(line)][Column(col)].flags;
            let next_is_spacer = col + 1 < cols
                && term.grid()[Line(line)][Column(col + 1)]
                    .flags
                    .contains(Flags::WIDE_CHAR_SPACER);
            let prev_is_wide = col > 0
                && term.grid()[Line(line)][Column(col - 1)]
                    .flags
                    .contains(Flags::WIDE_CHAR);
            if (flags.contains(Flags::WIDE_CHAR) && !next_is_spacer)
                || (flags.contains(Flags::WIDE_CHAR_SPACER) && !prev_is_wide)
            {
                return true;
            }
        }
    }
    false
}

/// Every physical row that differs from vt100 differs only in the continuation flag, which the
/// engine sets and vt100 does not, and the engine's row ends in the blank a wrapping wide
/// glyph leaves.
pub fn only_wide_wrap_flags(rows: usize, cols: usize, bytes: &[u8]) -> bool {
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    let theirs = oracle_rows(rows, cols, bytes);
    let core = run_ours_core(rows, cols, bytes);
    let ours = super::independent_rows(core.term());
    if theirs.len() != ours.len() {
        return false;
    }
    let top = -(core.term().history_size() as i32);
    let mut differing = 0;
    for (i, ((t_text, t_wrap), (o_text, o_wrap))) in theirs.iter().zip(&ours).enumerate() {
        let o_text = o_text.trim_end_matches(' ');
        if t_text == o_text && t_wrap == o_wrap {
            continue;
        }
        let last =
            core.term().grid()[Line(top + i as i32)][Column(core.term().columns() - 1)].flags;
        if t_text != o_text
            || *t_wrap
            || !*o_wrap
            || !last.contains(Flags::LEADING_WIDE_CHAR_SPACER)
        {
            return false;
        }
        differing += 1;
    }
    differing > 0
}

pub fn run_ours_core(rows: usize, cols: usize, bytes: &[u8]) -> VtCore {
    let mut c = VtCore::new(rows, cols, super::oracle::PARSER_SCROLLBACK_ROWS);
    for piece in bytes.chunks(CHUNK) {
        c.feed(piece);
    }
    c.stop_sync();
    c
}

/// The engine's physical rows read independently of the extractor, same shape as
/// `oracle_rows`.
pub fn ours_rows(rows: usize, cols: usize, bytes: &[u8]) -> Vec<(String, bool)> {
    let core = run_ours_core(rows, cols, bytes);
    super::independent_rows(core.term())
        .into_iter()
        .map(|(t, w)| {
            let text = if w {
                t
            } else {
                t.trim_end_matches(' ').to_string()
            };
            (text, w)
        })
        .collect()
}

/// Some physical row, as (text, continued), differs from vt100 at this width. A difference
/// between logical lines with no such row behind it is an extractor bug, not an engine
/// behaviour, and must never be filed under a class.
pub fn physical_witness(rows: usize, cols: usize, bytes: &[u8]) -> bool {
    oracle_rows(rows, cols, bytes) != ours_rows(rows, cols, bytes)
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
    /// explains it: a right-margin behaviour (pending wrap, wide glyph at the margin). Always
    /// backed by a physical row that differs from vt100.
    Margin,
    /// The only physical differences are wide glyphs that wrapped at the margin: the engine
    /// continues the row (its last cell is the blank before the glyph), vt100 does not.
    WideWrapFlag,
    /// The engine's final grid, at this width or at 4000 columns, holds half a wide glyph (its
    /// first cell without a spacer, or a spacer without its first cell): an erase, delete or
    /// insert that began or ended inside a wide glyph. vt100 repairs the pair (xterm.js does
    /// too); the engine does not. The half also explains why the 4000-column re-run still
    /// differs, so a margin difference alongside it is filed here.
    WideGlyphHalf,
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
    // Every class below names an engine behaviour, and an engine behaviour shows in the rows.
    // Identical rows and continuation flags under different lines is the extractor's fault.
    if !physical_witness(rows, cols, bytes) {
        return Class::Unexplained;
    }
    if only_wide_wrap_flags(rows, cols, bytes) {
        return Class::WideWrapFlag;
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
    if has_wide_glyph_half(&run_ours_core(rows, cols, bytes))
        || has_wide_glyph_half(&run_ours_core(rows, MARGIN_FREE_COLS, bytes))
    {
        return Class::WideGlyphHalf;
    }
    let all: Vec<usize> = present.clone();
    if agree(rows, MARGIN_FREE_COLS, &strip(bytes, &all)) {
        return Class::MarginAndConstructs(all.iter().map(|g| GROUPS[*g].0).collect());
    }
    Class::Unexplained
}
