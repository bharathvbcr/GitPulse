//! Budgeted PR context slicing: diff hunks, touched symbol bodies, and
//! distance-ranked callers/callees packed into a single token budget.
//!
//! Built on [`crate::blast`] and [`crate::change`] so every honesty invariant
//! holds identically: unattributed lines, basis mismatches, merge commits, and
//! capped diffs are surfaced in `unattributed` and `unavailable` rather than
//! silently dropped.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use devmap_extract::model::LineIndex;
use serde::{Deserialize, Serialize};

use crate::blast::{blast_bounded, UnattributedChange};
use crate::blob::BlobReader;
use crate::budget::Budget;
use crate::change::{diff_hunks_between_with_program, DiffHunk};
use crate::{BlobIdentity, CodeGraph, GraphSymbol, Unavailable};

/// Default token budget for `devmap slice-pr`.
pub const DEFAULT_SLICE_BUDGET: u32 = 8_000;

/// Default maximum number of diff hunks considered for packing.
pub const DEFAULT_MAX_HUNKS: usize = 64;

/// Upper bound on `--max-hunks`.
pub const MAX_SLICE_HUNKS: usize = 4_096;

/// Token estimation divisor, matching `devmap_query::BYTES_PER_TOKEN`.
pub const BYTES_PER_TOKEN: u32 = 4;

/// Fixed metadata overhead per packed item (JSON keys, path, line numbers).
pub const ITEM_OVERHEAD_TOKENS: u32 = 8;

/// Conservative token estimate for `text` at [`BYTES_PER_TOKEN`] bytes/token.
pub fn estimate_tokens(text: &str) -> u32 {
    u32::try_from(text.len().div_ceil(BYTES_PER_TOKEN as usize)).unwrap_or(u32::MAX)
}

/// Token cost for a hunk item.
pub fn hunk_tokens(file_path: &str, patch: &str) -> u32 {
    estimate_tokens(file_path)
        .saturating_add(estimate_tokens(patch))
        .saturating_add(ITEM_OVERHEAD_TOKENS)
}

/// Token cost for a symbol or caller/callee item.
pub fn symbol_tokens(file_path: &str, qualified_name: &str, body: &str) -> u32 {
    estimate_tokens(file_path)
        .saturating_add(estimate_tokens(qualified_name))
        .saturating_add(estimate_tokens(body))
        .saturating_add(ITEM_OVERHEAD_TOKENS)
}

/// Caller-supplied limits for [`slice_pr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlicePrOptions {
    pub budget: u32,
    pub depth: u32,
    pub max_hunks: usize,
}

impl Default for SlicePrOptions {
    fn default() -> Self {
        Self {
            budget: DEFAULT_SLICE_BUDGET,
            depth: crate::DEFAULT_BLAST_DEPTH,
            max_hunks: DEFAULT_MAX_HUNKS,
        }
    }
}

/// One packed unified diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceHunk {
    pub file_path: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub deletion_only: bool,
    pub header: String,
    pub patch: String,
    pub tokens: u32,
}

/// One packed changed (seed) symbol body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceSymbol {
    pub qualified_name: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub changed_lines: u32,
    pub deletion_only: bool,
    pub body: String,
    pub tokens: u32,
}

/// One packed distance-ranked caller or callee symbol slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceContextSymbol {
    pub qualified_name: String,
    pub file_path: String,
    pub distance: u32,
    pub start_line: u32,
    pub end_line: u32,
    pub body: String,
    pub tokens: u32,
}

/// Complete budgeted PR review slice with explicit completeness accounting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlicePrReport {
    /// `<since>..<head_sha>`
    pub change: String,
    /// The indexed head commit SHA this slice was computed against.
    pub head_sha: String,
    pub budget: u32,
    pub depth: u32,
    pub max_hunks: usize,
    /// `"indexed"` when the diff and graph were read, `"unavailable"` on refusal.
    pub resolution: String,
    pub shown: usize,
    pub total: usize,
    pub hidden: usize,
    pub truncated: bool,
    pub tokens_used: u32,
    pub complete: bool,
    pub hunks: Vec<SliceHunk>,
    pub symbols: Vec<SliceSymbol>,
    pub callers: Vec<SliceContextSymbol>,
    pub callees: Vec<SliceContextSymbol>,
    pub unattributed: Vec<UnattributedChange>,
    pub unavailable: Vec<Unavailable>,
}

