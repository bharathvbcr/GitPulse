// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One repository's paths, laid out so that every one can be scored between
//! two keystrokes.
//!
//! The paths share two buffers (as written, and folded), each has a letter
//! mask that rejects most of them without reading them, and the last query's
//! survivors are kept: typing one more letter can only shrink that set
//! ([`matcher::is_subsequence`]), so it is searched instead of everything.

use super::matcher::{self, Hay, Scratch, MAX_CONTEXT_BOOST};
use super::spelling::Vocabulary;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Most words of a query that are matched; the rest are ignored.
const MAX_WORDS: usize = 12;
/// Most rows one answer carries.
pub const MAX_LIMIT: usize = 200;
/// Most paths of each kind of context that are read.
const MAX_CONTEXT_PATHS: usize = 200;
/// Fewer candidates than this are scored on the calling thread.
const PARALLEL_FLOOR: usize = 20_000;
const MAX_THREADS: usize = 4;

/// What the person is working on. It orders rows of equal relevance, and it is
/// the whole answer when nothing has been typed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaletteContext {
    /// The file open now.
    #[serde(default)]
    pub open_file: Option<String>,
    /// Files opened lately, newest first.
    #[serde(default)]
    pub recent: Vec<String>,
    /// Files with uncommitted changes.
    #[serde(default)]
    pub changed: Vec<String>,
}

/// One matching file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaletteFileHit {
    pub path: String,
    pub score: i32,
    /// UTF-16 offsets into `path` of the letters that matched, ascending.
    pub positions: Vec<u32>,
    /// Why context raised this row: `recent`, `changed` or `nearby`.
    pub reason: Option<String>,
}

/// The files that answer a query.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaletteFileReport {
    pub hits: Vec<PaletteFileHit>,
    /// Every matching file, of which `hits` is one page.
    pub total: usize,
    /// How many files were searched.
    pub indexed: usize,
    /// The spelling the first hits are for, when no path has what was typed in one piece.
    pub corrected: Option<String>,
    /// The listing predates the repository's current state; a fresh one is due.
    pub stale: bool,
}

struct Row {
    start: u32,
    len: u32,
    name: u32,
    mask: u64,
}

struct Survivors {
    words: Vec<Vec<u8>>,
    rows: Arc<Vec<u32>>,
}

pub struct FileIndex {
    /// The caller's name for the repository state this was listed at.
    pub revision: String,
    text: String,
    folded: Vec<u8>,
    rows: Vec<Row>,
    /// Row numbers in path order, to find a context path by name.
    sorted: Vec<u32>,
    survivors: Mutex<Option<Survivors>>,
    vocabulary: OnceLock<Vocabulary>,
}

/// A parsed query: words that must all match, and what narrows them.
#[derive(Debug, Default, PartialEq, Eq)]
struct Query {
    words: Vec<Vec<u8>>,
    excluded: Vec<Vec<u8>>,
    extensions: Vec<Vec<u8>>,
}

impl Query {
    /// `button *.svelte !test` is files matching `button`, ending in
    /// `.svelte`, whose path does not contain `test`.
    fn parse(text: &str) -> Self {
        let mut query = Self::default();
        for word in text.split_whitespace().take(MAX_WORDS) {
            let folded = fold_word(word);
            if let Some(excluded) = folded.strip_prefix(b"!") {
                // A bare `!` is a filter still being typed.
                if !excluded.is_empty() {
                    query.excluded.push(excluded.to_vec());
                }
            } else if let Some(extension) = folded
                .strip_prefix(b"*.")
                .or_else(|| folded.strip_prefix(b"ext:"))
            {
                let extension = extension.strip_prefix(b".").unwrap_or(extension);
                if !extension.is_empty() {
                    query.extensions.push(extension.to_vec());
                }
            } else {
                let word = folded.strip_prefix(b"./").unwrap_or(&folded);
                if !word.is_empty() {
                    query.words.push(word.to_vec());
                }
            }
        }
        query
    }

    fn admits(&self, path: &[u8]) -> bool {
        (self.extensions.is_empty()
            || self.extensions.iter().any(|ext| {
                path.strip_suffix(ext.as_slice())
                    .is_some_and(|rest| rest.ends_with(b"."))
            }))
            && !self
                .excluded
                .iter()
                .any(|word| path.windows(word.len()).any(|part| part == word))
    }

