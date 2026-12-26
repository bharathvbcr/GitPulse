// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How well one typed word matches one path.
//!
//! Relevance is a ladder of tiers [`TIER`] apart, and everything that orders
//! rows inside a tier (length, context) is capped so that together it stays
//! below one step ([`MAX_LENGTH_PENALTY`] + [`MAX_CONTEXT_BOOST`] < [`TIER`]).
//! That is the rule that keeps a recently opened file from outranking the file
//! whose name was actually typed.
//!
//! Matching works on bytes folded by [`fold`], which never changes a string's
//! length, so an offset into the folded text is an offset into the original.

/// The distance between two relevance tiers.
pub const TIER: i32 = 100;
/// Most a long path loses against a short one of the same tier.
pub const MAX_LENGTH_PENALTY: i32 = 30;
/// Most that context (recent, changed, nearby) adds.
pub const MAX_CONTEXT_BOOST: i32 = 65;

const NAME_EXACT: i32 = 13 * TIER;
const STEM_EXACT: i32 = 12 * TIER;
const PATH_SUFFIX: i32 = 11 * TIER;
const NAME_PREFIX: i32 = 10 * TIER;
const NAME_WORD: i32 = 9 * TIER;
const NAME_SUBSTRING: i32 = 8 * TIER;
const PATH_WORD: i32 = 7 * TIER;
const PATH_SUBSTRING: i32 = 6 * TIER;
/// Scattered matches land in `[floor, floor + 2 * TIER)`, by quality.
const NAME_FUZZY: i32 = 3 * TIER;
const PATH_FUZZY: i32 = TIER;
/// A word scored under this was only found as scattered letters, which a
/// misspelt word often is somewhere: `comit` is in `community-it.md`.
pub const SCATTERED_CEILING: i32 = NAME_FUZZY + 2 * TIER;
/// From here up, scattered letters in a name read as an abbreviation
/// (`gitrdr`), which a spelling repair has to be sure of itself to replace.
pub const ABBREVIATION: i32 = NAME_FUZZY + TIER;
/// From here up they are one, all but every letter on a word start.
pub const SURE_ABBREVIATION: i32 = NAME_FUZZY + 9 * TIER / 5;

/// A scattered match is judged on at most this many trailing bytes of a path;
/// the name is at the end.
const MAX_FUZZY_HAY: usize = 256;
/// The longest word matched as scattered letters. A longer one must appear whole.
const MAX_FUZZY_NEEDLE: usize = 32;
/// The longest query, over all its words, that is matched as scattered letters.
const MAX_FUZZY_LETTERS: usize = 48;

const BOUNDARY: i32 = 10;
const CONSECUTIVE: i32 = 8;
const SCATTERED: i32 = 1;

/// Quality floors, in percent of a perfect match. Letters strewn across a long
/// path match almost anything; without a floor they are noise that also hides
/// the spelling correction.
const NAME_FUZZY_FLOOR: i32 = 20;
const PATH_FUZZY_FLOOR: i32 = 55;

/// Lowercases without changing the byte length. A letter whose lowercase form
/// has a different encoded length (`İ`) is kept as it is.
pub fn fold(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut buf = [0u8; 4];
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase() as u8);
            continue;
        }
        let mut lower = c.to_lowercase();
        let folded = match (lower.next(), lower.next()) {
            (Some(one), None) if one.len_utf8() == c.len_utf8() => one,
            _ => c,
        };
        out.extend_from_slice(folded.encode_utf8(&mut buf).as_bytes());
    }
    out
}

/// One bit per letter and digit, one each for the common separators and one
/// for everything else. A path missing a bit the word has cannot match.
pub fn mask(folded: &[u8]) -> u64 {
    folded.iter().fold(0, |mask, &b| {
        mask | 1u64
            << match b {
                b'a'..=b'z' => b - b'a',
                b'0'..=b'9' => 26 + b - b'0',
                b'/' => 36,
                b'.' => 37,
                b'-' => 38,
                b'_' => 39,
                _ => 40,
            }
    })
}