impl SlicePrReport {
    /// Recomputes `tokens` on every packed item and trims lowest-priority items
    /// (callees -> callers -> symbols -> hunks) if post-processing (such as
    /// control-character escaping) pushed `tokens_used` past `budget`.
    ///
    /// Preserves the invariants `tokens_used <= budget`,
    /// `shown + hidden == total`, and `truncated == (hidden > 0)`.
    pub fn enforce_budget_invariants(&mut self) {
        for h in &mut self.hunks {
            h.tokens = hunk_tokens(&h.file_path, &h.patch);
        }
        for s in &mut self.symbols {
            s.tokens = symbol_tokens(&s.file_path, &s.qualified_name, &s.body);
        }
        for c in &mut self.callers {
            c.tokens = symbol_tokens(&c.file_path, &c.qualified_name, &c.body);
        }
        for c in &mut self.callees {
            c.tokens = symbol_tokens(&c.file_path, &c.qualified_name, &c.body);
        }

        let current_tokens = |r: &Self| -> u32 {
            r.hunks
                .iter()
                .map(|x| x.tokens)
                .chain(r.symbols.iter().map(|x| x.tokens))
                .chain(r.callers.iter().map(|x| x.tokens))
                .chain(r.callees.iter().map(|x| x.tokens))
                .fold(0u32, u32::saturating_add)
        };

        while current_tokens(self) > self.budget {
            if self.callees.pop().is_some() {
                continue;
            }
            if self.callers.pop().is_some() {
                continue;
            }
            if self.symbols.pop().is_some() {
                continue;
            }
            if self.hunks.pop().is_some() {
                continue;
            }
            break;
        }

        self.tokens_used = current_tokens(self);
        self.shown =
            self.hunks.len() + self.symbols.len() + self.callers.len() + self.callees.len();
        if self.total < self.shown {
            self.total = self.shown;
        }
        self.hidden = self.total - self.shown;
        self.truncated = self.hidden > 0;
        self.complete =
            self.unavailable.is_empty() && self.unattributed.is_empty() && !self.truncated;
    }
}

struct LoadedFile {
    identity: BlobIdentity,
    text: String,
    lines: LineIndex,
    symbols: HashMap<String, GraphSymbol>,
    spans_basis: BlobIdentity,
}

struct FileCache<'a, G: CodeGraph> {
    graph: &'a G,
    blobs: &'a BlobReader,
    until: &'a str,
    files: HashMap<String, Result<LoadedFile, String>>,
    reported_files: BTreeSet<String>,
    unavailable: Vec<Unavailable>,
}

impl<'a, G: CodeGraph> FileCache<'a, G> {
    fn new(graph: &'a G, blobs: &'a BlobReader, until: &'a str) -> Self {
        Self {
            graph,
            blobs,
            until,
            files: HashMap::new(),
            reported_files: BTreeSet::new(),
            unavailable: Vec::new(),
        }
    }

    fn into_unavailable(self) -> Vec<Unavailable> {
        self.unavailable
    }

