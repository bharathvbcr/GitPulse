// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Spelling repair against the words a repository's own paths use.
//!
//! A general dictionary would "correct" `tauri` and `zustand`. The vocabulary
//! here is the repository's file and folder names, so a repair is always to a
//! word that finds something.

use super::matcher::{fold, mask};
use std::collections::HashMap;

/// Shorter words are left alone: one edit away from three letters is anything.
const MIN_WORD: usize = 4;
/// Longer words are identifiers or hashes; comparing them costs more than it finds.
const MAX_WORD: usize = 40;
/// Most distinct words kept, the most used first.
const MAX_VOCABULARY: usize = 60_000;
/// A path with more words in it than this was pasted, not misspelt.
const MAX_PIECES: usize = 12;

/// How many edits a word of `len` letters may be from what was meant.
pub fn allowed_edits(len: usize) -> usize {
    match len {
        0..MIN_WORD => 0,
        4..=5 => 1,
        _ => 2,
    }
}

/// The edits from `typed` to the nearest prefix of `word` (so a word still
/// being typed can be repaired), and to all of it, counting a swap of
/// neighbours as one edit. `None` once the first is certain to exceed `limit`;
/// the second is `usize::MAX` when it does.
fn edits(typed: &[char], word: &[char], limit: usize) -> Option<(usize, usize)> {
    if typed.len() > word.len() + limit {
        return None;
    }
    // A prefix longer than this is already past the limit.
    let cut = word.len() > typed.len() + limit;
    let word = &word[..word.len().min(typed.len() + limit)];
    let width = word.len() + 1;
    let mut before = vec![0; width];
    let mut prev: Vec<usize> = (0..width).collect();
    let mut row = vec![0; width];
    for i in 1..=typed.len() {
        row[0] = i;
        let mut least = i;
        for j in 1..width {
            let same = typed[i - 1] == word[j - 1];
            let mut cost = (prev[j - 1] + usize::from(!same))
                .min(prev[j] + 1)
                .min(row[j - 1] + 1);
            if i > 1 && j > 1 && typed[i - 1] == word[j - 2] && typed[i - 2] == word[j - 1] {
                cost = cost.min(before[j - 2] + 1);
            }
            row[j] = cost;
            least = least.min(cost);
        }
        // Two rows, because a swap reaches back over one.
        if least > limit && prev.iter().min().is_some_and(|&p| p > limit) {
            return None;
        }
        std::mem::swap(&mut before, &mut prev);
        std::mem::swap(&mut prev, &mut row);
    }
    let all = if cut { usize::MAX } else { prev[word.len()] };
    prev.into_iter()
        .min()
        .filter(|&edits| edits <= limit)
        .map(|edits| (edits, all))
}

/// Splits a path into its words: `src/gitReader_v2.rs` is `src`, `gitreader`,
/// `git`, `reader`, `v2`, `v`, `rs`.
fn words_of(path: &str, mut each: impl FnMut(&str)) {
    for piece in path.split(|c: char| !c.is_alphanumeric()) {
        if piece.is_empty() {
            continue;
        }
        each(piece);
        // `model2` also teaches `model`, the word people type.
        let bare = piece.trim_end_matches(|c: char| c.is_ascii_digit());
        if bare.len() < piece.len() {
            each(bare);
        }
        let mut start = 0;
        let mut lower = false;
        for (i, c) in piece.char_indices() {
            if c.is_uppercase() && lower {
                each(&piece[start..i]);
                start = i;
            }
            lower = c.is_lowercase();
        }
        if start > 0 {
            each(&piece[start..]);
        }
    }
}

struct Word {
    chars: Vec<char>,
    text: String,
    count: u32,
    /// The letters it has, to rule most words out without comparing them.
    mask: u64,
}

pub struct Vocabulary {
    words: Vec<Word>,
}