fn is_continuation(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// Whether a word starts at `i`: after a separator, or at a capital or digit
/// that ends a run (`gitReader2`).
fn boundary(original: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let (prev, here) = (original[i - 1], original[i]);
    if is_continuation(here) {
        return false;
    }
    (prev.is_ascii() && !prev.is_ascii_alphanumeric())
        || (here.is_ascii_uppercase() && !prev.is_ascii_uppercase())
        || (here.is_ascii_uppercase()
            && original
                .get(i + 1)
                .is_some_and(|next| next.is_ascii_lowercase()))
        || (here.is_ascii_digit() && !prev.is_ascii_digit())
}

/// Whether every byte of `needle` occurs in `hay` in order. Growing the needle
/// can only shrink the set of paths that pass, which is what lets a longer
/// query search only the last one's survivors.
pub fn is_subsequence(needle: &[u8], hay: &[u8]) -> bool {
    let mut rest = needle.iter();
    let mut want = rest.next();
    for b in hay {
        match want {
            None => return true,
            Some(w) if w == b => want = rest.next(),
            Some(_) => {}
        }
    }
    want.is_none()
}

/// The best occurrence of `needle`: the first at a word start, else the first.
fn find(needle: &[u8], hay: &[u8], original: &[u8]) -> Option<(usize, bool)> {
    let (&first, tail) = needle.split_first()?;
    if hay.len() < needle.len() {
        return None;
    }
    let mut plain = None;
    for i in 0..=hay.len() - needle.len() {
        if hay[i] == first && &hay[i + 1..i + needle.len()] == tail {
            if boundary(original, i) {
                return Some((i, true));
            }
            plain.get_or_insert(i);
        }
    }
    plain.map(|i| (i, false))
}

/// A path as the matcher reads it.
#[derive(Clone, Copy)]
pub struct Hay<'a> {
    pub original: &'a [u8],
    pub folded: &'a [u8],
    /// Where the file name starts.
    pub name: usize,
}

/// One way to have matched the letters so far, the last of them at `at`.
#[derive(Clone, Copy)]
struct Cell {
    at: u16,
    score: i32,
    /// The cell of the letter before, in the same buffer.
    from: u32,
}

/// What matching a query reuses from path to path.
pub struct Scratch {
    /// Whether letters may match scattered: not for a query so long that they
    /// would cost more than they find.
    scatter: bool,
    cells: Vec<Cell>,
}

impl Scratch {
    pub fn new(words: &[Vec<u8>]) -> Self {
        Self {
            scatter: words.iter().map(Vec::len).sum::<usize>() <= MAX_FUZZY_LETTERS,
            cells: Vec::new(),
        }
    }
}

/// The first and last place each letter can have in any match, or `None` when
/// the letters do not occur in order.
fn windows(needle: &[u8], hay: &[u8]) -> Option<[(u16, u16); MAX_FUZZY_NEEDLE]> {
    let mut windows = [(0, 0); MAX_FUZZY_NEEDLE];
    let mut at = 0;
    for (letter, window) in needle.iter().zip(&mut windows) {
        at += hay[at..].iter().position(|b| b == letter)?;
        window.0 = at as u16;
        at += 1;
    }
    let mut end = hay.len();
    for (letter, window) in needle.iter().zip(&mut windows).rev() {
        end = hay[..end].iter().rposition(|b| b == letter)?;
        window.1 = end as u16;
    }
    Some(windows)
}

/// The best scattered match as a percentage of a perfect one, with the byte
/// offsets it used when `trace` is set.
///
/// Only the places a letter occurs at are kept, not a full table of letters by
/// path bytes: a path has a handful of each.
fn scattered(
    needle: &[u8],
    hay: &[u8],
    original: &[u8],
    cells: &mut Vec<Cell>,
    trace: Option<&mut Vec<usize>>,
) -> Option<i32> {
    let n = needle.len();
    if n == 0 || n > hay.len() || n > MAX_FUZZY_NEEDLE {
        return None;
    }
    let windows = windows(needle, hay)?;
    cells.clear();
    let mut previous = 0..0;
    for (i, (&want, &(first, last))) in needle.iter().zip(&windows).enumerate() {
        let layer = cells.len();
        // The best cell of the letter before at any earlier, non-adjacent place.
        let mut best: Option<usize> = None;
        let mut next = previous.start;
        let reach = usize::from(first)..usize::from(last) + 1;
        for (j, _) in reach.clone().zip(&hay[reach]).filter(|(_, &b)| b == want) {
            let place = if boundary(original, j) {
                BOUNDARY
            } else {
                SCATTERED
            };
            let (score, from) = if i == 0 {
                // The tail of a character never starts a match.
                if is_continuation(want) {
                    continue;
                }
                (place, 0)
            } else {
                while next < previous.end && usize::from(cells[next].at) + 2 <= j {
                    if best.is_none_or(|held| cells[next].score > cells[held].score) {
                        best = Some(next);
                    }
                    next += 1;
                }
                let joined = (next < previous.end && usize::from(cells[next].at) + 1 == j)
                    .then(|| (cells[next].score + place.max(CONSECUTIVE), next));
                let jumped = best
                    .filter(|_| !is_continuation(want))
                    .map(|held| (cells[held].score + place, held));
                match (joined, jumped) {
                    (Some(joined), Some(jumped)) if joined.0 < jumped.0 => jumped,
                    (Some(joined), _) => joined,
                    (None, Some(jumped)) => jumped,
                    (None, None) => continue,
                }
            };
            cells.push(Cell {
                at: j as u16,
                score,
                from: from as u32,
            });
        }
        previous = layer..cells.len();
    }
    let end = previous.max_by_key(|&cell| (cells[cell].score, std::cmp::Reverse(cell)))?;
    if let Some(out) = trace {
        let mut cell = cells[end];
        out.push(usize::from(cell.at));
        for _ in 1..n {
            cell = cells[cell.from as usize];
            out.push(usize::from(cell.at));
        }
    }
    Some(cells[end].score * 100 / (BOUNDARY * n as i32))
}