    fn symbol_body(&mut self, file_path: &str, qualified_name: &str) -> Option<(u32, u32, String)> {
        if !self.files.contains_key(file_path) {
            let loaded = self.load_file(file_path);
            self.files.insert(file_path.to_string(), loaded);
        }
        let file = match self.files.get(file_path)? {
            Ok(file) => file,
            Err(reason) => {
                if self.reported_files.insert(file_path.to_string()) {
                    self.unavailable.push(Unavailable::ChangeUnreadable {
                        reason: format!("could not load source for `{file_path}`: {reason}"),
                    });
                }
                return None;
            }
        };
        if !file.spans_basis.comparable_with(&file.identity) {
            if self.reported_files.insert(file_path.to_string()) {
                self.unavailable.push(Unavailable::BlobMismatch {
                    path: file_path.to_string(),
                    spans_taken_against: file.spans_basis.describe(),
                    lines_built_from: file.identity.describe(),
                });
            }
            return None;
        }
        let Some(sym) = file.symbols.get(qualified_name) else {
            self.unavailable.push(Unavailable::ChangeUnreadable {
                reason: format!(
                    "symbol `{qualified_name}` missing from indexed spans of `{file_path}`"
                ),
            });
            return None;
        };
        let start = sym.span_start.min(file.text.len());
        let end = sym.span_end.min(file.text.len());
        if start >= end || !file.text.is_char_boundary(start) || !file.text.is_char_boundary(end) {
            self.unavailable.push(Unavailable::ChangeUnreadable {
                reason: format!(
                    "symbol `{qualified_name}` in `{file_path}` has invalid byte span {start}..{end}"
                ),
            });
            return None;
        }
        let body = file.text[start..end].to_string();
        let start_line = file.lines.line_at(start);
        let end_line = file.lines.line_at(end.saturating_sub(1)).max(start_line);
        Some((start_line, end_line, body))
    }

    fn load_file(&self, file_path: &str) -> Result<LoadedFile, String> {
        let (syms, spans_basis) = self.graph.symbols_in(file_path);
        if syms.is_empty() {
            return Err("no indexed symbols in file".to_string());
        }
        let resolved = self
            .blobs
            .read(self.until, file_path)
            .map_err(|err| format!("{err:?}"))?;
        let text = resolved.content;
        let lines = LineIndex::new(&text);
        let mut symbols = HashMap::with_capacity(syms.len());
        for s in syms {
            symbols.insert(s.qualified_name.clone(), s);
        }
        Ok(LoadedFile {
            identity: resolved.identity,
            text,
            lines,
            symbols,
            spans_basis,
        })
    }
}

/// Compute a budgeted PR context slice over `since..until` against `graph`.
pub fn slice_pr<G: CodeGraph>(
    repo: &Path,
    graph: &G,
    since: &str,
    until: &str,
    opts: SlicePrOptions,
) -> SlicePrReport {
    slice_pr_with_program(std::ffi::OsStr::new("git"), repo, graph, since, until, opts)
}