impl Vocabulary {
    pub fn new<'a>(paths: impl Iterator<Item = &'a str>) -> Self {
        let mut counts: HashMap<Vec<u8>, u32> = HashMap::new();
        for path in paths {
            words_of(path, |word| {
                if (MIN_WORD..=MAX_WORD).contains(&word.len()) {
                    *counts.entry(fold(word)).or_default() += 1;
                }
            });
        }
        let mut words: Vec<Word> = counts
            .into_iter()
            .filter_map(|(bytes, count)| {
                let text = String::from_utf8(bytes).ok()?;
                Some(Word {
                    chars: text.chars().collect(),
                    mask: mask(text.as_bytes()),
                    text,
                    count,
                })
            })
            .collect();
        words.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.text.cmp(&b.text)));
        words.truncate(MAX_VOCABULARY);
        Self { words }
    }

    /// The word meant by `typed`, or `None` when it is already a known word (or
    /// part of one) or nothing is near enough. `strict` wants one edit, the
    /// same first letter and a whole word.
    fn repair_word(&self, typed: &str, strict: bool) -> Option<&str> {
        let chars: Vec<char> = typed.chars().collect();
        let limit = allowed_edits(chars.len());
        let limit = if strict { limit.min(1) } else { limit };
        let letters = mask(typed.as_bytes());
        if limit == 0
            || typed.len() > MAX_WORD
            || self
                .words
                .iter()
                .any(|word| letters & !word.mask == 0 && word.text.contains(typed))
        {
            return None;
        }
        let mut best: Option<((usize, bool, usize), &str)> = None;
        // Most used first, so the first word of a rank is its most used.
        for word in &self.words {
            // Each letter the word lacks is an edit of its own.
            if (letters & !word.mask).count_ones() as usize > limit {
                continue;
            }
            let Some((edits, all)) = edits(&chars, &word.chars, limit) else {
                continue;
            };
            if strict && !(all <= limit && word.chars[0] == chars[0]) {
                continue;
            }
            // `packgae` is `package` with two letters swapped before it is the
            // start of `packages`.
            let rank = (edits, word.chars[0] != chars[0], all);
            if best.is_none_or(|(held, _)| rank < held) {
                best = Some((rank, &word.text));
            }
        }
        best.map(|(_, word)| word)
    }

    /// `typed` with each misspelt word replaced, or `None` when nothing changed.
    /// Separators are kept, so `componets/buton.ts` stays a path.
    pub fn repair(&self, typed: &str, strict: bool) -> Option<String> {
        if typed.split(|c: char| !c.is_alphanumeric()).count() > MAX_PIECES {
            return None;
        }
        let mut out = String::with_capacity(typed.len());
        let mut changed = false;
        for piece in typed.split_inclusive(|c: char| !c.is_alphanumeric()) {
            let end = piece
                .char_indices()
                .next_back()
                .filter(|(_, c)| !c.is_alphanumeric())
                .map_or(piece.len(), |(i, _)| i);
            match self.repair_word(&piece[..end], strict) {
                Some(word) => {
                    changed = true;
                    out.push_str(word);
                }
                None => out.push_str(&piece[..end]),
            }
            out.push_str(&piece[end..]);
        }
        changed.then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits(a: &str, b: &str) -> Option<usize> {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        super::edits(&a, &b, 2).map(|(prefix, _)| prefix)
    }

    fn vocabulary() -> Vocabulary {
        Vocabulary::new(
            [
                "src/lib/components/CommandPalette.svelte",
                "src/lib/components/Settings.svelte",
                "src/engine/git_reader.rs",
                "docs/repository.md",
            ]
            .into_iter(),
        )
    }

    /// The page's own copy of this rule (`src/lib/palette/wording.ts`) is held to
    /// the same table.
    #[test]
    fn agrees_with_the_shared_cases() {
        let cases: Vec<(String, String, Option<usize>)> =
            serde_json::from_str(include_str!("spelling_cases.json")).unwrap();
        for (typed, word, expected) in cases {
            assert_eq!(edits(&typed, &word), expected, "{typed:?} {word:?}");
        }
    }

    #[test]
    fn repairs_to_words_the_repository_uses_and_keeps_separators() {
        let words = vocabulary();
        assert_eq!(words.repair("setitngs", false).as_deref(), Some("settings"));
        assert_eq!(
            words.repair("componetns/setitngs.svelte", false).as_deref(),
            Some("components/settings.svelte")
        );
        assert_eq!(
            words.repair("gti_raeder", false).as_deref(),
            Some("gti_reader")
        );
    }

    #[test]
    fn leaves_known_partial_short_and_unrelated_words_alone() {
        let words = vocabulary();
        for typed in ["settings", "ettin", "gti", "kubernetes", "", "///", "a"] {
            assert_eq!(words.repair(typed, false), None, "{typed}");
        }
    }

    #[test]
    fn unicode_and_oversized_words_are_safe() {
        let words = Vocabulary::new(["docs/Überschrift.md"].into_iter());
        assert_eq!(
            words.repair("übershcrift", false).as_deref(),
            Some("überschrift")
        );
        assert_eq!(words.repair(&"x".repeat(5000), false), None);
        assert_eq!(words.repair("日本語日本", false), None);
    }
}