/// The score of one word against one path, or `None` when it does not match.
/// With `trace`, the byte offsets that matched are appended to it.
pub fn score_word(
    needle: &[u8],
    hay: Hay<'_>,
    scratch: &mut Scratch,
    mut trace: Option<&mut Vec<usize>>,
) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let Hay {
        original,
        folded,
        name,
    } = hay;
    let mut run = |start: usize| {
        if let Some(out) = trace.as_deref_mut() {
            out.extend(start..start + needle.len());
        }
    };
    if folded == needle {
        run(0);
        return Some(NAME_EXACT);
    }
    let base = &folded[name..];
    if !needle.contains(&b'/') {
        if let Some((at, word)) = find(needle, base, &original[name..]) {
            run(name + at);
            // `README` names README.md, and `.gitignore` has no stem.
            let stem = base.iter().rposition(|&b| b == b'.').filter(|&dot| dot > 0);
            return Some(if base == needle {
                NAME_EXACT
            } else if at == 0 && stem == Some(needle.len()) {
                STEM_EXACT
            } else if at == 0 {
                NAME_PREFIX
            } else if word {
                NAME_WORD
            } else {
                NAME_SUBSTRING
            });
        }
    }
    if folded.ends_with(needle) && boundary(original, folded.len() - needle.len()) {
        run(folded.len() - needle.len());
        return Some(PATH_SUFFIX);
    }
    if let Some((at, word)) = find(needle, folded, original) {
        run(at);
        return Some(if word { PATH_WORD } else { PATH_SUBSTRING });
    }
    if !scratch.scatter {
        return None;
    }
    for (start, floor, tier) in [
        (name, NAME_FUZZY_FLOOR, NAME_FUZZY),
        (0, PATH_FUZZY_FLOOR, PATH_FUZZY),
    ] {
        let start = start.max(folded.len().saturating_sub(MAX_FUZZY_HAY));
        let mut found = trace.is_some().then(Vec::new);
        let quality = scattered(
            needle,
            &folded[start..],
            &original[start..],
            &mut scratch.cells,
            found.as_mut(),
        );
        if let Some(quality) = quality.filter(|&quality| quality >= floor) {
            if let (Some(out), Some(found)) = (trace, found) {
                out.extend(found.into_iter().map(|at| at + start));
            }
            return Some(tier + quality.min(99) * 2 * TIER / 100);
        }
    }
    None
}