    fn filters(&self) -> bool {
        !self.excluded.is_empty() || !self.extensions.is_empty()
    }
}

/// Windows separators are accepted in what is typed; listed paths have `/`.
fn fold_word(word: &str) -> Vec<u8> {
    let mut folded = matcher::fold(word);
    for b in &mut folded {
        if *b == b'\\' {
            *b = b'/';
        }
    }
    folded
}

/// Whether every path matching `now` also matched `before`.
fn narrows(before: &[Vec<u8>], now: &[Vec<u8>]) -> bool {
    !before.is_empty()
        && before.len() <= now.len()
        && before
            .iter()
            .zip(now)
            .all(|(old, new)| new.starts_with(old))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reason {
    Recent,
    Changed,
    Nearby,
}

impl Reason {
    fn label(self) -> String {
        match self {
            Self::Recent => "recent",
            Self::Changed => "changed",
            Self::Nearby => "nearby",
        }
        .into()
    }
}

/// Context resolved against one index.
#[derive(Default)]
struct Boosts {
    rows: HashMap<u32, (i32, Reason)>,
    /// The open file's folder, folded, with its trailing slash.
    folder: Option<Vec<u8>>,
}

const NEARBY_BOOST: i32 = 20;
const CHANGED_BOOST: i32 = 35;

impl Boosts {
    fn of(&self, row: u32, path: &[u8]) -> (i32, Option<Reason>) {
        if let Some(&(boost, reason)) = self.rows.get(&row) {
            return (boost, Some(reason));
        }
        match &self.folder {
            Some(folder) if path.starts_with(folder) && !path[folder.len()..].contains(&b'/') => {
                (NEARBY_BOOST, Some(Reason::Nearby))
            }
            _ => (0, None),
        }
    }
}

impl FileIndex {
    pub fn new(revision: String, paths: &[String]) -> Self {
        let bytes = paths.iter().map(String::len).sum();
        let mut text = String::with_capacity(bytes);
        let mut folded = Vec::with_capacity(bytes);
        let mut rows = Vec::with_capacity(paths.len());
        for path in paths {
            // Offsets are 32-bit. Four gigabytes of path names is past every
            // cap upstream of here, and stopping beats wrapping.
            let Ok(start) = u32::try_from(text.len()) else {
                break;
            };
            let fold = matcher::fold(path);
            rows.push(Row {
                start,
                len: path.len() as u32,
                name: path.rfind('/').map_or(0, |i| i + 1) as u32,
                mask: matcher::mask(&fold),
            });
            text.push_str(path);
            folded.extend_from_slice(&fold);
        }
        let mut index = Self {
            revision,
            text,
            folded,
            sorted: (0..rows.len() as u32).collect(),
            rows,
            survivors: Mutex::new(None),
            vocabulary: OnceLock::new(),
        };
        let mut sorted = std::mem::take(&mut index.sorted);
        sorted.sort_unstable_by(|&a, &b| index.path(a).cmp(index.path(b)));
        index.sorted = sorted;
        index
    }

    pub fn file_count(&self) -> usize {
        self.rows.len()
    }

    fn span(&self, row: u32) -> std::ops::Range<usize> {
        let row = &self.rows[row as usize];
        row.start as usize..(row.start + row.len) as usize
    }

    fn path(&self, row: u32) -> &str {
        &self.text[self.span(row)]
    }

    fn hay(&self, row: u32) -> Hay<'_> {
        Hay {
            original: self.path(row).as_bytes(),
            folded: &self.folded[self.span(row)],
            name: self.rows[row as usize].name as usize,
        }
    }

    fn find(&self, path: &str) -> Option<u32> {
        self.sorted
            .binary_search_by(|&row| self.path(row).cmp(path))
            .ok()
            .map(|at| self.sorted[at])
    }

    fn boosts(&self, context: &PaletteContext) -> Boosts {
        let mut boosts = Boosts::default();
        for path in context.changed.iter().take(MAX_CONTEXT_PATHS) {
            if let Some(row) = self.find(path) {
                boosts.rows.insert(row, (CHANGED_BOOST, Reason::Changed));
            }
        }
        for (age, path) in context.recent.iter().take(MAX_CONTEXT_PATHS).enumerate() {
            if let Some(row) = self.find(path) {
                let boost = (MAX_CONTEXT_BOOST - age as i32).max(CHANGED_BOOST + 1);
                let held = boosts.rows.entry(row).or_insert((boost, Reason::Recent));
                if held.0 < boost {
                    *held = (boost, Reason::Recent);
                }
            }
        }
        if let Some(open) = &context.open_file {
            if let Some(row) = self.find(open) {
                // Already on screen: the least useful row to offer first.
                boosts.rows.insert(row, (0, Reason::Recent));
            }
            if let Some(slash) = open.rfind('/') {
                boosts.folder = Some(matcher::fold(&open[..=slash]));
            }
        }
        boosts
    }

    /// The rows in `candidates` matching `query`, scored; and with them every
    /// row the query's next letter could still match.
    fn scan(&self, query: &Query, boosts: &Boosts, candidates: &[u32]) -> (Vec<Ranked>, Vec<u32>) {
        let masks: u64 = query.words.iter().fold(0, |all, w| all | matcher::mask(w));
        let mut scratch = Scratch::new(&query.words);
        let mut ranked = Vec::new();
        let mut survivors = Vec::new();
        for &row in candidates {
            if masks & !self.rows[row as usize].mask != 0 {
                continue;
            }
            let hay = self.hay(row);
            if !query
                .words
                .iter()
                .all(|word| matcher::is_subsequence(word, hay.folded))
            {
                continue;
            }
            survivors.push(row);
            if query.filters() && !query.admits(hay.folded) {
                continue;
            }
            let mut sum = 0;
            let mut matched = true;
            let mut weakest = i32::MAX;
            for word in &query.words {
                match matcher::score_word(word, hay, &mut scratch, None) {
                    Some(score) => {
                        sum += score;
                        weakest = weakest.min(score);
                    }
                    None => {
                        matched = false;
                        break;
                    }
                }
            }
            if matched {
                ranked.push(Ranked {
                    score: sum - matcher::length_penalty(hay.folded.len())
                        + boosts.of(row, hay.folded).0,
                    row,
                    weakest,
                });
            }
        }
        (ranked, survivors)
    }

    /// Every match. `remember` keeps the survivors for the next keystroke,
    /// which continues what was typed and never a repaired spelling of it.
    fn rank(&self, query: &Query, boosts: &Boosts, remember: bool) -> Vec<Ranked> {
        let held = {
            let held = self
                .survivors
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            held.as_ref()
                .filter(|held| narrows(&held.words, &query.words))
                .map(|held| Arc::clone(&held.rows))
        };
        let candidates: &[u32] = held.as_deref().unwrap_or(&self.sorted);
        let threads = if candidates.len() < PARALLEL_FLOOR {
            1
        } else {
            std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get)
                .min(MAX_THREADS)
        };
        let (ranked, survivors) = if threads == 1 {
            self.scan(query, boosts, candidates)
        } else {
            // Plain threads, not rayon's pool: its workers run at utility
            // priority, and somebody is waiting on this answer.
            let parts = std::thread::scope(|scope| {
                let handles: Vec<_> = candidates
                    .chunks(candidates.len().div_ceil(threads))
                    .map(|part| scope.spawn(move || self.scan(query, boosts, part)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                    })
                    .collect::<Vec<_>>()
            });
            let mut all = (Vec::new(), Vec::new());
            for (ranked, survivors) in parts {
                all.0.extend(ranked);
                all.1.extend(survivors);
            }
            all
        };
        if remember && !query.words.is_empty() {
            *self
                .survivors
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Survivors {
                words: query.words.clone(),
                rows: Arc::new(survivors),
            });
        }
        ranked
    }

    /// The page of files answering `text`, best first.
    pub fn search(
        &self,
        text: &str,
        context: &PaletteContext,
        offset: usize,
        limit: usize,
    ) -> PaletteFileReport {
        let boosts = self.boosts(context);
        let query = Query::parse(text);
        let mut ranked = self.rank(&query, &boosts, true);
        // With only scattered letters to show, a repaired spelling that names
        // files outright goes first, and what the letters did match follows.
        let mut corrected = None;
        let surest = ranked.iter().map(|row| row.weakest).max().unwrap_or(0);
        if !query.words.is_empty() && surest < matcher::SURE_ABBREVIATION {
            let abbreviation = surest >= matcher::ABBREVIATION;
            if let Some(repaired) = self.repair(text, abbreviation) {
                let retry = Query::parse(&repaired);
                let mut found = self.rank(&retry, &boosts, false);
                found.retain(Ranked::whole);
                if !found.is_empty() {
                    let named: HashSet<u32> = found.iter().map(|row| row.row).collect();
                    ranked.retain(|row| !named.contains(&row.row));
                    ranked.append(&mut found);
                    corrected = Some((repaired, retry));
                }
            }
        }
        let total = ranked.len();
        let end = offset.saturating_add(limit.min(MAX_LIMIT)).min(total);
        // Rows are in path order, so an equal score falls back to that.
        let order = |a: &Ranked, b: &Ranked| {
            let key = |row: &Ranked| (corrected.is_some() && row.whole(), row.score);
            key(b)
                .cmp(&key(a))
                .then_with(|| self.path(a.row).cmp(self.path(b.row)))
        };
        if end > 0 && end < total {
            ranked.select_nth_unstable_by(end - 1, order);
            ranked.truncate(end);
        }
        ranked.sort_unstable_by(order);
        let count = query.words.len().max(1) as i32;
        let hits = ranked
            .get(offset.min(end)..end)
            .unwrap_or_default()
            .iter()
            .map(|ranked| {
                let row = ranked.row;
                let hay = self.hay(row);
                let mut at = Vec::new();
                let words = match &corrected {
                    Some((_, retry)) if ranked.whole() => &retry.words,
                    _ => &query.words,
                };
                let mut scratch = Scratch::new(words);
                for word in words {
                    matcher::score_word(word, hay, &mut scratch, Some(&mut at));
                }
                PaletteFileHit {
                    path: self.path(row).to_string(),
                    score: ranked.score / count,
                    positions: utf16_positions(self.path(row), &mut at),
                    reason: boosts.of(row, hay.folded).1.map(Reason::label),
                }
            })
            .collect();
        PaletteFileReport {
            hits,
            total,
            indexed: self.file_count(),
            corrected: corrected.map(|(repaired, _)| repaired),
            stale: false,
        }
    }

    /// `text` with its misspelt words replaced. Filters are left as typed.
    /// `strict` takes only a repair that is all but certain.
    fn repair(&self, text: &str, strict: bool) -> Option<String> {
        let vocabulary = self.vocabulary.get_or_init(|| {
            Vocabulary::new((0..self.file_count() as u32).map(|row| self.path(row)))
        });
        let mut changed = false;
        let words: Vec<String> = text
            .split_whitespace()
            .take(MAX_WORDS)
            .map(|word| {
                let filter =
                    word.starts_with(['!', '*']) || word.to_lowercase().starts_with("ext:");
                let folded = String::from_utf8(fold_word(word)).ok();
                match folded
                    .filter(|_| !filter)
                    .and_then(|word| vocabulary.repair(&word, strict))
                {
                    Some(repaired) => {
                        changed = true;
                        repaired
                    }
                    None => word.to_string(),
                }
            })
            .collect();
        changed.then(|| words.join(" "))
    }
}