#[doc(hidden)]
pub fn slice_pr_with_program<G: CodeGraph>(
    program: &std::ffi::OsStr,
    repo: &Path,
    graph: &G,
    since: &str,
    until: &str,
    opts: SlicePrOptions,
) -> SlicePrReport {
    let _config = dc_proc::config_scope();
    let blast = blast_bounded(
        program,
        repo,
        graph,
        since,
        until,
        opts.depth,
        &Budget::default(),
    );
    let mut unavailable = blast.unavailable;
    let unattributed = blast.unattributed;
    let change_unreadable = unavailable
        .iter()
        .any(|u| matches!(u, Unavailable::ChangeUnreadable { .. }));

    let raw_hunks: Vec<DiffHunk> = if change_unreadable {
        Vec::new()
    } else {
        match diff_hunks_between_with_program(program, repo, since, until) {
            Ok(hunks) => hunks,
            Err(refusal) => {
                unavailable.push(Unavailable::ChangeUnreadable {
                    reason: refusal.describe(),
                });
                Vec::new()
            }
        }
    };

    if unavailable
        .iter()
        .any(|u| matches!(u, Unavailable::ChangeUnreadable { .. }))
    {
        return SlicePrReport {
            change: blast.change,
            head_sha: until.to_string(),
            budget: opts.budget,
            depth: opts.depth,
            max_hunks: opts.max_hunks,
            resolution: "unavailable".to_string(),
            shown: 0,
            total: 0,
            hidden: 0,
            truncated: false,
            tokens_used: 0,
            complete: false,
            hunks: Vec::new(),
            symbols: Vec::new(),
            callers: Vec::new(),
            callees: Vec::new(),
            unattributed,
            unavailable,
        };
    }

    let local;
    let blobs = match graph.blob_reader() {
        Some(reader) if reader.reads(program, repo) => reader,
        _ => {
            local = BlobReader::new(program, repo);
            &local
        }
    };
    let mut cache = FileCache::new(graph, blobs, until);

    // Candidate 1: Diff hunks (respecting max_hunks; excess hunks still count in total/hidden).
    let total_hunks = raw_hunks.len();
    let candidate_hunks: Vec<SliceHunk> = raw_hunks
        .into_iter()
        .take(opts.max_hunks)
        .map(|h| {
            let tokens = hunk_tokens(&h.file_path, &h.patch);
            SliceHunk {
                file_path: h.file_path,
                old_start: h.old_start,
                old_lines: h.old_lines,
                new_start: h.new_start,
                new_lines: h.new_lines,
                deletion_only: h.deletion_only,
                header: h.header,
                patch: h.patch,
                tokens,
            }
        })
        .collect();
    let dropped_by_max_hunks = total_hunks.saturating_sub(candidate_hunks.len());

    // Candidate 2: Changed seed symbol bodies.
    let mut seed_names: BTreeSet<String> = BTreeSet::new();
    let mut candidate_symbols: Vec<SliceSymbol> = Vec::new();
    for seed in &blast.seeds {
        seed_names.insert(seed.qualified_name.clone());
        if let Some((start_line, end_line, body)) =
            cache.symbol_body(&seed.file_path, &seed.qualified_name)
        {
            let tokens = symbol_tokens(&seed.file_path, &seed.qualified_name, &body);
            candidate_symbols.push(SliceSymbol {
                qualified_name: seed.qualified_name.clone(),
                file_path: seed.file_path.clone(),
                start_line,
                end_line,
                changed_lines: seed.changed_lines,
                deletion_only: seed.deletion_only,
                body,
                tokens,
            });
        }
    }

    // Candidate 3a: Distance-ranked callers (from blast.impacted).
    let mut caller_names: BTreeSet<String> = BTreeSet::new();
    let mut candidate_callers: Vec<SliceContextSymbol> = Vec::new();
    for imp in &blast.impacted {
        if seed_names.contains(&imp.qualified_name) {
            continue;
        }
        if !caller_names.insert(imp.qualified_name.clone()) {
            continue;
        }
        if let Some((start_line, end_line, body)) =
            cache.symbol_body(&imp.file_path, &imp.qualified_name)
        {
            let tokens = symbol_tokens(&imp.file_path, &imp.qualified_name, &body);
            candidate_callers.push(SliceContextSymbol {
                qualified_name: imp.qualified_name.clone(),
                file_path: imp.file_path.clone(),
                distance: imp.distance,
                start_line,
                end_line,
                body,
                tokens,
            });
        }
    }

    // Candidate 3b: Distance-ranked callees (outbound cone from seeds).
    let mut callee_best: BTreeMap<String, (u32, String)> = BTreeMap::new();
    for seed in &blast.seeds {
        let (cone_entries, _cone_incomplete) = graph.cone(&seed.qualified_name, opts.depth);
        for entry in cone_entries {
            if entry.distance == 0
                || seed_names.contains(&entry.qualified_name)
                || caller_names.contains(&entry.qualified_name)
            {
                continue;
            }
            callee_best
                .entry(entry.qualified_name)
                .and_modify(|(dist, _)| {
                    if entry.distance < *dist {
                        *dist = entry.distance;
                    }
                })
                .or_insert((entry.distance, entry.file_path));
        }
    }
    let mut candidate_callees: Vec<SliceContextSymbol> = Vec::new();
    for (qname, (distance, file_path)) in callee_best {
        if let Some((start_line, end_line, body)) = cache.symbol_body(&file_path, &qname) {
            let tokens = symbol_tokens(&file_path, &qname, &body);
            candidate_callees.push(SliceContextSymbol {
                qualified_name: qname,
                file_path,
                distance,
                start_line,
                end_line,
                body,
                tokens,
            });
        }
    }
    candidate_callees.sort_by(|a, b| {
        a.distance
            .cmp(&b.distance)
            .then(a.file_path.cmp(&b.file_path))
            .then(a.qualified_name.cmp(&b.qualified_name))
    });
    unavailable.extend(cache.into_unavailable());

    // Interleave callers and callees by distance band (callers before callees at same distance).
    #[derive(Clone)]
    enum ContextItem {
        Caller(SliceContextSymbol),
        Callee(SliceContextSymbol),
    }
    let mut context_queue: Vec<(u32, u8, String, String, ContextItem)> =
        Vec::with_capacity(candidate_callers.len() + candidate_callees.len());
    for c in candidate_callers {
        context_queue.push((
            c.distance,
            0,
            c.file_path.clone(),
            c.qualified_name.clone(),
            ContextItem::Caller(c),
        ));
    }
    for c in candidate_callees {
        context_queue.push((
            c.distance,
            1,
            c.file_path.clone(),
            c.qualified_name.clone(),
            ContextItem::Callee(c),
        ));
    }
    context_queue.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(&b.3))
    });

    let total = dropped_by_max_hunks
        + candidate_hunks.len()
        + candidate_symbols.len()
        + context_queue.len();

    let mut tokens_used: u32 = 0;
    let mut hunks = Vec::new();
    let mut symbols = Vec::new();
    let mut callers = Vec::new();
    let mut callees = Vec::new();

    // Priority 1: Changed diff hunks.
    for hunk in candidate_hunks {
        if tokens_used.saturating_add(hunk.tokens) <= opts.budget {
            tokens_used = tokens_used.saturating_add(hunk.tokens);
            hunks.push(hunk);
        }
    }

    // Priority 2: Changed seed symbol bodies.
    for sym in candidate_symbols {
        if tokens_used.saturating_add(sym.tokens) <= opts.budget {
            tokens_used = tokens_used.saturating_add(sym.tokens);
            symbols.push(sym);
        }
    }

    // Priority 3: Distance-ranked callers and callees.
    for (_, _, _, _, item) in context_queue {
        match item {
            ContextItem::Caller(c) => {
                if tokens_used.saturating_add(c.tokens) <= opts.budget {
                    tokens_used = tokens_used.saturating_add(c.tokens);
                    callers.push(c);
                }
            }
            ContextItem::Callee(c) => {
                if tokens_used.saturating_add(c.tokens) <= opts.budget {
                    tokens_used = tokens_used.saturating_add(c.tokens);
                    callees.push(c);
                }
            }
        }
    }

    let shown = hunks.len() + symbols.len() + callers.len() + callees.len();
    let hidden = total.saturating_sub(shown);
    let truncated = hidden > 0;
    let complete = unavailable.is_empty() && unattributed.is_empty() && !truncated;

    SlicePrReport {
        change: blast.change,
        head_sha: until.to_string(),
        budget: opts.budget,
        depth: opts.depth,
        max_hunks: opts.max_hunks,
        resolution: "indexed".to_string(),
        shown,
        total,
        hidden,
        truncated,
        tokens_used,
        complete,
        hunks,
        symbols,
        callers,
        callees,
        unattributed,
        unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blast::AffectedTestFile;
    use crate::ConeEntry;
    use std::process::Command;

    struct TestGraph {
        by_file: HashMap<String, (Vec<GraphSymbol>, BlobIdentity)>,
        callers: Vec<ConeEntry>,
        callees: Vec<ConeEntry>,
    }

    impl CodeGraph for TestGraph {
        fn symbols_in(&self, file: &str) -> (Vec<GraphSymbol>, BlobIdentity) {
            self.by_file
                .get(file)
                .cloned()
                .unwrap_or_else(|| (Vec::new(), BlobIdentity::Unknown))
        }

        fn cone(&self, _symbol: &str, _depth: u32) -> (Vec<ConeEntry>, crate::WalkCompleteness) {
            (self.callees.clone(), crate::WalkCompleteness::Complete)
        }

        fn impacted(
            &self,
            _seeds: &[String],
            _depth: u32,
        ) -> (Vec<ConeEntry>, crate::WalkCompleteness) {
            (self.callers.clone(), crate::WalkCompleteness::Complete)
        }

        fn affected_tests(
            &self,
            _seeds: &[String],
            _depth: u32,
        ) -> (Vec<AffectedTestFile>, crate::WalkCompleteness) {
            (Vec::new(), crate::WalkCompleteness::Complete)
        }

        fn resolve_symptom(&self, _symptom: &str) -> Vec<String> {
            Vec::new()
        }
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn slice_pr_packs_in_priority_order_and_respects_budget() {
        let tmp =
            std::env::temp_dir().join(format!("dc-regress-slice-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();

        git(&tmp, &["init", "--quiet"]);
        let v1 = "fn helper() -> i32 {\n    1\n}\n\nfn target() -> i32 {\n    helper()\n}\n\nfn caller() -> i32 {\n    target()\n}\n";
        std::fs::write(tmp.join("src/lib.rs"), v1).unwrap();
        git(&tmp, &["add", "."]);
        git(&tmp, &["commit", "--quiet", "-m", "init"]);
        let base = git(&tmp, &["rev-parse", "HEAD"]);

        let v2 = "fn helper() -> i32 {\n    1\n}\n\nfn target() -> i32 {\n    helper() + 41\n}\n\nfn caller() -> i32 {\n    target()\n}\n";
        std::fs::write(tmp.join("src/lib.rs"), v2).unwrap();
        git(&tmp, &["add", "."]);
        git(&tmp, &["commit", "--quiet", "-m", "change target"]);
        let head = git(&tmp, &["rev-parse", "HEAD"]);

        let blob_id = git(&tmp, &["rev-parse", &format!("{head}:src/lib.rs")]);
        let helper_start = v2.find("fn helper").unwrap();
        let helper_end = v2.find("\n\nfn target").unwrap();
        let target_start = v2.find("fn target").unwrap();
        let target_end = v2.find("\n\nfn caller").unwrap();
        let caller_start = v2.find("fn caller").unwrap();
        let caller_end = v2.len();

        let mut by_file = HashMap::new();
        by_file.insert(
            "src/lib.rs".to_string(),
            (
                vec![
                    GraphSymbol {
                        qualified_name: "src/lib.rs::helper".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        span_start: helper_start,
                        span_end: helper_end,
                        body_exact: None,
                    },
                    GraphSymbol {
                        qualified_name: "src/lib.rs::target".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        span_start: target_start,
                        span_end: target_end,
                        body_exact: None,
                    },
                    GraphSymbol {
                        qualified_name: "src/lib.rs::caller".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        span_start: caller_start,
                        span_end: caller_end,
                        body_exact: None,
                    },
                ],
                BlobIdentity::Blob(blob_id),
            ),
        );

        let graph = TestGraph {
            by_file,
            callers: vec![ConeEntry {
                qualified_name: "src/lib.rs::caller".to_string(),
                file_path: "src/lib.rs".to_string(),
                distance: 1,
                confidence: 1.0,
            }],
            callees: vec![ConeEntry {
                qualified_name: "src/lib.rs::helper".to_string(),
                file_path: "src/lib.rs".to_string(),
                distance: 1,
                confidence: 1.0,
            }],
        };

        // Generous budget: everything fits.
        let full = slice_pr(
            &tmp,
            &graph,
            &base,
            &head,
            SlicePrOptions {
                budget: 8_000,
                depth: 3,
                max_hunks: 64,
            },
        );
        assert_eq!(full.head_sha, head);
        assert_eq!(full.shown + full.hidden, full.total);
        assert_eq!(full.hidden, 0);
        assert!(!full.truncated);
        assert!(full.tokens_used <= 8_000);
        assert_eq!(full.hunks.len(), 1);
        assert_eq!(full.symbols.len(), 1);
        assert_eq!(full.callers.len(), 1);
        assert_eq!(full.callees.len(), 1);
        assert!(full.symbols[0].body.contains("helper() + 41"));

        // Tight budget: only priority hunk fits, remainder hidden & truncated.
        let hunk_cost = full.hunks[0].tokens;
        let tight = slice_pr(
            &tmp,
            &graph,
            &base,
            &head,
            SlicePrOptions {
                budget: hunk_cost,
                depth: 3,
                max_hunks: 64,
            },
        );
        assert!(tight.tokens_used <= hunk_cost);
        assert_eq!(tight.hunks.len(), 1);
        assert_eq!(tight.symbols.len(), 0);
        assert_eq!(tight.shown + tight.hidden, tight.total);
        assert!(tight.truncated);
        assert!(!tight.complete);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