/// What a path's length costs it against others of the same tier.
pub fn length_penalty(len: usize) -> i32 {
    (len / 5).min(MAX_LENGTH_PENALTY as usize) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(word: &str, path: &str) -> Option<i32> {
        traced(word, path).map(|(score, _)| score)
    }

    fn traced(word: &str, path: &str) -> Option<(i32, Vec<usize>)> {
        let folded = fold(path);
        let hay = Hay {
            original: path.as_bytes(),
            folded: &folded,
            name: path.rfind('/').map_or(0, |i| i + 1),
        };
        let mut scratch = Scratch::new(&[fold(word)]);
        let plain = score_word(&fold(word), hay, &mut scratch, None);
        let mut at = Vec::new();
        let with_trace = score_word(&fold(word), hay, &mut scratch, Some(&mut at));
        assert_eq!(plain, with_trace, "tracing changed the score of {word:?}");
        at.sort_unstable();
        plain.map(|score| (score, at))
    }

    #[test]
    fn the_tiers_are_in_order() {
        let ladder = [
            score("model.ts", "src/palette/model.ts"),
            score("model", "src/palette/model.ts"),
            score("palette/model.ts", "src/palette/model.ts"),
            score("mod", "src/palette/model.ts"),
            score("search", "src/lib/contentSearch.ts"),
            score("odel", "src/palette/model.ts"),
            score("palette", "src/palette/model.ts"),
            score("alett", "src/palette/model.ts"),
            score("cmdplt", "src/CommandPalette.svelte"),
            score("spm", "src/palette/model.ts"),
        ]
        .map(|score| score.expect("every rung matches"));
        assert!(ladder.windows(2).all(|w| w[0] > w[1]), "{ladder:?}");
    }

    #[test]
    fn ordering_inside_a_tier_can_never_cross_into_the_next() {
        const { assert!(MAX_LENGTH_PENALTY + MAX_CONTEXT_BOOST < TIER) };
        assert_eq!(length_penalty(usize::MAX), MAX_LENGTH_PENALTY);
    }

    /// The best score over every way to pick the letters, tried one by one.
    fn exhaustive(needle: &[u8], text: &[u8], from: usize, last: Option<usize>) -> Option<i32> {
        let Some((want, rest)) = needle.split_first() else {
            return Some(0);
        };
        (from..text.len())
            .filter(|&at| text[at].eq_ignore_ascii_case(want))
            .filter_map(|at| {
                let place = if boundary(text, at) {
                    BOUNDARY
                } else {
                    SCATTERED
                };
                let joined = last.is_some_and(|last| last + 1 == at);
                let score = if joined {
                    place.max(CONSECUTIVE)
                } else {
                    place
                };
                Some(score + exhaustive(rest, text, at + 1, Some(at))?)
            })
            .max()
    }

    #[test]
    fn the_best_scattered_match_is_the_best_there_is() {
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let (mut cells, mut found) = (Vec::new(), 0);
        for _ in 0..4_000 {
            let text: Vec<u8> = (0..below(14)).map(|_| b"abcABC_/"[below(8)]).collect();
            let needle: Vec<u8> = (0..1 + below(5)).map(|_| b"abc"[below(3)]).collect();
            let folded = text.to_ascii_lowercase();
            let mut at = Vec::new();
            let got = scattered(&needle, &folded, &text, &mut cells, Some(&mut at));
            let want = exhaustive(&needle, &text, 0, None)
                .map(|score| score * 100 / (BOUNDARY * needle.len() as i32));
            assert_eq!(got, want, "{needle:?} in {text:?}");
            if got.is_some() {
                found += 1;
                at.reverse();
                assert!(at.windows(2).all(|pair| pair[0] < pair[1]));
                assert_eq!(at.iter().map(|&i| folded[i]).collect::<Vec<_>>(), needle);
            }
        }
        assert!(found > 500, "{found}");
    }

    #[test]
    fn letters_strewn_across_a_path_are_not_a_match() {
        assert_eq!(score("setings", "abuse/retain/aging/logs"), None);
        assert_eq!(score("zz", "src/a.ts"), None);
    }

    #[test]
    fn an_acronym_lands_on_the_capitals_not_the_first_letters() {
        let (_, at) = traced("cp", "src/lib/acceptCommandPalette.ts").unwrap();
        assert_eq!(at, [14, 21]);
    }

    #[test]
    fn folding_keeps_every_offset() {
        for text in [
            "ÉCOLE/Ünïcode.TS",
            "İstanbul.md",
            "日本語/ファイル.rs",
            "ẞ",
            "",
        ] {
            assert_eq!(fold(text).len(), text.len(), "{text}");
        }
        assert_eq!(
            traced("école", "docs/ÉCOLE.md").unwrap().1.len(),
            "école".len()
        );
    }

    #[test]
    fn a_character_is_never_matched_by_its_tail_alone() {
        // é is C3 A9 and ã is C3 A3; © is C2 A9. The bytes of é occur in order.
        assert_eq!(score("é", "ã©.txt"), None);
    }

    #[test]
    fn hostile_input_is_bounded() {
        let long = "a/".repeat(4000) + "b.ts";
        assert!(score("b.ts", &long).is_some());
        assert_eq!(score(&"a".repeat(5000), "aaaa.ts"), None);
        assert_eq!(score(&"ab".repeat(40), &"a-b".repeat(100)), None);
    }

    /// The mask is only a filter: it must pass everything the matcher accepts.
    #[test]
    fn whatever_matches_passes_the_mask_and_the_subsequence_test() {
        for (word, path) in [
            ("cmdplt", "src/CommandPalette.svelte"),
            ("lib/x-1", "lib/x-1_a.rs"),
            ("é", "é.md"),
        ] {
            let (w, p) = (fold(word), fold(path));
            assert!(score(word, path).is_some());
            assert_eq!(mask(&w) & !mask(&p), 0);
            assert!(is_subsequence(&w, &p));
        }
    }
}