#[derive(Clone, Copy)]
struct Ranked {
    /// The words' scores added up, less length, plus context. Not averaged
    /// here: over several words, context would then outweigh a word's tier.
    score: i32,
    row: u32,
    /// The score of the word that matched worst.
    weakest: i32,
}

impl Ranked {
    /// Every word was found in one piece, not as scattered letters.
    fn whole(&self) -> bool {
        self.weakest >= matcher::SCATTERED_CEILING
    }
}

/// Byte offsets to the UTF-16 offsets JavaScript slices by, one set per
/// matched character.
fn utf16_positions(path: &str, bytes: &mut Vec<usize>) -> Vec<u32> {
    bytes.sort_unstable();
    bytes.dedup();
    let mut out = Vec::with_capacity(bytes.len());
    let mut wanted = bytes.iter().copied().peekable();
    let mut unit = 0u32;
    for (start, c) in path.char_indices() {
        let end = start + c.len_utf8();
        let mut hit = false;
        while wanted.next_if(|&at| at < end).is_some() {
            hit = true;
        }
        let units = c.len_utf16() as u32;
        if hit {
            out.extend(unit..unit + units);
        }
        unit += units;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(paths: &[&str]) -> FileIndex {
        FileIndex::new(
            "r1".into(),
            &paths.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
        )
    }

    fn paths(report: &PaletteFileReport) -> Vec<&str> {
        report.hits.iter().map(|hit| hit.path.as_str()).collect()
    }

    fn find(index: &FileIndex, text: &str) -> Vec<String> {
        let report = index.search(text, &PaletteContext::default(), 0, 50);
        paths(&report).into_iter().map(String::from).collect()
    }

    const TREE: &[&str] = &[
        "README.md",
        "docs/COMMAND_PALETTE.md",
        "src/lib/components/CommandPalette.svelte",
        "src/lib/components/CommandPalette.test.ts",
        "src/lib/palette/model.ts",
        "src/lib/palette/search.ts",
        "src/lib/settings/model.ts",
    ];

    #[test]
    fn an_abbreviation_is_not_taken_for_a_misspelling() {
        let index = FileIndex::new(
            "1".into(),
            &[
                "README.md",
                "docs/remediation.md",
                "src/engine/git_reader.rs",
                "src/engine/nested_gitdir.rs",
            ]
            .map(String::from),
        );
        for (typed, path) in [
            ("gitrdr", "src/engine/git_reader.rs"),
            ("rdme", "README.md"),
            ("ngr", "src/engine/nested_gitdir.rs"),
        ] {
            let found = index.search(typed, &PaletteContext::default(), 0, 5);
            assert_eq!(found.corrected, None, "{typed}");
            assert_eq!(found.hits[0].path, path);
        }
    }

    #[test]
    fn a_slip_is_repaired_to_the_word_and_not_to_a_longer_one() {
        let mut paths = vec!["package.json".to_string()];
        paths.extend((0..20).map(|i| format!("packages/m{i}/index.js")));
        let index = FileIndex::new("1".into(), &paths);
        for typed in ["pakcage.json", "packgae.json", "pacage.json"] {
            let found = index.search(typed, &PaletteContext::default(), 0, 1);
            assert_eq!(found.corrected.as_deref(), Some("package.json"), "{typed}");
            assert_eq!(found.hits[0].path, "package.json", "{typed}");
        }
    }

    #[test]
    fn several_words_keep_context_under_what_was_typed() {
        let paths = ["src/lib/palette/model.ts", "src/lib/palette/models.ts"].map(String::from);
        let index = FileIndex::new("1".into(), &paths);
        let context = PaletteContext {
            recent: vec![paths[1].clone()],
            ..Default::default()
        };
        for query in ["model", "palette model", "src lib palette model"] {
            assert_eq!(index.search(query, &context, 0, 2).hits[0].path, paths[0]);
        }
    }

    #[test]
    fn the_first_hit_is_for_the_spelling_reported() {
        let paths = ["community-it/model.ts", "commits/xmodel.ts"].map(String::from);
        let found = FileIndex::new("1".into(), &paths).search(
            "model.ts comit",
            &PaletteContext::default(),
            0,
            1,
        );
        assert_eq!(found.corrected.as_deref(), Some("model.ts commits"));
        assert_eq!(
            (found.total, found.hits[0].path.as_str()),
            (2, "commits/xmodel.ts")
        );
    }

    #[test]
    fn a_repaired_spelling_comes_before_scattered_letters() {
        let index = FileIndex::new(
            "1".into(),
            &[
                "docs/community-it.md",
                "src/commit.rs",
                "src/commits/log.rs",
            ]
            .map(String::from),
        );
        let context = PaletteContext::default();
        let found = index.search("comit", &context, 0, 10);
        let paths: Vec<_> = found.hits.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(found.corrected.as_deref(), Some("commit"));
        assert_eq!(paths[0], "src/commit.rs");
        // What the letters did match is still there, once each, marked as typed.
        assert_eq!(found.total, 3);
        assert_eq!(found.hits[0].positions, [4, 5, 6, 7, 8, 9]);
        assert_eq!(paths[2], "docs/community-it.md");
        assert_eq!(found.hits[2].positions.len(), 5);
        // The next letter continues what was typed, not the repair.
        assert_eq!(
            index.search("comits", &context, 0, 10).hits[0].path,
            "src/commits/log.rs"
        );
        assert_eq!(index.search("communi", &context, 0, 10).corrected, None);
    }

    #[test]
    fn every_word_must_match_in_any_order() {
        let index = index(TREE);
        assert_eq!(find(&index, "model palette"), ["src/lib/palette/model.ts"]);
        assert_eq!(
            find(&index, "settings/model"),
            ["src/lib/settings/model.ts"]
        );
        assert_eq!(find(&index, "readme"), ["README.md"]);
        assert_eq!(
            find(&index, r"palette\model.ts"),
            ["src/lib/palette/model.ts"]
        );
        assert!(find(&index, "(a+)+$").is_empty());
    }

    #[test]
    fn filters_narrow_without_ranking() {
        let index = index(TREE);
        assert_eq!(
            find(&index, "commandpalette !test *.ts"),
            Vec::<String>::new()
        );
        assert_eq!(
            find(&index, "commandpalette ext:svelte"),
            ["src/lib/components/CommandPalette.svelte"]
        );
        assert_eq!(find(&index, "*.md !docs"), ["README.md"]);
        // Half-typed filters exclude nothing.
        assert_eq!(find(&index, "readme !"), ["README.md"]);
        assert_eq!(find(&index, "readme *."), ["README.md"]);
    }

    #[test]
    fn a_misspelling_is_repaired_only_when_nothing_matched() {
        let index = index(TREE);
        let ask = |text| index.search(text, &PaletteContext::default(), 0, 10);
        let fixed = ask("setitngs *.ts");
        assert_eq!(fixed.corrected.as_deref(), Some("settings *.ts"));
        assert_eq!(paths(&fixed), ["src/lib/settings/model.ts"]);
        assert_eq!(ask("settings").corrected, None);
        let nothing = ask("kubernetes");
        assert_eq!((nothing.total, nothing.corrected), (0, None));
    }

    #[test]
    fn context_orders_equals_but_never_beats_a_better_match() {
        let index = index(&["a/other_model.ts", "b/model.ts", "c/model.ts", "c/open.ts"]);
        let ask = |context: &PaletteContext| {
            let report = index.search("model.ts", context, 0, 10);
            (
                report
                    .hits
                    .iter()
                    .map(|h| h.path.clone())
                    .collect::<Vec<_>>(),
                report.hits[0].reason.clone(),
            )
        };
        assert_eq!(ask(&PaletteContext::default()).0[0], "b/model.ts");
        let nearby = PaletteContext {
            open_file: Some("c/open.ts".into()),
            ..Default::default()
        };
        assert_eq!(ask(&nearby).0[0], "c/model.ts");
        assert_eq!(ask(&nearby).1.as_deref(), Some("nearby"));
        let recent = PaletteContext {
            recent: vec!["a/other_model.ts".into()],
            changed: vec!["c/model.ts".into()],
            open_file: None,
        };
        let (order, reason) = ask(&recent);
        assert_eq!(order, ["c/model.ts", "b/model.ts", "a/other_model.ts"]);
        assert_eq!(reason.as_deref(), Some("changed"));
    }

    #[test]
    fn nothing_typed_offers_what_is_being_worked_on_and_still_pages_everything() {
        let index = index(TREE);
        let context = PaletteContext {
            open_file: Some("README.md".into()),
            recent: vec!["README.md".into(), "src/lib/palette/search.ts".into()],
            changed: vec!["docs/COMMAND_PALETTE.md".into(), "gone.ts".into()],
        };
        let report = index.search("  ", &context, 0, 2);
        assert_eq!(
            paths(&report),
            ["src/lib/palette/search.ts", "docs/COMMAND_PALETTE.md"]
        );
        assert_eq!(report.total, TREE.len());
        let mut all: Vec<String> = (0..4)
            .flat_map(|page| index.search("", &context, page * 2, 2).hits)
            .map(|hit| hit.path)
            .collect();
        all.sort();
        assert_eq!(all, TREE);
    }

    #[test]
    fn positions_are_utf16_offsets_of_whole_characters() {
        let index = index(&["😀/é日/Ünit.ts"]);
        let hit = &index.search("ünit", &PaletteContext::default(), 0, 1).hits[0];
        let units: Vec<u16> = hit.path.encode_utf16().collect();
        let picked: Vec<u16> = hit.positions.iter().map(|&i| units[i as usize]).collect();
        assert_eq!(String::from_utf16(&picked).unwrap(), "Ünit");
        let emoji = &index.search("😀", &PaletteContext::default(), 0, 1).hits[0];
        assert_eq!(emoji.positions, [0, 1]);
    }

    #[test]
    fn extreme_pages_and_empty_repositories_answer_empty() {
        let empty = index(&[]);
        assert_eq!(
            empty.search("a", &PaletteContext::default(), 0, 10).total,
            0
        );
        let index = index(TREE);
        for (offset, limit) in [(usize::MAX, usize::MAX), (7, 1), (0, 0), (100, 5)] {
            let report = index.search("", &PaletteContext::default(), offset, limit);
            assert!(report.hits.is_empty(), "{offset} {limit}");
            assert_eq!(report.total, TREE.len());
        }
    }

    /// A small deterministic generator, so a failure reproduces.
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    fn tree(rng: &mut Rng, count: usize) -> Vec<String> {
        const PARTS: &[&str] = &[
            "src", "lib", "Command", "palette", "git", "Reader", "store", "test", "é", "x1", "UI",
            "index",
        ];
        const JOIN: &[&str] = &["/", "", "_", "-", "."];
        let mut out: Vec<String> = (0..count)
            .map(|i| {
                let mut path = String::new();
                for _ in 0..2 + rng.below(6) {
                    path.push_str(PARTS[rng.below(PARTS.len())]);
                    path.push_str(JOIN[rng.below(JOIN.len())]);
                }
                format!("{path}{i}.ts")
            })
            .collect();
        out.sort();
        out
    }

    /// The narrowing cache and the thread split are speed only: an index that
    /// has answered any history of queries answers the next one exactly as a
    /// fresh, single-threaded reference that scores every path does.
    #[test]
    fn typing_history_never_changes_an_answer() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for count in [300, PARALLEL_FLOOR + 5_000] {
            let paths = tree(&mut rng, count);
            let warm = FileIndex::new("r".into(), &paths);
            let context = PaletteContext {
                open_file: Some(paths[7].clone()),
                recent: paths[20..30].to_vec(),
                changed: paths[25..60].to_vec(),
            };
            let letters: Vec<char> = "scpgrtexlé1/ !.-dmain".chars().collect();
            let mut typed = String::new();
            for step in 0..if count < 1000 { 1500 } else { 60 } {
                match rng.below(12) {
                    0 => typed.clear(),
                    1 | 2 => {
                        typed.pop();
                    }
                    _ => typed.push(letters[rng.below(letters.len())]),
                }
                let query = Query::parse(&typed);
                let boosts = warm.boosts(&context);
                let mut expected = Vec::new();
                let mut whole = false;
                let mut scratch = Scratch::new(&query.words);
                for row in 0..warm.file_count() as u32 {
                    let hay = warm.hay(row);
                    let scores: Option<Vec<i32>> = query
                        .words
                        .iter()
                        .map(|w| matcher::score_word(w, hay, &mut scratch, None))
                        .collect();
                    if let Some(scores) = scores.filter(|_| query.admits(hay.folded)) {
                        let score = scores.iter().sum::<i32>()
                            - matcher::length_penalty(hay.folded.len())
                            + boosts.of(row, hay.folded).0;
                        whole |= scores.iter().all(|&s| s >= matcher::SCATTERED_CEILING);
                        expected.push((std::cmp::Reverse(score), warm.path(row)));
                    }
                }
                expected.sort();
                let count = query.words.len().max(1) as i32;
                for (score, _) in &mut expected {
                    score.0 /= count;
                }
                let report = warm.search(&typed, &context, 0, 25);
                if report.corrected.is_some() {
                    // Only for a query no path has whole, and never at the
                    // cost of a row that matched as typed.
                    assert!(!whole, "step {step}: {typed:?}");
                    assert!(report.total >= expected.len(), "step {step}: {typed:?}");
                    continue;
                }
                assert_eq!(report.total, expected.len(), "step {step}: {typed:?}");
                let got: Vec<_> = report
                    .hits
                    .iter()
                    .map(|h| (std::cmp::Reverse(h.score), h.path.as_str()))
                    .collect();
                assert_eq!(got, expected[..got.len()], "step {step}: {typed:?}");
            }
        }
    }

    #[test]
    fn one_index_answers_many_threads_at_once() {
        let mut rng = Rng(42);
        let index = FileIndex::new("r".into(), &tree(&mut rng, 5_000));
        let queries = ["s", "sr", "src", "git", "gitr", "palette !test", "zzz", ""];
        let ask = |q: &str| index.search(q, &PaletteContext::default(), 0, 20);
        let expected: Vec<_> = queries.map(ask).into();
        std::thread::scope(|scope| {
            for shift in 0..8 {
                let (ask, expected, queries) = (&ask, &expected, &queries);
                scope.spawn(move || {
                    for i in 0..80 {
                        let i = (i * 3 + shift) % queries.len();
                        assert_eq!(ask(queries[i]), expected[i]);
                    }
                });
            }
        });
    }
}
