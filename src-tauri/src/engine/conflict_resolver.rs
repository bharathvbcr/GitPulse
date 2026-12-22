// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic two-tier conflict resolver for the batched land queue.
//!
//! Operates strictly on local Git blobs and the local DevMap SQLite store with
//! zero network calls, zero AI model invocations, and zero working-tree or
//! index mutations. Every resolution path fails closed on ambiguity, syntax
//! errors, missing or stale DevMap spans, overlapping edits, or conflict marker
//! remnants.
//!
//! - **Tier 1 (Mechanical file classes)**:
//!   - Contiguous additive import blocks (`.rs`, `.ts`/`.tsx`/`.js`/`.jsx`/`.mjs`/`.cjs`, `.py`, `.go`).
//!   - Key-disjoint structured manifests (`.json`, `.toml`).
//!   - Additive non-overlapping lockfiles (`Cargo.lock`, `package-lock.json`, `yarn.lock`).
//! - **Tier 2 (DevMap symbol-disjoint source files)**:
//!   - Queries DevMap [`devmap_extract::model::Span`] ranges (including nested
//!     members inside containers such as `impl`, `class`, and `mod`) for the
//!     base file and verifies exact `content_hash` parity via
//!     [`devmap_extract::source_identity`].
//!   - Confirms `ours` and `theirs` edit strictly disjoint symbols with no
//!     ancestor-descendant relationship (optionally combined with an additive
//!     import block or distinct appended top-level symbol declarations) with no
//!     container header, shared signature, or inter-member preamble edits.
//!   - Synthesizes the merged text and verifies it is marker-free via
//!     [`crate::diff::conflict::ConflictResolver::validate_marker_free`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use devmap_extract::model::Span;
use serde::{Deserialize, Serialize};

use crate::diff::conflict::ConflictResolver;
use crate::engine::land_proposals::{
    ConflictFileKey, FileResolutionVerdict, ResolutionOrigin, MAX_PROPOSAL_FILE_BYTES,
};

const DEFAULT_MARKER_SIZE: usize = 7;

/// Strict wall-clock budget for on-demand local `devmap` CLI base extraction
/// when historical `file_payloads` misses.
const BASE_EXTRACT_FALLBACK_DEADLINE: Duration = Duration::from_secs(5);

#[cfg(test)]
thread_local! {
    static TEST_FALLBACK_DEADLINE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// Shortens the extraction deadline on this thread, for tests outside this module.
#[cfg(test)]
pub(crate) fn set_test_fallback_deadline(deadline: Option<Duration>) {
    TEST_FALLBACK_DEADLINE.with(|slot| slot.set(deadline));
}

fn base_extract_fallback_deadline() -> Duration {
    #[cfg(test)]
    if let Some(deadline) = TEST_FALLBACK_DEADLINE.with(std::cell::Cell::get) {
        return deadline;
    }
    BASE_EXTRACT_FALLBACK_DEADLINE
}

/// Time left for on-demand `devmap` extraction across a set of files.
///
/// Each extraction has its own deadline, but a landing can name hundreds of
/// conflicted files, and its result waits for all of them. Once the shared time
/// is used, further files that would need an extraction stay unresolved; Tier 1
/// and spans already in the DevMap store still work.
#[derive(Debug)]
pub struct DevMapFallbackBudget {
    remaining: Duration,
}

impl DevMapFallbackBudget {
    /// One file resolved on its own: a single extraction deadline.
    pub fn single_file() -> Self {
        Self {
            remaining: base_extract_fallback_deadline(),
        }
    }

    /// Every conflicted file of one landing or parked proposal together: two
    /// extraction deadlines (10 s).
    pub fn per_landing() -> Self {
        Self {
            remaining: base_extract_fallback_deadline() * 2,
        }
    }

    /// Nothing left: only Tier 1 and spans already in the store.
    #[cfg(test)]
    pub(crate) fn exhausted() -> Self {
        Self {
            remaining: Duration::ZERO,
        }
    }

    /// Runs `extract` with the time it may take and charges what it used.
    fn spend<T>(
        &mut self,
        extract: impl FnOnce(Duration) -> Result<T, Tier2Failure>,
    ) -> Result<T, Tier2Failure> {
        if self.remaining.is_zero() {
            return Err(Tier2Failure::DevMapCliFailed(
                "the time allowed for on-demand devmap extraction was used by earlier files".into(),
            ));
        }
        let started = Instant::now();
        let out = extract(self.remaining.min(base_extract_fallback_deadline()));
        self.remaining = self.remaining.saturating_sub(started.elapsed());
        out
    }
}

/// Which deterministic tier resolved a conflicted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionTier {
    Tier1Imports,
    Tier1ManifestJson,
    Tier1ManifestToml,
    Tier1Lockfile,
    Tier2DevMapSymbolDisjoint,
}

/// Result of attempting deterministic conflict resolution on a single file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeterministicResolution {
    pub verdict: FileResolutionVerdict,
    pub tier: Option<ResolutionTier>,
}

/// Attempts deterministic Tier 1 then Tier 2 conflict resolution for one file.
///
/// Always fails closed by returning `FileResolutionVerdict::unresolved` if the
/// file is binary, exceeds [`MAX_PROPOSAL_FILE_BYTES`], has incompatible Git
/// modes or missing stages (delete/modify), fails syntax/parse checks, lacks
/// fresh DevMap spans, has overlapping edits, or still contains conflict
/// markers after synthesis.
pub fn resolve_conflict_file(
    repo: &Path,
    key: &ConflictFileKey,
    base_bytes: Option<&[u8]>,
    ours_bytes: Option<&[u8]>,
    theirs_bytes: Option<&[u8]>,
) -> DeterministicResolution {
    resolve_conflict_file_with_reason(repo, key, base_bytes, ours_bytes, theirs_bytes).0
}

/// [`resolve_conflict_file`] for one file of a set that shares `budget`.
pub fn resolve_conflict_file_within(
    repo: &Path,
    key: &ConflictFileKey,
    base_bytes: Option<&[u8]>,
    ours_bytes: Option<&[u8]>,
    theirs_bytes: Option<&[u8]>,
    budget: &mut DevMapFallbackBudget,
) -> DeterministicResolution {
    resolve_with_budget(repo, key, base_bytes, ours_bytes, theirs_bytes, budget).0
}

/// Same deterministic Tier 1 -> Tier 2 resolution as [`resolve_conflict_file`],
/// plus a human-readable fail-closed reason when the file cannot be resolved
/// deterministically.
pub fn resolve_conflict_file_with_reason(
    repo: &Path,
    key: &ConflictFileKey,
    base_bytes: Option<&[u8]>,
    ours_bytes: Option<&[u8]>,
    theirs_bytes: Option<&[u8]>,
) -> (DeterministicResolution, Option<String>) {
    resolve_with_budget(
        repo,
        key,
        base_bytes,
        ours_bytes,
        theirs_bytes,
        &mut DevMapFallbackBudget::single_file(),
    )
}

fn resolve_with_budget(
    repo: &Path,
    key: &ConflictFileKey,
    base_bytes: Option<&[u8]>,
    ours_bytes: Option<&[u8]>,
    theirs_bytes: Option<&[u8]>,
    budget: &mut DevMapFallbackBudget,
) -> (DeterministicResolution, Option<String>) {
    let unresolved = |reason: &str| {
        (
            DeterministicResolution {
                verdict: FileResolutionVerdict::unresolved(key.clone(), ResolutionOrigin::Rule),
                tier: None,
            },
            Some(reason.to_string()),
        )
    };

    // Fail closed on missing 3-way stages (delete/modify or add/add without base)
    // or non-regular/divergent Git modes (symlinks, submodules, mode conflicts).
    let (Some(base_raw), Some(ours_raw), Some(theirs_raw)) = (base_bytes, ours_bytes, theirs_bytes)
    else {
        return unresolved("Missing 3-way merge stages (delete/modify or add/add conflict)");
    };
    if key.base_oid.is_empty() || key.ours_oid.is_empty() || key.theirs_oid.is_empty() {
        return unresolved("Missing Git object IDs for one or more 3-way stages");
    }
    if !matches!(key.ours_mode.as_str(), "100644" | "100755")
        || key.ours_mode != key.theirs_mode
        || (!key.base_mode.is_empty() && key.base_mode != key.ours_mode)
    {
        return unresolved("Non-regular or divergent Git file modes require manual resolution");
    }
    if base_raw.len() > MAX_PROPOSAL_FILE_BYTES
        || ours_raw.len() > MAX_PROPOSAL_FILE_BYTES
        || theirs_raw.len() > MAX_PROPOSAL_FILE_BYTES
    {
        return unresolved("File exceeds deterministic resolution size limit");
    }
    if base_raw.contains(&0) || ours_raw.contains(&0) || theirs_raw.contains(&0) {
        return unresolved("Binary file cannot be deterministically auto-resolved");
    }
    let (Ok(base), Ok(ours), Ok(theirs)) = (
        std::str::from_utf8(base_raw),
        std::str::from_utf8(ours_raw),
        std::str::from_utf8(theirs_raw),
    ) else {
        return unresolved("Non-UTF-8 file cannot be deterministically auto-resolved");
    };

    let resolved = match try_tier1(key, base, ours, theirs) {
        Some(res) => Ok(res),
        None => try_tier2_devmap(repo, &key.path, base, ours, theirs, budget),
    };

    let (merged, tier) = match resolved {
        Ok(res) => res,
        Err(Tier2Failure::DevMapCliFailed(detail)) => {
            return unresolved(&format!("Tier 2 DevMap CLI fallback failed: {detail}"));
        }
        Err(Tier2Failure::InvalidOrStaleSpans(detail)) => {
            return unresolved(&format!("Tier 2 DevMap symbol spans unavailable: {detail}"));
        }
        Err(Tier2Failure::NotIndexable | Tier2Failure::OverlappingOrAmbiguous) => {
            return unresolved(
                "Overlapping or ambiguous edits (not eligible for Tier 1 mechanical or Tier 2 symbol-disjoint merge)",
            );
        }
    };

    if merged.len() > MAX_PROPOSAL_FILE_BYTES {
        return unresolved("Merged output exceeds deterministic resolution size limit");
    }
    if ConflictResolver::validate_marker_free(&merged, DEFAULT_MARKER_SIZE).is_err() {
        return unresolved("Synthesized output still contains conflict markers");
    }

    (
        DeterministicResolution {
            verdict: FileResolutionVerdict::resolved_by_rule(
                key.clone(),
                Some(key.ours_mode.clone()),
                Some(merged.into_bytes()),
            ),
            tier: Some(tier),
        },
        None,
    )
}

fn try_tier1(
    key: &ConflictFileKey,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Option<(String, ResolutionTier)> {
    let file_name = Path::new(&key.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();

    // Tier 1c: Lockfiles first (before generic .json/.toml so package-lock.json
    // and Cargo.lock get dedicated lockfile handling).
    if let Some(merged) = try_resolve_lockfile(file_name, base, ours, theirs) {
        return Some((merged, ResolutionTier::Tier1Lockfile));
    }

    // Tier 1b: Structured JSON and TOML manifests.
    let ext = Path::new(&key.path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "json" => {
            return try_resolve_json_manifest(base, ours, theirs)
                .map(|m| (m, ResolutionTier::Tier1ManifestJson));
        }
        "toml" => {
            return try_resolve_toml_manifest(base, ours, theirs)
                .map(|m| (m, ResolutionTier::Tier1ManifestToml));
        }
        _ => {}
    }

    // Tier 1a: Pure additive import block conflicts.
    if let Some(lang) = ImportLanguage::from_ext(&ext) {
        if let Some(merged) = try_resolve_pure_import_conflict(lang, base, ours, theirs) {
            return Some((merged, ResolutionTier::Tier1Imports));
        }
    }

    None
}

// ── Tier 1a: Contiguous Additive Import Blocks ───────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportLanguage {
    Rust,
    JsTs,
    Python,
    Go,
}

impl ImportLanguage {
    fn from_ext(ext: &str) -> Option<Self> {
        match ext {
            "rs" => Some(Self::Rust),
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some(Self::JsTs),
            "py" => Some(Self::Python),
            "go" => Some(Self::Go),
            _ => None,
        }
    }
}

fn detect_eol(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn split_lines_lossless(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().collect()
}

fn is_single_line_import(lang: ImportLanguage, trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    match lang {
        ImportLanguage::Rust => {
            let is_use = trimmed.starts_with("use ")
                || trimmed.starts_with("pub use ")
                || trimmed.starts_with("pub(crate) use ")
                || trimmed.starts_with("pub(super) use ");
            if !is_use || !trimmed.ends_with(';') {
                return false;
            }
            // Reject unbalanced braces/parens (multi-line use blocks).
            balanced_delimiters(trimmed)
        }
        ImportLanguage::JsTs => {
            if !trimmed.starts_with("import ") {
                return false;
            }
            // Reject multi-line `import {` without closing `}` on the same line.
            if trimmed.contains('{') && !trimmed.contains('}') {
                return false;
            }
            balanced_delimiters(trimmed)
        }
        ImportLanguage::Python => {
            let is_imp = trimmed.starts_with("import ") || trimmed.starts_with("from ");
            if !is_imp || trimmed.ends_with('\\') || trimmed.ends_with('(') {
                return false;
            }
            balanced_delimiters(trimmed)
        }
        ImportLanguage::Go => {
            trimmed.starts_with("import \"") && trimmed.ends_with('"')
                || (trimmed.starts_with("import ")
                    && !trimmed.contains('(')
                    && trimmed.ends_with('"'))
        }
    }
}

/// Whether moving this import can change what the program does. The merged
/// block is sorted, so a block holding one of these is left as it is.
fn import_order_matters(lang: ImportLanguage, trimmed: &str) -> bool {
    match lang {
        // `import './polyfill';` runs a module for its side effects.
        ImportLanguage::JsTs => !trimmed.contains(" from "),
        // Must stay the first statement of the file.
        ImportLanguage::Python => trimmed.starts_with("from __future__ "),
        ImportLanguage::Rust | ImportLanguage::Go => false,
    }
}

fn balanced_delimiters(s: &str) -> bool {
    let mut brace = 0i32;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if (in_single || in_double) && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if in_single || in_double {
            continue;
        }
        match ch {
            '{' => brace += 1,
            '}' => {
                brace -= 1;
                if brace < 0 {
                    return false;
                }
            }
            '(' => paren += 1,
            ')' => {
                paren -= 1;
                if paren < 0 {
                    return false;
                }
            }
            '[' => bracket += 1,
            ']' => {
                bracket -= 1;
                if bracket < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    !in_single && !in_double && brace == 0 && paren == 0 && bracket == 0
}

fn is_preamble_line(lang: ImportLanguage, trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    match lang {
        ImportLanguage::Rust => {
            trimmed.starts_with("//") || trimmed.starts_with("#![") || trimmed.starts_with("/*")
        }
        ImportLanguage::JsTs => {
            trimmed.starts_with("//")
                || trimmed.starts_with("/*")
                || trimmed == "'use strict';"
                || trimmed == "\"use strict\";"
        }
        ImportLanguage::Python => trimmed.starts_with('#'),
        ImportLanguage::Go => trimmed.starts_with("//") || trimmed.starts_with("package "),
    }
}

/// Locates the contiguous import section `(start_line, end_line_exclusive)` in `lines`.
/// For Go `import ( ... )` blocks, returns `go_grouped = true` and the inner range.
struct ImportSection {
    start_line: usize,
    end_line: usize,
    go_grouped: bool,
    entries: Vec<String>,
}

fn find_import_section(lang: ImportLanguage, lines: &[&str]) -> Option<ImportSection> {
    let mut i = 0;
    while i < lines.len() && is_preamble_line(lang, lines[i].trim()) {
        i += 1;
    }
    if i >= lines.len() {
        return None;
    }

    // Handle Go grouped `import (\n ... \n)`.
    if lang == ImportLanguage::Go && lines[i].trim() == "import (" {
        let start_line = i + 1;
        let mut j = start_line;
        let mut entries = Vec::new();
        while j < lines.len() {
            let t = lines[j].trim();
            if t == ")" {
                return Some(ImportSection {
                    start_line,
                    end_line: j,
                    go_grouped: true,
                    entries,
                });
            }
            if t.is_empty() {
                j += 1;
                continue;
            }
            if !t.ends_with('"') || t.starts_with("//") {
                return None;
            }
            entries.push(lines[j].to_string());
            j += 1;
        }
        return None;
    }

    if !is_single_line_import(lang, lines[i].trim()) {
        return None;
    }
    let start_line = i;
    let mut entries = Vec::new();
    let mut last_import_end = i;
    while i < lines.len() {
        let t = lines[i].trim();
        if t.is_empty() {
            // Allow blank lines between import groups only if followed by more imports.
            let mut lookahead = i + 1;
            while lookahead < lines.len() && lines[lookahead].trim().is_empty() {
                lookahead += 1;
            }
            if lookahead < lines.len() && is_single_line_import(lang, lines[lookahead].trim()) {
                i = lookahead;
                continue;
            }
            break;
        }
        if !is_single_line_import(lang, t) {
            // If we hit a malformed/multi-line import right after imports, fail closed.
            if looks_like_import_start(lang, t) {
                return None;
            }
            break;
        }
        entries.push(lines[i].to_string());
        i += 1;
        last_import_end = i;
    }

    if entries.is_empty() {
        return None;
    }
    Some(ImportSection {
        start_line,
        end_line: last_import_end,
        go_grouped: false,
        entries,
    })
}

fn looks_like_import_start(lang: ImportLanguage, trimmed: &str) -> bool {
    match lang {
        ImportLanguage::Rust => {
            trimmed.starts_with("use ")
                || trimmed.starts_with("pub use ")
                || trimmed.starts_with("pub(crate) use ")
                || trimmed.starts_with("pub(super) use ")
        }
        ImportLanguage::JsTs => trimmed.starts_with("import "),
        ImportLanguage::Python => trimmed.starts_with("import ") || trimmed.starts_with("from "),
        ImportLanguage::Go => trimmed.starts_with("import "),
    }
}

/// Merges strictly additive import sections from `base`, `ours`, `theirs`.
/// Returns `(merged_import_lines, base_end_line, ours_end_line, theirs_end_line)`
/// iff the preamble before imports is identical across all three versions and
/// both sides only add imports (preserving every base import).
fn merge_import_header(
    lang: ImportLanguage,
    base_lines: &[&str],
    ours_lines: &[&str],
    theirs_lines: &[&str],
) -> Option<(Vec<String>, usize, usize, usize)> {
    let b_sec = find_import_section(lang, base_lines)?;
    let o_sec = find_import_section(lang, ours_lines)?;
    let t_sec = find_import_section(lang, theirs_lines)?;

    if b_sec.go_grouped != o_sec.go_grouped || b_sec.go_grouped != t_sec.go_grouped {
        return None;
    }
    if b_sec.start_line != o_sec.start_line || b_sec.start_line != t_sec.start_line {
        return None;
    }
    // Preamble before import block must be byte-for-byte identical.
    if base_lines[..b_sec.start_line] != ours_lines[..o_sec.start_line]
        || base_lines[..b_sec.start_line] != theirs_lines[..t_sec.start_line]
    {
        return None;
    }

    if [&b_sec, &o_sec, &t_sec].iter().any(|section| {
        section
            .entries
            .iter()
            .any(|entry| import_order_matters(lang, entry.trim()))
    }) {
        return None;
    }

    let base_set: BTreeSet<&str> = b_sec.entries.iter().map(String::as_str).collect();
    let ours_set: BTreeSet<&str> = o_sec.entries.iter().map(String::as_str).collect();
    let theirs_set: BTreeSet<&str> = t_sec.entries.iter().map(String::as_str).collect();

    // Strictly additive: neither side may delete or rewrite an existing base import.
    if !base_set.is_subset(&ours_set) || !base_set.is_subset(&theirs_set) {
        return None;
    }

    let mut merged: BTreeSet<String> = BTreeSet::new();
    for entry in b_sec
        .entries
        .iter()
        .chain(o_sec.entries.iter())
        .chain(t_sec.entries.iter())
    {
        merged.insert(entry.clone());
    }

    let mut header_lines: Vec<String> = base_lines[..b_sec.start_line]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    header_lines.extend(merged);

    Some((header_lines, b_sec.end_line, o_sec.end_line, t_sec.end_line))
}

fn try_resolve_pure_import_conflict(
    lang: ImportLanguage,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Option<String> {
    let eol = detect_eol(base);
    let trailing_newline = base.ends_with('\n');
    let base_lines = split_lines_lossless(base);
    let ours_lines = split_lines_lossless(ours);
    let theirs_lines = split_lines_lossless(theirs);

    let (mut out_lines, b_end, o_end, t_end) =
        merge_import_header(lang, &base_lines, &ours_lines, &theirs_lines)?;

    // For pure Tier 1 import resolution, everything after the import block must be identical.
    if base_lines[b_end..] != ours_lines[o_end..] || base_lines[b_end..] != theirs_lines[t_end..] {
        return None;
    }

    out_lines.extend(base_lines[b_end..].iter().map(|s| (*s).to_string()));
    let mut joined = out_lines.join(eol);
    if trailing_newline && !joined.is_empty() {
        joined.push_str(eol);
    }
    Some(joined)
}

// ── Tier 1b: Structured JSON & TOML Manifests ────────────────────────────────

/// A JSON value that keeps object keys in document order.
///
/// `serde_json::Map` sorts its keys (this crate does not enable
/// `preserve_order`), and a merge that reorders keys changes meaning where the
/// first match wins, as in the conditional `exports` of a `package.json`.
#[derive(Debug, Clone, PartialEq)]
enum OrderedJson {
    Scalar(serde_json::Value),
    Array(Vec<OrderedJson>),
    Object(Vec<(String, OrderedJson)>),
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;

        impl<'de> serde::de::Visitor<'de> for OrderedVisitor {
            type Value = OrderedJson;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value without duplicate keys")
            }
            fn visit_unit<E>(self) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Scalar(serde_json::Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Scalar(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Scalar(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Scalar(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Scalar(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<OrderedJson, E> {
                Ok(OrderedJson::Scalar(v.into()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<OrderedJson, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(OrderedJson::Array(items))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<OrderedJson, A::Error> {
                let mut seen = HashSet::new();
                let mut entries = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, OrderedJson>()? {
                    if !seen.insert(key.clone()) {
                        return Err(serde::de::Error::custom("duplicate object key"));
                    }
                    entries.push((key, value));
                }
                Ok(OrderedJson::Object(entries))
            }
        }

        deserializer.deserialize_any(OrderedVisitor)
    }
}

impl Serialize for OrderedJson {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Scalar(value) => value.serialize(serializer),
            Self::Array(items) => serializer.collect_seq(items),
            Self::Object(entries) => serializer.collect_map(entries.iter().map(|(k, v)| (k, v))),
        }
    }
}

fn try_resolve_json_manifest(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let parse = |text: &str| serde_json::from_str::<OrderedJson>(text).ok();
    let (base_val, ours_val, theirs_val) = (parse(base)?, parse(ours)?, parse(theirs)?);

    if [&base_val, &ours_val, &theirs_val]
        .iter()
        .any(|value| !matches!(value, OrderedJson::Object(_)))
    {
        return None;
    }

    let merged = merge_json_value(&base_val, &ours_val, &theirs_val, false)?;
    let mut out = serde_json::to_string_pretty(&merged).ok()?;
    if base.ends_with('\n') {
        out.push_str(detect_eol(base));
    }
    Some(out)
}

/// `order_matters` is set inside an object whose first matching key wins.
fn merge_json_value(
    base: &OrderedJson,
    ours: &OrderedJson,
    theirs: &OrderedJson,
    order_matters: bool,
) -> Option<OrderedJson> {
    if ours == theirs {
        return Some(ours.clone());
    }
    if ours == base {
        return Some(theirs.clone());
    }
    if theirs == base {
        return Some(ours.clone());
    }

    let (OrderedJson::Object(b), OrderedJson::Object(o), OrderedJson::Object(t)) =
        (base, ours, theirs)
    else {
        return None;
    };
    let index = |entries: &'_ [(String, OrderedJson)]| -> BTreeMap<String, usize> {
        entries
            .iter()
            .enumerate()
            .map(|(at, (key, _))| (key.clone(), at))
            .collect()
    };
    let (b_index, o_index, t_index) = (index(b), index(o), index(t));

    let mut merged = Vec::new();
    for key in merged_key_order(b, o, t, order_matters)? {
        let b = b_index.get(key).map(|&at| &b[at].1);
        let o = o_index.get(key).map(|&at| &o[at].1);
        let t = t_index.get(key).map(|&at| &t[at].1);
        let value = match (b, o, t) {
            // Identical on both sides.
            (_, Some(ov), Some(tv)) if ov == tv => Some(ov.clone()),
            (_, None, None) => None,
            // Only ours changed (added, updated, or deleted).
            (bv, ov, tv) if tv == bv => ov.cloned(),
            // Only theirs changed (added, updated, or deleted).
            (bv, ov, tv) if ov == bv => tv.cloned(),
            // Both modified an existing nested object -> recurse.
            (Some(bv), Some(ov), Some(tv)) => Some(merge_json_value(
                bv,
                ov,
                tv,
                order_matters || matches!(key, "exports" | "imports" | "typesVersions"),
            )?),
            // Conflicting edits on the same key -> fail closed.
            _ => return None,
        };
        merged.extend(value.map(|value| (key.to_string(), value)));
    }

    Some(OrderedJson::Object(merged))
}

/// The keys of `ours` and `theirs` in one order that keeps each side's own.
///
/// Keys both sides have follow the side that moved them. A key only one side
/// has stays behind the shared key it followed there. `None` when both sides
/// moved shared keys differently, or, where order matters, when both put a key
/// in the same place and nothing says which comes first.
fn merged_key_order<'a>(
    base: &[(String, OrderedJson)],
    ours: &'a [(String, OrderedJson)],
    theirs: &'a [(String, OrderedJson)],
    order_matters: bool,
) -> Option<Vec<&'a str>> {
    fn keys(side: &[(String, OrderedJson)]) -> impl Iterator<Item = &str> {
        side.iter().map(|(key, _)| key.as_str())
    }
    let in_ours: HashSet<&str> = keys(ours).collect();
    let shared: HashSet<&str> = keys(theirs).filter(|key| in_ours.contains(key)).collect();
    let shared_order = |side: &'a [(String, OrderedJson)]| -> Vec<&'a str> {
        keys(side).filter(|key| shared.contains(key)).collect()
    };
    let (ours_order, theirs_order) = (shared_order(ours), shared_order(theirs));
    let spine = if ours_order == theirs_order {
        ours_order
    } else {
        let base_order: Vec<&str> = keys(base).filter(|key| shared.contains(key)).collect();
        if base_order == theirs_order {
            ours_order
        } else if base_order == ours_order {
            theirs_order
        } else {
            return None;
        }
    };

    let own_keys = |side: &'a [(String, OrderedJson)]| {
        let mut after: BTreeMap<Option<&'a str>, Vec<&'a str>> = BTreeMap::new();
        let mut previous = None;
        for key in keys(side) {
            if shared.contains(key) {
                previous = Some(key);
            } else {
                after.entry(previous).or_default().push(key);
            }
        }
        after
    };
    let (ours_own, theirs_own) = (own_keys(ours), own_keys(theirs));
    if order_matters && ours_own.keys().any(|at| theirs_own.contains_key(at)) {
        return None;
    }

    let mut order = Vec::with_capacity(ours.len() + theirs.len());
    for at in std::iter::once(None).chain(spine.into_iter().map(Some)) {
        order.extend(at);
        order.extend(ours_own.get(&at).into_iter().flatten());
        order.extend(theirs_own.get(&at).into_iter().flatten());
    }
    Some(order)
}

fn toml_value_eq(a: &toml_edit::Value, b: &toml_edit::Value) -> bool {
    use toml_edit::Value;
    match (a, b) {
        (Value::String(sa), Value::String(sb)) => sa.value() == sb.value(),
        (Value::Integer(ia), Value::Integer(ib)) => ia.value() == ib.value(),
        (Value::Float(fa), Value::Float(fb)) => fa.value().to_bits() == fb.value().to_bits(),
        (Value::Boolean(ba), Value::Boolean(bb)) => ba.value() == bb.value(),
        (Value::Datetime(da), Value::Datetime(db)) => da.value() == db.value(),
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len()
                && aa
                    .iter()
                    .zip(ab.iter())
                    .all(|(va, vb)| toml_value_eq(va, vb))
        }
        (Value::InlineTable(ta), Value::InlineTable(tb)) => toml_inline_table_eq(ta, tb),
        _ => false,
    }
}

fn toml_inline_table_eq(a: &toml_edit::InlineTable, b: &toml_edit::InlineTable) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, va)| b.get(k).is_some_and(|vb| toml_value_eq(va, vb)))
}

fn toml_table_eq(a: &toml_edit::Table, b: &toml_edit::Table) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, va)| b.get(k).is_some_and(|vb| toml_item_eq(va, vb)))
}

fn toml_aot_eq(a: &toml_edit::ArrayOfTables, b: &toml_edit::ArrayOfTables) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(ta, tb)| toml_table_eq(ta, tb))
}

fn toml_item_eq(a: &toml_edit::Item, b: &toml_edit::Item) -> bool {
    use toml_edit::Item;
    match (a, b) {
        (Item::None, Item::None) => true,
        (Item::Value(va), Item::Value(vb)) => toml_value_eq(va, vb),
        (Item::Table(ta), Item::Table(tb)) => toml_table_eq(ta, tb),
        (Item::ArrayOfTables(aa), Item::ArrayOfTables(ab)) => toml_aot_eq(aa, ab),
        _ => false,
    }
}

fn toml_opt_item_eq(a: Option<&toml_edit::Item>, b: Option<&toml_edit::Item>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ia), Some(ib)) => toml_item_eq(ia, ib),
        _ => false,
    }
}

fn toml_opt_value_eq(a: Option<&toml_edit::Value>, b: Option<&toml_edit::Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(va), Some(vb)) => toml_value_eq(va, vb),
        _ => false,
    }
}

fn copy_table_entry(key: &str, src: &toml_edit::Table, dst: &mut toml_edit::Table) {
    let Some(item) = src.get(key) else {
        dst.remove(key);
        return;
    };
    if let Some(slot) = dst.get_mut(key) {
        *slot = item.clone();
    } else {
        dst.insert(key, item.clone());
        if let (Some(src_key), Some(mut dst_key)) = (src.key(key), dst.key_mut(key)) {
            *dst_key.leaf_decor_mut() = src_key.leaf_decor().clone();
            *dst_key.dotted_decor_mut() = src_key.dotted_decor().clone();
        }
    }
}

fn copy_inline_table_entry(
    key: &str,
    src: &toml_edit::InlineTable,
    dst: &mut toml_edit::InlineTable,
) {
    let Some(val) = src.get(key) else {
        dst.remove(key);
        return;
    };
    if let Some(slot) = dst.get_mut(key) {
        *slot = val.clone();
    } else {
        dst.insert(key, val.clone());
        if let (Some(src_key), Some(mut dst_key)) = (src.key(key), dst.key_mut(key)) {
            *dst_key.leaf_decor_mut() = src_key.leaf_decor().clone();
            *dst_key.dotted_decor_mut() = src_key.dotted_decor().clone();
        }
    }
}

fn merge_toml_inline_table(
    base: &toml_edit::InlineTable,
    ours: &toml_edit::InlineTable,
    theirs: &toml_edit::InlineTable,
    merged: &mut toml_edit::InlineTable,
) -> Option<()> {
    let mut keys: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (k, _) in base.iter().chain(ours.iter()).chain(theirs.iter()) {
        if seen.insert(k.to_string()) {
            keys.push(k.to_string());
        }
    }

    for key in keys {
        let bv = base.get(&key);
        let ov = ours.get(&key);
        let tv = theirs.get(&key);
        match (bv, ov, tv) {
            (Some(b), Some(o), Some(t)) if toml_value_eq(o, b) && toml_value_eq(t, b) => {}
            (_, Some(o), Some(t)) if toml_value_eq(o, t) => {
                if !bv.is_some_and(|b| toml_value_eq(o, b)) {
                    copy_inline_table_entry(&key, ours, merged);
                }
            }
            (_, None, None) => {
                merged.remove(&key);
            }
            (b, o, t) if toml_opt_value_eq(t, b) => {
                if o.is_some() {
                    copy_inline_table_entry(&key, ours, merged);
                } else {
                    merged.remove(&key);
                }
            }
            (b, o, t) if toml_opt_value_eq(o, b) => {
                if t.is_some() {
                    copy_inline_table_entry(&key, theirs, merged);
                } else {
                    merged.remove(&key);
                }
            }
            (
                Some(toml_edit::Value::InlineTable(bt)),
                Some(toml_edit::Value::InlineTable(ot)),
                Some(toml_edit::Value::InlineTable(tt)),
            ) => {
                let mt = merged.get_mut(&key)?.as_inline_table_mut()?;
                merge_toml_inline_table(bt, ot, tt, mt)?;
            }
            _ => return None,
        }
    }

    Some(())
}

fn merge_toml_array_of_tables(
    base: &toml_edit::ArrayOfTables,
    ours: &toml_edit::ArrayOfTables,
    theirs: &toml_edit::ArrayOfTables,
    merged: &mut toml_edit::ArrayOfTables,
) -> Option<()> {
    // Deletions or truncations while the other side also changed the array fail closed.
    if ours.len() < base.len() || theirs.len() < base.len() {
        return None;
    }

    for i in 0..base.len() {
        let bt = base.get(i)?;
        let ot = ours.get(i)?;
        let tt = theirs.get(i)?;
        if toml_table_eq(ot, bt) && toml_table_eq(tt, bt) {
            continue;
        }
        if toml_table_eq(ot, tt) || toml_table_eq(tt, bt) {
            *merged.get_mut(i)? = ot.clone();
        } else if toml_table_eq(ot, bt) {
            *merged.get_mut(i)? = tt.clone();
        } else {
            // Both branches mutated the same [[table]] entry differently -> fail closed.
            return None;
        }
    }

    let ours_extra: Vec<&toml_edit::Table> = ours.iter().skip(base.len()).collect();
    let theirs_extra: Vec<&toml_edit::Table> = theirs.iter().skip(base.len()).collect();

    if ours_extra.is_empty() {
        for t in theirs_extra {
            merged.push(t.clone());
        }
        return Some(());
    }
    if theirs_extra.is_empty() {
        for t in ours_extra {
            merged.push(t.clone());
        }
        return Some(());
    }

    // Both sides appended identical sequences -> deduplicate.
    if ours_extra.len() == theirs_extra.len()
        && ours_extra
            .iter()
            .zip(theirs_extra.iter())
            .all(|(o, t)| toml_table_eq(o, t))
    {
        for t in ours_extra {
            merged.push(t.clone());
        }
        return Some(());
    }

    // Both sides appended different entries: allow only if every appended entry
    // carries a unique string `name` key distinct from base and the other side.
    let mut seen_names: HashSet<String> = base
        .iter()
        .filter_map(|t| t.get("name").and_then(toml_edit::Item::as_str))
        .map(str::to_string)
        .collect();
    for t in ours_extra.iter().chain(theirs_extra.iter()) {
        let name = t.get("name").and_then(toml_edit::Item::as_str)?;
        if !seen_names.insert(name.to_string()) {
            return None;
        }
    }
    for t in ours_extra.into_iter().chain(theirs_extra) {
        merged.push(t.clone());
    }
    Some(())
}

fn merge_toml_table(
    base: &toml_edit::Table,
    ours: &toml_edit::Table,
    theirs: &toml_edit::Table,
    merged: &mut toml_edit::Table,
) -> Option<()> {
    let mut keys: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (k, _) in base.iter().chain(ours.iter()).chain(theirs.iter()) {
        if seen.insert(k.to_string()) {
            keys.push(k.to_string());
        }
    }

    for key in keys {
        let bv = base.get(&key);
        let ov = ours.get(&key);
        let tv = theirs.get(&key);
        match (bv, ov, tv) {
            (Some(b), Some(o), Some(t)) if toml_item_eq(o, b) && toml_item_eq(t, b) => {}
            (_, Some(o), Some(t)) if toml_item_eq(o, t) => {
                if !bv.is_some_and(|b| toml_item_eq(o, b)) {
                    copy_table_entry(&key, ours, merged);
                }
            }
            (_, None, None) => {
                merged.remove(&key);
            }
            (b, o, t) if toml_opt_item_eq(t, b) => {
                if o.is_some() {
                    copy_table_entry(&key, ours, merged);
                } else {
                    merged.remove(&key);
                }
            }
            (b, o, t) if toml_opt_item_eq(o, b) => {
                if t.is_some() {
                    copy_table_entry(&key, theirs, merged);
                } else {
                    merged.remove(&key);
                }
            }
            (
                Some(toml_edit::Item::Table(bt)),
                Some(toml_edit::Item::Table(ot)),
                Some(toml_edit::Item::Table(tt)),
            ) => {
                let mt = merged.get_mut(&key)?.as_table_mut()?;
                merge_toml_table(bt, ot, tt, mt)?;
            }
            (None, Some(toml_edit::Item::Table(ot)), Some(toml_edit::Item::Table(tt))) => {
                let empty = toml_edit::Table::new();
                let mut mt = ot.clone();
                merge_toml_table(&empty, ot, tt, &mut mt)?;
                merged.insert(&key, toml_edit::Item::Table(mt));
                if let (Some(src_key), Some(mut dst_key)) = (ours.key(&key), merged.key_mut(&key)) {
                    *dst_key.leaf_decor_mut() = src_key.leaf_decor().clone();
                    *dst_key.dotted_decor_mut() = src_key.dotted_decor().clone();
                }
            }
            (
                Some(toml_edit::Item::Value(toml_edit::Value::InlineTable(bt))),
                Some(toml_edit::Item::Value(toml_edit::Value::InlineTable(ot))),
                Some(toml_edit::Item::Value(toml_edit::Value::InlineTable(tt))),
            ) => {
                let mt = merged
                    .get_mut(&key)?
                    .as_value_mut()?
                    .as_inline_table_mut()?;
                merge_toml_inline_table(bt, ot, tt, mt)?;
            }
            (
                Some(toml_edit::Item::ArrayOfTables(ba)),
                Some(toml_edit::Item::ArrayOfTables(oa)),
                Some(toml_edit::Item::ArrayOfTables(ta)),
            ) => {
                let ma = merged.get_mut(&key)?.as_array_of_tables_mut()?;
                merge_toml_array_of_tables(ba, oa, ta, ma)?;
            }
            // Conflicting edits on the same key -> fail closed.
            _ => return None,
        }
    }

    Some(())
}

fn try_resolve_toml_manifest(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let base_doc = base.parse::<toml_edit::DocumentMut>().ok()?;
    let ours_doc = ours.parse::<toml_edit::DocumentMut>().ok()?;
    let theirs_doc = theirs.parse::<toml_edit::DocumentMut>().ok()?;

    let mut merged = base_doc.clone();
    merge_toml_table(
        base_doc.as_table(),
        ours_doc.as_table(),
        theirs_doc.as_table(),
        merged.as_table_mut(),
    )?;

    let rendered = merged.to_string();
    // Verify the rendered output re-parses cleanly.
    rendered.parse::<toml_edit::DocumentMut>().ok()?;
    Some(rendered)
}

// ── Tier 1c: Lockfiles ───────────────────────────────────────────────────────

fn try_resolve_lockfile(file_name: &str, base: &str, ours: &str, theirs: &str) -> Option<String> {
    match file_name {
        "Cargo.lock" => try_resolve_cargo_lock(base, ours, theirs),
        "package-lock.json" => try_resolve_json_manifest(base, ours, theirs),
        "yarn.lock" => try_resolve_stanza_lockfile(base, ours, theirs),
        _ => None,
    }
}

type CargoLockPackages = BTreeMap<(String, String), String>;

fn parse_cargo_lock(text: &str) -> Option<(String, CargoLockPackages)> {
    let marker = "[[package]]";
    let first_idx = text.find(marker)?;
    let header = text[..first_idx].trim_end().to_string();
    let rest = &text[first_idx..];

    let mut packages: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut starts: Vec<usize> = Vec::new();
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        if line.trim() == marker {
            starts.push(offset);
        }
        offset += line.len();
    }
    if starts.is_empty() {
        return None;
    }

    for (idx, &start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(rest.len());
        let stanza = rest[start..end].trim().to_string();
        let mut name = None;
        let mut version = None;
        for line in stanza.lines() {
            let trimmed = line.trim();
            if let Some(v) = trimmed.strip_prefix("name = ") {
                name = Some(v.trim_matches('"').to_string());
            } else if let Some(v) = trimmed.strip_prefix("version = ") {
                version = Some(v.trim_matches('"').to_string());
            }
        }
        let key = (name?, version?);
        if packages.contains_key(&key) {
            return None;
        }
        packages.insert(key, stanza);
    }

    Some((header, packages))
}

/// One package both sides changed: resolved only when each of them did nothing
/// but add entries to its `dependencies`, as two branches adding a crate do.
fn merge_cargo_lock_dependencies(
    base: &str,
    ours: &str,
    theirs: &str,
    eol: &str,
) -> Option<String> {
    /// The lines before the list, its entries, and the lines after it.
    fn split(stanza: &str) -> Option<(Vec<&str>, BTreeSet<&str>, Vec<&str>)> {
        let lines: Vec<&str> = stanza.lines().collect();
        let Some(start) = lines.iter().position(|l| l.trim() == "dependencies = [") else {
            return Some((lines, BTreeSet::new(), Vec::new()));
        };
        let end = start + lines[start..].iter().position(|l| l.trim() == "]")?;
        Some((
            lines[..start].to_vec(),
            lines[start + 1..end].iter().copied().collect(),
            lines[end + 1..].to_vec(),
        ))
    }
    let (before, base_deps, after) = split(base)?;
    let (ours_before, ours_deps, ours_after) = split(ours)?;
    let (theirs_before, theirs_deps, theirs_after) = split(theirs)?;
    if before != ours_before
        || before != theirs_before
        || after != ours_after
        || after != theirs_after
        || !base_deps.is_subset(&ours_deps)
        || !base_deps.is_subset(&theirs_deps)
    {
        return None;
    }

    let mut lines = before;
    lines.push("dependencies = [");
    lines.extend(ours_deps.union(&theirs_deps));
    lines.push("]");
    lines.extend(after);
    Some(lines.join(eol))
}

fn try_resolve_cargo_lock(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let (b_hdr, b_pkgs) = parse_cargo_lock(base)?;
    let (o_hdr, o_pkgs) = parse_cargo_lock(ours)?;
    let (t_hdr, t_pkgs) = parse_cargo_lock(theirs)?;

    let header = if o_hdr == t_hdr || t_hdr == b_hdr {
        o_hdr
    } else if o_hdr == b_hdr {
        t_hdr
    } else {
        return None;
    };

    let mut all_keys: BTreeSet<(String, String)> = BTreeSet::new();
    for k in b_pkgs.keys().chain(o_pkgs.keys()).chain(t_pkgs.keys()) {
        all_keys.insert(k.clone());
    }

    let mut merged: Vec<String> = Vec::new();
    for k in all_keys {
        let b = b_pkgs.get(&k);
        let o = o_pkgs.get(&k);
        let t = t_pkgs.get(&k);
        match (b, o, t) {
            (_, Some(ov), Some(tv)) if ov == tv => merged.push(ov.clone()),
            (_, None, None) => {}
            (bv, ov, tv) if tv == bv => {
                if let Some(v) = ov {
                    merged.push(v.clone());
                }
            }
            (bv, ov, tv) if ov == bv => {
                if let Some(v) = tv {
                    merged.push(v.clone());
                }
            }
            // Both sides changed the same package.
            (Some(bv), Some(ov), Some(tv)) => {
                merged.push(merge_cargo_lock_dependencies(bv, ov, tv, detect_eol(base))?);
            }
            _ => return None,
        }
    }

    let eol = detect_eol(base);
    let sep = format!("{eol}{eol}");
    let mut out = String::new();
    if !header.is_empty() {
        out.push_str(&header);
        out.push_str(&sep);
    }
    out.push_str(&merged.join(&sep));
    if base.ends_with('\n') && !out.is_empty() {
        out.push_str(eol);
    }
    Some(out)
}

fn parse_stanza_lockfile(text: &str) -> Option<(String, BTreeMap<String, String>)> {
    let normalized = text.replace("\r\n", "\n");
    let mut chunks = normalized.split("\n\n");
    let mut header_parts: Vec<String> = Vec::new();
    let mut stanzas: BTreeMap<String, String> = BTreeMap::new();

    for chunk in chunks.by_ref() {
        let trimmed = chunk.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.lines().all(|l| l.trim_start().starts_with('#')) && stanzas.is_empty() {
            header_parts.push(trimmed.to_string());
            continue;
        }
        let first_line = trimmed.lines().next()?.trim();
        if !first_line.ends_with(':') {
            return None;
        }
        if stanzas.contains_key(first_line) {
            return None;
        }
        stanzas.insert(first_line.to_string(), trimmed.to_string());
    }

    if stanzas.is_empty() {
        return None;
    }
    Some((header_parts.join("\n\n"), stanzas))
}

fn try_resolve_stanza_lockfile(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let (b_hdr, b_map) = parse_stanza_lockfile(base)?;
    let (o_hdr, o_map) = parse_stanza_lockfile(ours)?;
    let (t_hdr, t_map) = parse_stanza_lockfile(theirs)?;

    if b_hdr != o_hdr || b_hdr != t_hdr {
        return None;
    }

    let mut all_keys: BTreeSet<String> = BTreeSet::new();
    for k in b_map.keys().chain(o_map.keys()).chain(t_map.keys()) {
        all_keys.insert(k.clone());
    }

    let mut merged = Vec::new();
    for k in all_keys {
        let b = b_map.get(&k);
        let o = o_map.get(&k);
        let t = t_map.get(&k);
        match (b, o, t) {
            (_, Some(ov), Some(tv)) if ov == tv => merged.push(ov.clone()),
            (_, None, None) => {}
            (bv, ov, tv) if tv == bv => {
                if let Some(v) = ov {
                    merged.push(v.clone());
                }
            }
            (bv, ov, tv) if ov == bv => {
                if let Some(v) = tv {
                    merged.push(v.clone());
                }
            }
            _ => return None,
        }
    }

    let eol = detect_eol(base);
    let sep = format!("{eol}{eol}");
    let mut out = String::new();
    if !b_hdr.is_empty() {
        out.push_str(&b_hdr);
        out.push_str(&sep);
    }
    out.push_str(&merged.join(&sep));
    if base.ends_with('\n') && !out.is_empty() {
        out.push_str(eol);
    }
    Some(out)
}

// ── Tier 2: DevMap Symbol-Disjoint Resolution ────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tier2Failure {
    /// File path is not an indexable source file for DevMap Tier 2.
    NotIndexable,
    /// On-demand `devmap` CLI fallback failed (missing binary, timeout, non-zero exit, I/O error).
    DevMapCliFailed(String),
    /// DevMap returned no usable symbols or stale/invalid/overlapping spans.
    InvalidOrStaleSpans(String),
    /// Edits overlap, touch container headers/preambles, or cannot be safely merged.
    OverlappingOrAmbiguous,
}

#[derive(Debug, Clone)]
struct SymbolNode {
    span: Span,
    start_line: usize, // 0-based inclusive
    end_line: usize,   // 0-based inclusive
    parent: Option<usize>,
    children: Vec<usize>,
}

#[derive(Debug, Clone)]
struct SymbolTree {
    nodes: Vec<SymbolNode>,
    roots: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LineHunk {
    /// 0-based inclusive start line in `base`.
    base_start: usize,
    /// 0-based exclusive end line in `base`.
    base_end: usize,
    /// Replacement lines from the branch.
    replacement: Vec<String>,
}

fn build_symbol_tree(
    rows: &[devmap_store::StoredSymbol],
    base_text: &str,
    base_hash: u64,
) -> Result<SymbolTree, Tier2Failure> {
    if rows.is_empty() {
        return Err(Tier2Failure::InvalidOrStaleSpans(
            "DevMap returned no symbol spans for base file".into(),
        ));
    }

    // Fail closed if DevMap spans are stale relative to the base blob bytes.
    if rows.iter().any(|r| r.content_hash != base_hash) {
        return Err(Tier2Failure::InvalidOrStaleSpans(
            "DevMap symbol spans do not match base content hash".into(),
        ));
    }

    let mut raw_spans: Vec<Span> = Vec::new();
    for row in rows {
        if row.kind.eq_ignore_ascii_case("file") {
            continue;
        }
        if row.span_start >= row.span_end
            || row.span_end > base_text.len()
            || !base_text.is_char_boundary(row.span_start)
            || !base_text.is_char_boundary(row.span_end)
        {
            return Err(Tier2Failure::InvalidOrStaleSpans(
                "DevMap returned out-of-bounds or non-UTF-8-boundary symbol span".into(),
            ));
        }
        raw_spans.push(Span {
            start_byte: row.span_start,
            end_byte: row.span_end,
        });
    }
    if raw_spans.is_empty() {
        return Err(Tier2Failure::InvalidOrStaleSpans(
            "DevMap returned no non-file symbol spans for base file".into(),
        ));
    }

    // Sort by start ascending, then end descending so enclosing containers come first.
    raw_spans.sort_by(|a, b| {
        a.start_byte
            .cmp(&b.start_byte)
            .then_with(|| b.end_byte.cmp(&a.end_byte))
    });

    let mut nodes: Vec<SymbolNode> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();

    for span in raw_spans {
        while let Some(&top_idx) = stack.last() {
            if nodes[top_idx].span.end_byte <= span.start_byte {
                stack.pop();
            } else {
                break;
            }
        }

        if let Some(&parent_idx) = stack.last() {
            let parent_span = &nodes[parent_idx].span;
            if span.end_byte > parent_span.end_byte {
                // Partially overlapping spans -> fail closed.
                return Err(Tier2Failure::InvalidOrStaleSpans(
                    "DevMap returned partially overlapping symbol spans".into(),
                ));
            }
            if span.start_byte == parent_span.start_byte && span.end_byte == parent_span.end_byte {
                // Exact duplicate span -> keep the single existing node.
                continue;
            }
        }

        let (start_1, end_1) = span.line_range(base_text);
        if start_1 == 0 || end_1 < start_1 {
            return Err(Tier2Failure::InvalidOrStaleSpans(
                "DevMap symbol span mapped to an invalid line range".into(),
            ));
        }
        let parent = stack.last().copied();
        let idx = nodes.len();
        nodes.push(SymbolNode {
            span,
            start_line: (start_1 - 1) as usize,
            end_line: (end_1 - 1) as usize,
            parent,
            children: Vec::new(),
        });
        if let Some(p) = parent {
            nodes[p].children.push(idx);
        } else {
            roots.push(idx);
        }
        stack.push(idx);
    }

    if nodes.is_empty() {
        Err(Tier2Failure::InvalidOrStaleSpans(
            "DevMap returned no usable symbol spans".into(),
        ))
    } else {
        Ok(SymbolTree { nodes, roots })
    }
}

fn validate_isolated_rel_path(rel_path: &str) -> Option<String> {
    let norm = rel_path.replace('\\', "/");
    if norm.trim().is_empty() {
        return None;
    }
    let mut saw_normal = false;
    for comp in Path::new(&norm).components() {
        match comp {
            Component::Normal(seg) => {
                if seg.to_string_lossy().eq_ignore_ascii_case(".git") {
                    return None;
                }
                saw_normal = true;
            }
            _ => return None,
        }
    }
    if !saw_normal || !devmap_extract::is_indexable_source(&norm) {
        return None;
    }
    Some(norm)
}

/// Isolated, private temporary directory for bounded on-demand `devmap` CLI
/// base extraction, removed on every exit path via [`Drop`].
///
/// Implemented directly over `std::env::temp_dir()` and `getrandom` so
/// production library builds do not depend on dev-only `tempfile`.
struct IsolatedBaseExtractDir {
    path: PathBuf,
}

impl IsolatedBaseExtractDir {
    fn create() -> Option<Self> {
        const MAX_ATTEMPTS: usize = 8;
        let base = std::env::temp_dir();
        for _ in 0..MAX_ATTEMPTS {
            let mut random = [0u8; 8];
            getrandom::fill(&mut random).ok()?;
            let mut suffix = String::with_capacity(random.len() * 2);
            for byte in random {
                use std::fmt::Write as _;
                let _ = write!(&mut suffix, "{byte:02x}");
            }
            let path = base.join(format!("waylode-base-extract-{suffix}"));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                            .is_err()
                        {
                            let _ = std::fs::remove_dir_all(&path);
                            return None;
                        }
                    }
                    return Some(Self { path });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolatedBaseExtractDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Bounded fallback that invokes the local `devmap` CLI inside an isolated
/// temporary directory holding only `base_text` at `rel_path`.
///
/// Never modifies `.git`, the working tree, or the repository's `.devmap`
/// store. The temporary directory is removed on every exit path via RAII.
fn extract_base_symbol_tree_via_devmap_cli(
    rel_path: &str,
    base_text: &str,
    base_hash: u64,
    deadline: Duration,
) -> Result<SymbolTree, Tier2Failure> {
    let norm_path = validate_isolated_rel_path(rel_path).ok_or(Tier2Failure::NotIndexable)?;
    let tmp_dir = IsolatedBaseExtractDir::create().ok_or_else(|| {
        Tier2Failure::DevMapCliFailed(
            "failed to create isolated temporary directory for base symbol extraction".into(),
        )
    })?;
    let target_file = tmp_dir.path().join(&norm_path);
    if let Some(parent) = target_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            Tier2Failure::DevMapCliFailed(format!("failed to prepare isolated base directory: {e}"))
        })?;
    }
    std::fs::write(&target_file, base_text.as_bytes()).map_err(|e| {
        Tier2Failure::DevMapCliFailed(format!("failed to write isolated base file: {e}"))
    })?;

    let rows = crate::devmap::cli::extract_file_symbols_in_dir(
        tmp_dir.path(),
        &norm_path,
        base_hash,
        deadline,
    )
    .map_err(Tier2Failure::DevMapCliFailed)?;
    drop(tmp_dir);

    build_symbol_tree(&rows, base_text, base_hash)
}

fn load_fresh_devmap_symbol_tree(
    repo: &Path,
    rel_path: &str,
    base_text: &str,
    budget: &mut DevMapFallbackBudget,
) -> Result<SymbolTree, Tier2Failure> {
    let base_hash = devmap_extract::source_identity(base_text);

    if let Some(store) = repo
        .to_str()
        .and_then(|repo_str| crate::codeintel::open_repo_map(repo_str).ok())
    {
        // Fast path: latest DevMap generation matches `base_text` exactly.
        if let Ok(Some(page)) = store.latest_symbols_for_file(rel_path) {
            if let Ok(tree) = build_symbol_tree(&page.rows, base_text, base_hash) {
                return Ok(tree);
            }
        }

        // Historical cache path: `HEAD` moved on and DevMap re-indexed, but the
        // merge-base payload is still retained in `file_payloads`.
        if let Ok(Some(rows)) = store.symbols_for_file_by_content_hash(rel_path, base_hash) {
            if let Ok(tree) = build_symbol_tree(&rows, base_text, base_hash) {
                return Ok(tree);
            }
        }
    }

    // Cache miss or pruned generation: bounded on-demand extraction via local
    // `devmap` CLI in an isolated temporary directory.
    budget.spend(|deadline| {
        extract_base_symbol_tree_via_devmap_cli(rel_path, base_text, base_hash, deadline)
    })
}

fn try_tier2_devmap(
    repo: &Path,
    rel_path: &str,
    base: &str,
    ours: &str,
    theirs: &str,
    budget: &mut DevMapFallbackBudget,
) -> Result<(String, ResolutionTier), Tier2Failure> {
    let tree = load_fresh_devmap_symbol_tree(repo, rel_path, base, budget)?;
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let import_lang = ImportLanguage::from_ext(&ext);

    let eol = detect_eol(base);
    let trailing_newline = base.ends_with('\n');
    let base_lines = split_lines_lossless(base);
    let ours_lines = split_lines_lossless(ours);
    let theirs_lines = split_lines_lossless(theirs);

    // Optional additive import block resolution at the top of the file so
    // parallel agents can add imports AND edit disjoint symbols in one pass.
    let (prefix_lines, base_body_start, ours_body_start, theirs_body_start) =
        if let Some(lang) = import_lang {
            if let Some((hdr, b_end, o_end, t_end)) =
                merge_import_header(lang, &base_lines, &ours_lines, &theirs_lines)
            {
                (hdr, b_end, o_end, t_end)
            } else {
                (Vec::new(), 0, 0, 0)
            }
        } else {
            (Vec::new(), 0, 0, 0)
        };

    // Ensure no symbol overlaps the import prefix we already merged.
    if tree
        .roots
        .iter()
        .any(|&idx| tree.nodes[idx].start_line < base_body_start)
    {
        return Err(Tier2Failure::OverlappingOrAmbiguous);
    }

    let base_body = &base_lines[base_body_start..];
    let ours_body = &ours_lines[ours_body_start..];
    let theirs_body = &theirs_lines[theirs_body_start..];

    let ours_hunks = compute_line_hunks(base_body, ours_body, base_body_start)
        .ok_or(Tier2Failure::OverlappingOrAmbiguous)?;
    let theirs_hunks = compute_line_hunks(base_body, theirs_body, base_body_start)
        .ok_or(Tier2Failure::OverlappingOrAmbiguous)?;

    let last_symbol_end = tree
        .roots
        .iter()
        .map(|&idx| tree.nodes[idx].end_line)
        .max()
        .ok_or(Tier2Failure::OverlappingOrAmbiguous)?;

    // Classify every hunk from `ours` and `theirs`.
    let mut ours_touched_symbols: HashSet<usize> = HashSet::new();
    let mut theirs_touched_symbols: HashSet<usize> = HashSet::new();
    let mut ours_eof_insertions: Vec<&LineHunk> = Vec::new();
    let mut theirs_eof_insertions: Vec<&LineHunk> = Vec::new();
    let mut regular_hunks: Vec<LineHunk> = Vec::new();

    for hunk in &ours_hunks {
        if let Some(sym_idx) = classify_hunk_against_tree(hunk, &tree, base_lines.len()) {
            ours_touched_symbols.insert(sym_idx);
            regular_hunks.push(hunk.clone());
        } else if is_eof_new_symbol_insertion(hunk, last_symbol_end, base_lines.len()) {
            ours_eof_insertions.push(hunk);
        } else {
            // Hunk touches file-level preamble, container header/signature,
            // inter-member preamble, or crosses a symbol boundary.
            return Err(Tier2Failure::OverlappingOrAmbiguous);
        }
    }

    for hunk in &theirs_hunks {
        if let Some(sym_idx) = classify_hunk_against_tree(hunk, &tree, base_lines.len()) {
            // Fail closed if both sides touch the same symbol or have an
            // ancestor-descendant relationship.
            if ours_touched_symbols
                .iter()
                .any(|&o_idx| symbols_conflict(&tree, o_idx, sym_idx))
            {
                return Err(Tier2Failure::OverlappingOrAmbiguous);
            }
            theirs_touched_symbols.insert(sym_idx);
            regular_hunks.push(hunk.clone());
        } else if is_eof_new_symbol_insertion(hunk, last_symbol_end, base_lines.len()) {
            theirs_eof_insertions.push(hunk);
        } else {
            return Err(Tier2Failure::OverlappingOrAmbiguous);
        }
    }

    // Also verify EOF new-symbol insertions define distinct top-level symbol names.
    if !ours_eof_insertions.is_empty() && !theirs_eof_insertions.is_empty() {
        let ours_names = extract_declared_symbol_names(&ours_eof_insertions)
            .ok_or(Tier2Failure::OverlappingOrAmbiguous)?;
        let theirs_names = extract_declared_symbol_names(&theirs_eof_insertions)
            .ok_or(Tier2Failure::OverlappingOrAmbiguous)?;
        if ours_names.is_empty()
            || theirs_names.is_empty()
            || !ours_names.is_disjoint(&theirs_names)
        {
            return Err(Tier2Failure::OverlappingOrAmbiguous);
        }
    }

    // Sort regular hunks by base_start and verify strict non-overlap.
    regular_hunks.sort_by_key(|h| (h.base_start, h.base_end));
    for pair in regular_hunks.windows(2) {
        if pair[0].base_end > pair[1].base_start
            || (pair[0].base_start == pair[1].base_start && pair[0].base_end == pair[1].base_end)
        {
            return Err(Tier2Failure::OverlappingOrAmbiguous);
        }
    }

    // Synthesize merged body from `base_lines[base_body_start..]` + regular hunks.
    let mut out_lines: Vec<String> = prefix_lines;
    let mut cursor = base_body_start;
    for hunk in &regular_hunks {
        if hunk.base_start < cursor || hunk.base_end > base_lines.len() {
            return Err(Tier2Failure::OverlappingOrAmbiguous);
        }
        out_lines.extend(
            base_lines[cursor..hunk.base_start]
                .iter()
                .map(|s| (*s).to_string()),
        );
        out_lines.extend(hunk.replacement.iter().cloned());
        cursor = hunk.base_end;
    }
    out_lines.extend(base_lines[cursor..].iter().map(|s| (*s).to_string()));

    // Append distinct EOF new-symbol insertions deterministically (ours then theirs).
    for hunk in ours_eof_insertions
        .iter()
        .chain(theirs_eof_insertions.iter())
    {
        if !out_lines.is_empty()
            && !out_lines.last().is_some_and(|l| l.trim().is_empty())
            && !hunk
                .replacement
                .first()
                .is_some_and(|l| l.trim().is_empty())
        {
            out_lines.push(String::new());
        }
        out_lines.extend(hunk.replacement.iter().cloned());
    }

    let mut merged = out_lines.join(eol);
    if trailing_newline && !merged.is_empty() {
        merged.push_str(eol);
    }

    Ok((merged, ResolutionTier::Tier2DevMapSymbolDisjoint))
}

fn is_ancestor_or_same(tree: &SymbolTree, ancestor: usize, node: usize) -> bool {
    let mut cur = Some(node);
    while let Some(idx) = cur {
        if idx == ancestor {
            return true;
        }
        cur = tree.nodes[idx].parent;
    }
    false
}

fn symbols_conflict(tree: &SymbolTree, a: usize, b: usize) -> bool {
    is_ancestor_or_same(tree, a, b) || is_ancestor_or_same(tree, b, a)
}

/// Maps `hunk` to its innermost enclosing leaf symbol node in `tree`.
///
/// Fails closed (`None`) if `hunk` overlaps multiple siblings, crosses a symbol
/// boundary, or lands inside a container node outside its child symbols (such
/// as a container header, shared signature, inter-member preamble, or closing
/// brace).
fn classify_hunk_against_tree(
    hunk: &LineHunk,
    tree: &SymbolTree,
    total_base_lines: usize,
) -> Option<usize> {
    classify_hunk_in_candidates(hunk, &tree.roots, &tree.nodes, total_base_lines)
}

fn classify_hunk_in_candidates(
    hunk: &LineHunk,
    candidates: &[usize],
    nodes: &[SymbolNode],
    total_base_lines: usize,
) -> Option<usize> {
    if hunk.base_start == hunk.base_end {
        // Pure insertion: must fall strictly inside an existing symbol (not at EOF).
        if hunk.base_start >= total_base_lines {
            return None;
        }
        let mut matched: Option<usize> = None;
        for &idx in candidates {
            let node = &nodes[idx];
            if hunk.base_start > node.start_line && hunk.base_start <= node.end_line {
                if matched.is_some() {
                    return None;
                }
                matched = Some(idx);
            }
        }
        let idx = matched?;
        let node = &nodes[idx];
        if node.children.is_empty() {
            return Some(idx);
        }
        return classify_hunk_in_candidates(hunk, &node.children, nodes, total_base_lines);
    }

    let last_touched = hunk.base_end.checked_sub(1)?;
    let mut overlapping: Option<usize> = None;
    for &idx in candidates {
        let node = &nodes[idx];
        if hunk.base_start <= node.end_line && last_touched >= node.start_line {
            if overlapping.is_some() {
                // Hunk overlaps multiple sibling symbols -> fail closed.
                return None;
            }
            overlapping = Some(idx);
        }
    }

    let idx = overlapping?;
    let node = &nodes[idx];
    if hunk.base_start < node.start_line || last_touched > node.end_line {
        // Hunk crosses the symbol's boundary -> fail closed.
        return None;
    }
    if node.children.is_empty() {
        return Some(idx);
    }
    // Container symbol: hunk must descend strictly into one child symbol rather
    // than touching the container header, signature, or inter-member preamble.
    classify_hunk_in_candidates(hunk, &node.children, nodes, total_base_lines)
}

fn is_eof_new_symbol_insertion(
    hunk: &LineHunk,
    last_symbol_end: usize,
    total_base_lines: usize,
) -> bool {
    if hunk.base_start != hunk.base_end || hunk.base_start < last_symbol_end + 1 {
        return false;
    }
    if hunk.base_start > total_base_lines || hunk.replacement.is_empty() {
        return false;
    }
    let joined = hunk.replacement.join("\n");
    if !balanced_delimiters(&joined) {
        return false;
    }
    extract_declared_symbol_names(&[hunk]).is_some_and(|names| !names.is_empty())
}

fn extract_declared_symbol_names(hunks: &[&LineHunk]) -> Option<HashSet<String>> {
    let mut names = HashSet::new();
    let mut saw_decl = false;
    for hunk in hunks {
        for line in &hunk.replacement {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
                continue;
            }
            // Only top-level (unindented) lines can start a new symbol declaration.
            if line.starts_with(' ') || line.starts_with('\t') {
                continue;
            }
            if let Some(name) = parse_top_level_decl_name(trimmed) {
                saw_decl = true;
                names.insert(name);
            } else if trimmed == "}" || trimmed == "};" || trimmed.starts_with("///") {
                continue;
            } else if !saw_decl {
                // Non-declaration top-level code (e.g. executable statements) -> fail closed.
                return None;
            }
        }
    }
    Some(names)
}

fn parse_top_level_decl_name(trimmed: &str) -> Option<String> {
    let prefixes = [
        "pub async fn ",
        "pub(crate) async fn ",
        "pub fn ",
        "pub(crate) fn ",
        "async fn ",
        "fn ",
        "pub struct ",
        "struct ",
        "pub enum ",
        "enum ",
        "export async function ",
        "export function ",
        "async function ",
        "function ",
        "export class ",
        "class ",
        "async def ",
        "def ",
        "func ",
    ];
    for prefix in prefixes {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !ident.is_empty() {
                return Some(ident);
            }
        }
    }
    None
}

/// Deterministic LCS-based line diff returning minimal base-relative hunks.
/// Bounds matrix size to prevent excessive memory use on huge files (fails closed).
fn compute_line_hunks(
    base: &[&str],
    other: &[&str],
    base_line_offset: usize,
) -> Option<Vec<LineHunk>> {
    // Strip common prefix and suffix first so the DP table only covers the changed middle.
    let mut prefix = 0usize;
    while prefix < base.len() && prefix < other.len() && base[prefix] == other[prefix] {
        prefix += 1;
    }
    let mut b_end = base.len();
    let mut o_end = other.len();
    while b_end > prefix && o_end > prefix && base[b_end - 1] == other[o_end - 1] {
        b_end -= 1;
        o_end -= 1;
    }

    if prefix == b_end && prefix == o_end {
        return Some(Vec::new());
    }

    let b_mid = &base[prefix..b_end];
    let o_mid = &other[prefix..o_end];
    let n = b_mid.len();
    let m = o_mid.len();

    // Bound DP table to ~4M cells (~16 MiB) and fail closed beyond that.
    if n.saturating_mul(m) > 4_000_000 {
        return None;
    }

    let cols = m + 1;
    let mut dp = vec![0u32; (n + 1) * cols];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * cols + j] = if b_mid[i] == o_mid[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }

    // Reconstruct matching pairs and group non-matching spans into hunks.
    let mut hunks: Vec<LineHunk> = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < n || j < m {
        if i < n && j < m && b_mid[i] == o_mid[j] {
            i += 1;
            j += 1;
            continue;
        }
        let h_b_start = i;
        let h_o_start = j;
        while i < n || j < m {
            if i < n && j < m && b_mid[i] == o_mid[j] {
                break;
            }
            if i < n && (j == m || dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        hunks.push(LineHunk {
            base_start: base_line_offset + prefix + h_b_start,
            base_end: base_line_offset + prefix + i,
            replacement: o_mid[h_o_start..j]
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        });
    }

    Some(hunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::land_proposals::FileResolutionOutcome;

    fn dummy_key(path: &str) -> ConflictFileKey {
        ConflictFileKey::new(
            path,
            "1111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222",
            "3333333333333333333333333333333333333333",
            "100644",
            "100644",
            "100644",
        )
    }

    #[test]
    fn tier1_merges_additive_rust_imports() {
        let base = "use std::collections::HashMap;\n\nfn main() {}\n";
        let ours = "use std::collections::HashMap;\nuse std::fs;\n\nfn main() {}\n";
        let theirs = "use std::collections::HashMap;\nuse std::io;\n\nfn main() {}\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("src/main.rs"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier1Imports));
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Resolved);
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();
        assert_eq!(
            merged,
            "use std::collections::HashMap;\nuse std::fs;\nuse std::io;\n\nfn main() {}\n"
        );
    }

    #[test]
    fn tier1_imports_fail_closed_on_deletion() {
        let base = "use std::fs;\nuse std::io;\n\nfn main() {}\n";
        let ours = "use std::fs;\nuse std::path::Path;\n\nfn main() {}\n";
        let theirs = "use std::fs;\nuse std::io;\nuse std::env;\n\nfn main() {}\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("src/main.rs"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, None);
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Unresolved);
    }

    #[test]
    fn tier1_merges_key_disjoint_json_manifest() {
        let base = "{\n  \"name\": \"app\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\"\n  }\n}\n";
        let ours = "{\n  \"name\": \"app\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\",\n    \"b\": \"2.0.0\"\n  }\n}\n";
        let theirs = "{\n  \"name\": \"app\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\",\n    \"c\": \"3.0.0\"\n  }\n}\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("package.json"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier1ManifestJson));
        let merged: serde_json::Value =
            serde_json::from_slice(res.verdict.resolved_bytes.as_ref().unwrap()).unwrap();
        assert_eq!(merged["dependencies"]["a"], "1.0.0");
        assert_eq!(merged["dependencies"]["b"], "2.0.0");
        assert_eq!(merged["dependencies"]["c"], "3.0.0");
    }

    fn merge_package_json(base: &str, ours: &str, theirs: &str) -> Option<String> {
        resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("package.json"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        )
        .verdict
        .resolved_bytes
        .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn tier1_leaves_order_sensitive_imports_as_written() {
        let merge = |path: &str, file: &dyn Fn(&str) -> String| {
            resolve_conflict_file_within(
                Path::new("/nonexistent"),
                &dummy_key(path),
                Some(file("").as_bytes()),
                Some(file("b").as_bytes()),
                Some(file("c").as_bytes()),
                &mut DevMapFallbackBudget::exhausted(),
            )
            .verdict
            .resolved_bytes
        };
        // Sorting would run the polyfill after the module that needs it.
        let ts = |add: &str| {
            let line = format!("import {{ {add} }} from './{add}';\n");
            let added = if add.is_empty() { "" } else { line.as_str() };
            format!(
                "import './polyfill';\nimport {{ a }} from './a';\n{added}\nexport const x = 1;\n"
            )
        };
        assert_eq!(merge("src/index.ts", &ts), None);
        // Sorting would put `Pkg` first, which is a syntax error.
        let py = |add: &str| {
            let line = format!("from Pkg import {add}\n");
            let added = if add.is_empty() { "" } else { line.as_str() };
            format!("from __future__ import annotations\nimport os\n{added}\nx = 1\n")
        };
        assert_eq!(merge("app/main.py", &py), None);
    }

    #[test]
    fn tier1_json_keeps_key_order() {
        let manifest = |extra_dep: &str, version: &str| {
            format!(
                "{{\n  \"name\": \"app\",\n  \"version\": \"{version}\",\n  \"exports\": {{\n    \"import\": \"./i.mjs\",\n    \"default\": \"./d.js\"\n  }},\n  \"dependencies\": {{\n    \"z\": \"1.0.0\"{extra_dep}\n  }}\n}}\n"
            )
        };
        let merged = merge_package_json(
            &manifest("", "1.0.0"),
            &manifest(",\n    \"b\": \"2.0.0\"", "1.0.0"),
            &manifest(",\n    \"a\": \"3.0.0\"", "1.1.0"),
        );
        // Every untouched line stays where it was; ours' addition comes first.
        assert_eq!(
            merged.as_deref(),
            Some(manifest(",\n    \"b\": \"2.0.0\",\n    \"a\": \"3.0.0\"", "1.1.0").as_str())
        );
    }

    #[test]
    fn tier1_json_leaves_an_ambiguous_order_to_a_person() {
        let exports = |body: &str| format!("{{\n  \"exports\": {{\n{body}\n  }}\n}}\n");
        let line = |key: &str| format!("    \"{key}\": \"./{key}.js\"");
        let of =
            |keys: &[&str]| exports(&keys.iter().map(|k| line(k)).collect::<Vec<_>>().join(",\n"));
        // Both add a condition in the same place: whichever comes first wins.
        assert_eq!(
            merge_package_json(
                &of(&["import"]),
                &of(&["import", "default"]),
                &of(&["import", "node"])
            ),
            None
        );
        // Different places: each keeps the neighbours it was written between.
        assert_eq!(
            merge_package_json(
                &of(&["import", "default"]),
                &of(&["node", "import", "default"]),
                &of(&["import", "require", "default"])
            ),
            Some(of(&["node", "import", "require", "default"]))
        );
        // One side reordered and the other added: the reorder is kept.
        assert_eq!(
            merge_package_json(
                &of(&["a", "b", "c"]),
                &of(&["b", "a", "c"]),
                &of(&["a", "b", "c", "d"])
            ),
            Some(of(&["b", "a", "c", "d"]))
        );
        // Both reordered differently.
        assert_eq!(
            merge_package_json(
                &of(&["a", "b", "c"]),
                &of(&["b", "a", "c"]),
                &of(&["a", "c", "b"])
            ),
            None
        );
        // Duplicate keys have no single meaning to keep.
        assert_eq!(
            merge_package_json(
                "{\"a\": 1, \"a\": 2}\n",
                "{\"a\": 1, \"a\": 2, \"b\": 1}\n",
                "{\"a\": 1, \"a\": 2, \"c\": 1}\n"
            ),
            None
        );
    }

    #[test]
    fn tier1_json_manifest_fails_closed_on_same_key_conflict() {
        let base = "{\"version\": \"1.0.0\"}\n";
        let ours = "{\"version\": \"1.1.0\"}\n";
        let theirs = "{\"version\": \"2.0.0\"}\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("package.json"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Unresolved);
    }

    #[test]
    fn tier1_merges_key_disjoint_toml_manifest() {
        let base = "[package]\nname = \"demo\"\n\n[dependencies]\nserde = \"1.0\"\n";
        let ours = "[package]\nname = \"demo\"\n\n[dependencies]\nserde = \"1.0\"\nlog = \"0.4\"\n";
        let theirs =
            "[package]\nname = \"demo\"\n\n[dependencies]\nserde = \"1.0\"\nurl = \"2.0\"\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("Cargo.toml"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier1ManifestToml));
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();
        assert!(merged.contains("serde = \"1.0\""));
        assert!(merged.contains("log = \"0.4\""));
        assert!(merged.contains("url = \"2.0\""));
    }

    #[test]
    fn tier1_merges_additive_cargo_lock() {
        let base = "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n";
        let ours = "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"beta\"\nversion = \"0.2.0\"\n";
        let theirs = "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"gamma\"\nversion = \"0.3.0\"\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("Cargo.lock"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier1Lockfile));
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();
        assert!(merged.contains("name = \"alpha\""));
        assert!(merged.contains("name = \"beta\""));
        assert!(merged.contains("name = \"gamma\""));
    }

    #[allow(clippy::too_many_arguments)]
    fn seed_devmap_generation(
        db_path: &Path,
        repo_root: &Path,
        gen_id: i64,
        payload_id: i64,
        head_sha: &str,
        rel_path: &str,
        source: &str,
        symbols: &[(&str, usize, usize)],
    ) {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let store = devmap_store::Store::open(db_path).unwrap();
        store.bind_repo_root(repo_root).unwrap();
        drop(store);

        let conn = rusqlite::Connection::open(db_path).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO paths (id, path) VALUES (1, ?1)",
            [rel_path],
        )
        .unwrap();
        let analysis = format!(
            r#"{{"total_files":1,"total_symbols":{},"total_edges":0,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}}"#,
            symbols.len()
        );
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                gen_id,
                gen_id as f64,
                head_sha,
                &analysis,
                repo_root.to_string_lossy().as_ref(),
            ),
        )
        .unwrap();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        crate::test_support::stamp_current_resolver_epoch(&conn);
        let content_hash = devmap_extract::source_identity(source) as i64;
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();
        let sym_json: Vec<serde_json::Value> = symbols
            .iter()
            .map(|(name, start, end)| {
                serde_json::json!({
                    "name": name,
                    "qualified_name": format!("{rel_path}::{name}"),
                    "kind": "Function",
                    "span": { "start_byte": start, "end_byte": end },
                    "is_exported": true
                })
            })
            .collect();
        let extraction_json = serde_json::json!({
            "file_path": rel_path,
            "language": "rust",
            "content_hash": content_hash as u64,
            "parse_outcome": "Clean",
            "symbols": sym_json,
            "imports": [],
            "calls": []
        })
        .to_string();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, 1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
            (
                payload_id,
                content_hash,
                &engine_json,
                &extraction_json,
                &grammar_ver,
                &analyzer_ver,
            ),
        )
        .unwrap();
        conn.execute(
            "UPDATE file_rows SET valid_to = ?1 WHERE file_id = 1 AND valid_to IS NULL",
            [gen_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (1, ?1, ?2, NULL)",
            (payload_id, gen_id),
        )
        .unwrap();
        for (ord, (name, start, end)) in symbols.iter().enumerate() {
            let qname = format!("{rel_path}::{name}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, ?2, ?3, ?4, 'Function', ?5, ?6, 1)",
                (
                    payload_id,
                    ord as i64,
                    *name,
                    &qname,
                    *start as i64,
                    *end as i64,
                ),
            )
            .unwrap();
        }
    }

    fn count_base_extract_temp_dirs() -> usize {
        std::fs::read_dir(std::env::temp_dir())
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("waylode-base-extract-")
            })
            .count()
    }

    #[test]
    fn tier2_resolves_via_historical_file_payloads_after_head_reindex() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        let canon = repo.canonicalize().unwrap();
        let db_path = devmap_extract::paths::store_path(&canon);

        let base_src = "fn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    2\n}\n";
        let a_s = base_src.find("fn alpha").unwrap();
        let a_e = base_src[a_s..].find('}').unwrap() + a_s + 1;
        let b_s = base_src.find("fn beta").unwrap();
        let b_e = base_src[b_s..].find('}').unwrap() + b_s + 1;

        let ours_src = "fn alpha() -> i32 {\n    10\n}\nfn beta() -> i32 {\n    2\n}\n";
        let oa_s = ours_src.find("fn alpha").unwrap();
        let oa_e = ours_src[oa_s..].find('}').unwrap() + oa_s + 1;
        let ob_s = ours_src.find("fn beta").unwrap();
        let ob_e = ours_src[ob_s..].find('}').unwrap() + ob_s + 1;

        let theirs_src = "fn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    20\n}\n";

        seed_devmap_generation(
            &db_path,
            &canon,
            1,
            1,
            &"1".repeat(40),
            "src/lib.rs",
            base_src,
            &[("alpha", a_s, a_e), ("beta", b_s, b_e)],
        );
        // Re-index HEAD to `ours_src` in generation 2 so latest_symbols_for_file has a different hash.
        seed_devmap_generation(
            &db_path,
            &canon,
            2,
            2,
            &"2".repeat(40),
            "src/lib.rs",
            ours_src,
            &[("alpha", oa_s, oa_e), ("beta", ob_s, ob_e)],
        );

        let res = resolve_conflict_file(
            &canon,
            &dummy_key("src/lib.rs"),
            Some(base_src.as_bytes()),
            Some(ours_src.as_bytes()),
            Some(theirs_src.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier2DevMapSymbolDisjoint));
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Resolved);
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();
        assert!(merged.contains("10"));
        assert!(merged.contains("20"));
    }

    #[cfg(unix)]
    #[test]
    fn fallback_cli_extracts_base_spans_when_pruned_and_cleans_up_temp_dir() {
        use std::os::unix::fs::PermissionsExt;

        let fixture_dir = tempfile::tempdir().unwrap();
        let base_src = "fn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    2\n}\n";
        let a_s = base_src.find("fn alpha").unwrap();
        let a_e = base_src[a_s..].find('}').unwrap() + a_s + 1;
        let b_s = base_src.find("fn beta").unwrap();
        let b_e = base_src[b_s..].find('}').unwrap() + b_s + 1;
        let fixture_db = fixture_dir.path().join("fixture.sqlite");
        seed_devmap_generation(
            &fixture_db,
            fixture_dir.path(),
            1,
            1,
            &"a".repeat(40),
            "src/lib.rs",
            base_src,
            &[("alpha", a_s, a_e), ("beta", b_s, b_e)],
        );

        let rel_store = devmap_extract::paths::store_path(Path::new("."));
        let rel_store_parent = rel_store.parent().unwrap();
        let stub_script = fixture_dir.path().join("fake-devmap.sh");
        std::fs::write(
            &stub_script,
            format!(
                "#!/bin/sh\nmkdir -p '{}'\ncp '{}' '{}'\nprintf '{{\"ok\":true}}\\n'\n",
                rel_store_parent.display(),
                fixture_db.display(),
                rel_store.display(),
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&stub_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&stub_script, perms).unwrap();

        let _binding = crate::devmap::cli::bind_test_binary(stub_script.to_string_lossy());
        let before = count_base_extract_temp_dirs();
        let tree = load_fresh_devmap_symbol_tree(
            Path::new("/nonexistent-repo-for-fallback"),
            "src/lib.rs",
            base_src,
            &mut DevMapFallbackBudget::single_file(),
        );
        let after = count_base_extract_temp_dirs();
        assert_eq!(
            after, before,
            "isolated temp directory must be removed on exit"
        );
        let tree = tree.expect("fallback devmap CLI must extract base spans");
        assert_eq!(tree.roots.len(), 2);
        assert_eq!(tree.nodes.len(), 2);
    }

    #[test]
    fn fallback_returns_cli_error_when_devmap_cli_is_missing() {
        let _binding = crate::devmap::cli::bind_test_binary("/nonexistent/devmap-binary-missing");
        let base_src = "fn alpha() -> i32 {\n    1\n}\n";
        let before = count_base_extract_temp_dirs();
        let tree = load_fresh_devmap_symbol_tree(
            Path::new("/nonexistent-repo-for-missing-cli"),
            "src/lib.rs",
            base_src,
            &mut DevMapFallbackBudget::single_file(),
        );
        let after = count_base_extract_temp_dirs();
        assert!(matches!(tree, Err(Tier2Failure::DevMapCliFailed(_))));
        assert_eq!(
            after, before,
            "no temp directories may remain on missing CLI"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fallback_returns_timeout_error_and_removes_temp_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let slow_script = dir.path().join("slow-devmap.sh");
        std::fs::write(&slow_script, "#!/bin/sh\nsleep 5\n").unwrap();
        let mut perms = std::fs::metadata(&slow_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&slow_script, perms).unwrap();

        let _binding = crate::devmap::cli::bind_test_binary(slow_script.to_string_lossy());
        TEST_FALLBACK_DEADLINE.with(|slot| slot.set(Some(Duration::from_millis(120))));
        let before = count_base_extract_temp_dirs();
        let start = std::time::Instant::now();
        let tree = load_fresh_devmap_symbol_tree(
            Path::new("/nonexistent-repo-for-timeout"),
            "src/lib.rs",
            "fn alpha() -> i32 {\n    1\n}\n",
            &mut DevMapFallbackBudget::single_file(),
        );
        let elapsed = start.elapsed();
        TEST_FALLBACK_DEADLINE.with(|slot| slot.set(None));
        let after = count_base_extract_temp_dirs();

        assert!(
            matches!(tree, Err(Tier2Failure::DevMapCliFailed(_))),
            "timed-out CLI fallback must fail closed with DevMapCliFailed, got {tree:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "fallback must enforce strict timeout, elapsed={elapsed:?}"
        );
        assert_eq!(
            after, before,
            "no temp directories may remain after timeout"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fallback_fails_closed_when_cli_returns_overlapping_spans() {
        use std::os::unix::fs::PermissionsExt;

        let fixture_dir = tempfile::tempdir().unwrap();
        let base_src = "fn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    2\n}\n";
        let fixture_db = fixture_dir.path().join("overlap.sqlite");
        // Partially overlapping spans: [0..25) and [10..40) must fail closed.
        seed_devmap_generation(
            &fixture_db,
            fixture_dir.path(),
            1,
            1,
            &"b".repeat(40),
            "src/lib.rs",
            base_src,
            &[("alpha", 0, 25), ("beta", 10, 40)],
        );

        let rel_store = devmap_extract::paths::store_path(Path::new("."));
        let rel_store_parent = rel_store.parent().unwrap();
        let stub_script = fixture_dir.path().join("overlap-devmap.sh");
        std::fs::write(
            &stub_script,
            format!(
                "#!/bin/sh\nmkdir -p '{}'\ncp '{}' '{}'\nprintf '{{\"ok\":true}}\\n'\n",
                rel_store_parent.display(),
                fixture_db.display(),
                rel_store.display(),
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&stub_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&stub_script, perms).unwrap();

        let _binding = crate::devmap::cli::bind_test_binary(stub_script.to_string_lossy());
        let tree = load_fresh_devmap_symbol_tree(
            Path::new("/nonexistent-repo-for-overlap"),
            "src/lib.rs",
            base_src,
            &mut DevMapFallbackBudget::single_file(),
        );
        assert!(
            matches!(tree, Err(Tier2Failure::InvalidOrStaleSpans(_))),
            "partially overlapping spans from fallback CLI must fail closed, got {tree:?}"
        );
    }

    #[test]
    fn tier1_toml_preserves_comments_spdx_multiline_arrays_and_bin_tables() {
        // REUSE-IgnoreStart
        let base = "\
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

[package]
name = \"demo\" # package name comment
notes = \"\"\"
multi-line
description
\"\"\"

# Feature flags stay multi-line.
[features]
default = [
    \"alpha\",
    \"beta\",
]

[[bin]]
name = \"waylode\"
path = \"src/main.rs\"

[[bin]]
name = \"wl\"
path = \"src/bin/wl.rs\"

[dependencies]
# Core serialization
serde = { version = \"1.0\", features = [\"derive\"] }
";
        // REUSE-IgnoreEnd

        let ours = base.replace(
            "serde = { version = \"1.0\", features = [\"derive\"] }\n",
            "serde = { version = \"1.0\", features = [\"derive\"] }\nlog = \"0.4\" # logging\n",
        );
        let theirs = base.replace(
            "serde = { version = \"1.0\", features = [\"derive\"] }\n",
            "serde = { version = \"1.0\", features = [\"derive\"] }\nurl = \"2.0\"\n",
        );

        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("Cargo.toml"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier1ManifestToml));
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Resolved);
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();

        // REUSE-IgnoreStart
        assert!(merged.contains("# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram"));
        assert!(merged.contains("# SPDX-License-Identifier: MIT OR Apache-2.0"));
        // REUSE-IgnoreEnd
        assert!(merged.contains("name = \"demo\" # package name comment"));
        assert!(merged.contains("notes = \"\"\"\nmulti-line\ndescription\n\"\"\""));
        assert!(merged.contains("# Feature flags stay multi-line."));
        assert!(merged.contains("default = [\n    \"alpha\",\n    \"beta\",\n]"));
        assert!(merged.contains("[[bin]]\nname = \"waylode\"\npath = \"src/main.rs\""));
        assert!(merged.contains("[[bin]]\nname = \"wl\"\npath = \"src/bin/wl.rs\""));
        assert!(merged.contains("# Core serialization"));
        assert!(merged.contains("serde = { version = \"1.0\", features = [\"derive\"] }"));
        assert!(merged.contains("log = \"0.4\" # logging"));
        assert!(merged.contains("url = \"2.0\""));
    }

    #[test]
    fn tier1_toml_fails_closed_on_same_key_conflict() {
        let base = "# header\n[dependencies]\nserde = \"1.0\"\n";
        let ours = "# header\n[dependencies]\nserde = \"1.1\"\n";
        let theirs = "# header\n[dependencies]\nserde = \"2.0\"\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("Cargo.toml"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, None);
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Unresolved);
    }

    #[test]
    fn tier1_toml_fails_closed_on_conflicting_bin_table_mutation() {
        let base = "[[bin]]\nname = \"waylode\"\npath = \"src/main.rs\"\n";
        let ours = "[[bin]]\nname = \"waylode\"\npath = \"src/app.rs\"\n";
        let theirs = "[[bin]]\nname = \"waylode\"\npath = \"src/gui.rs\"\n";
        let res = resolve_conflict_file(
            Path::new("/nonexistent"),
            &dummy_key("Cargo.toml"),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        );
        assert_eq!(res.tier, None);
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Unresolved);
    }

    #[test]
    fn tier2_resolves_disjoint_methods_inside_rust_impl_block() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        let canon = repo.canonicalize().unwrap();
        let db_path = devmap_extract::paths::store_path(&canon);

        let base_src = "\
struct Service;

impl Service {
    fn alpha(&self) -> i32 {
        1
    }

    fn beta(&self) -> i32 {
        2
    }
}
";
        let impl_s = base_src.find("impl Service").unwrap();
        let impl_e = base_src.rfind('}').unwrap() + 1;
        let a_s = base_src.find("fn alpha").unwrap();
        let a_e = base_src[a_s..].find('}').unwrap() + a_s + 1;
        let b_s = base_src.find("fn beta").unwrap();
        let b_e = base_src[b_s..].find('}').unwrap() + b_s + 1;

        seed_devmap_generation(
            &db_path,
            &canon,
            1,
            1,
            &"1".repeat(40),
            "src/service.rs",
            base_src,
            &[
                ("Service", impl_s, impl_e),
                ("Service::alpha", a_s, a_e),
                ("Service::beta", b_s, b_e),
            ],
        );

        let ours_src = base_src.replace("        1\n", "        10\n");
        let theirs_src = base_src.replace("        2\n", "        20\n");

        let res = resolve_conflict_file(
            &canon,
            &dummy_key("src/service.rs"),
            Some(base_src.as_bytes()),
            Some(ours_src.as_bytes()),
            Some(theirs_src.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier2DevMapSymbolDisjoint));
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Resolved);
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();
        assert!(merged.contains("        10\n"));
        assert!(merged.contains("        20\n"));
    }

    #[test]
    fn tier2_resolves_disjoint_methods_inside_ts_class() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        let canon = repo.canonicalize().unwrap();
        let db_path = devmap_extract::paths::store_path(&canon);

        let base_src = "\
export class Calculator {
  add(x: number): number {
    return x + 1;
  }

  sub(x: number): number {
    return x - 1;
  }
}
";
        let cls_s = base_src.find("export class Calculator").unwrap();
        let cls_e = base_src.rfind('}').unwrap() + 1;
        let a_s = base_src.find("add(x: number)").unwrap();
        let a_e = base_src[a_s..].find('}').unwrap() + a_s + 1;
        let b_s = base_src.find("sub(x: number)").unwrap();
        let b_e = base_src[b_s..].find('}').unwrap() + b_s + 1;

        seed_devmap_generation(
            &db_path,
            &canon,
            1,
            1,
            &"2".repeat(40),
            "src/calc.ts",
            base_src,
            &[
                ("Calculator", cls_s, cls_e),
                ("Calculator::add", a_s, a_e),
                ("Calculator::sub", b_s, b_e),
            ],
        );

        let ours_src = base_src.replace("return x + 1;", "return x + 10;");
        let theirs_src = base_src.replace("return x - 1;", "return x - 20;");

        let res = resolve_conflict_file(
            &canon,
            &dummy_key("src/calc.ts"),
            Some(base_src.as_bytes()),
            Some(ours_src.as_bytes()),
            Some(theirs_src.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier2DevMapSymbolDisjoint));
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Resolved);
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();
        assert!(merged.contains("return x + 10;"));
        assert!(merged.contains("return x - 20;"));
    }

    #[test]
    fn tier2_resolves_disjoint_tests_inside_mod_tests() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        let canon = repo.canonicalize().unwrap();
        let db_path = devmap_extract::paths::store_path(&canon);

        let base_src = "\
#[cfg(test)]
mod tests {
    #[test]
    fn test_alpha() {
        assert_eq!(1, 1);
    }

    #[test]
    fn test_beta() {
        assert_eq!(2, 2);
    }
}
";
        let mod_s = base_src.find("mod tests").unwrap();
        let mod_e = base_src.rfind('}').unwrap() + 1;
        let a_s = base_src.find("fn test_alpha").unwrap();
        let a_e = base_src[a_s..].find('}').unwrap() + a_s + 1;
        let b_s = base_src.find("fn test_beta").unwrap();
        let b_e = base_src[b_s..].find('}').unwrap() + b_s + 1;

        seed_devmap_generation(
            &db_path,
            &canon,
            1,
            1,
            &"3".repeat(40),
            "src/tests.rs",
            base_src,
            &[
                ("tests", mod_s, mod_e),
                ("tests::test_alpha", a_s, a_e),
                ("tests::test_beta", b_s, b_e),
            ],
        );

        let ours_src = base_src.replace("assert_eq!(1, 1);", "assert_eq!(1 + 1, 2);");
        let theirs_src = base_src.replace("assert_eq!(2, 2);", "assert_eq!(2 + 2, 4);");

        let res = resolve_conflict_file(
            &canon,
            &dummy_key("src/tests.rs"),
            Some(base_src.as_bytes()),
            Some(ours_src.as_bytes()),
            Some(theirs_src.as_bytes()),
        );
        assert_eq!(res.tier, Some(ResolutionTier::Tier2DevMapSymbolDisjoint));
        assert_eq!(res.verdict.outcome, FileResolutionOutcome::Resolved);
        let merged = String::from_utf8(res.verdict.resolved_bytes.unwrap()).unwrap();
        assert!(merged.contains("assert_eq!(1 + 1, 2);"));
        assert!(merged.contains("assert_eq!(2 + 2, 4);"));
    }

    #[test]
    fn tier2_fails_closed_on_container_signature_preamble_or_same_method() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        let canon = repo.canonicalize().unwrap();
        let db_path = devmap_extract::paths::store_path(&canon);

        let base_src = "\
impl Service {
    // shared preamble
    fn alpha(&self) -> i32 {
        1
    }

    fn beta(&self) -> i32 {
        2
    }
}
";
        let impl_s = base_src.find("impl Service").unwrap();
        let impl_e = base_src.rfind('}').unwrap() + 1;
        let a_s = base_src.find("fn alpha").unwrap();
        let a_e = base_src[a_s..].find('}').unwrap() + a_s + 1;
        let b_s = base_src.find("fn beta").unwrap();
        let b_e = base_src[b_s..].find('}').unwrap() + b_s + 1;

        seed_devmap_generation(
            &db_path,
            &canon,
            1,
            1,
            &"4".repeat(40),
            "src/service.rs",
            base_src,
            &[
                ("Service", impl_s, impl_e),
                ("Service::alpha", a_s, a_e),
                ("Service::beta", b_s, b_e),
            ],
        );

        let theirs_beta = base_src.replace("        2\n", "        20\n");

        // 1) Container signature edited -> must fail closed.
        let ours_header = base_src.replace("impl Service {", "impl RenamedService {");
        let res_header = resolve_conflict_file(
            &canon,
            &dummy_key("src/service.rs"),
            Some(base_src.as_bytes()),
            Some(ours_header.as_bytes()),
            Some(theirs_beta.as_bytes()),
        );
        assert_eq!(
            res_header.verdict.outcome,
            FileResolutionOutcome::Unresolved
        );

        // 2) Inter-member preamble edited -> must fail closed.
        let ours_preamble = base_src.replace("// shared preamble", "// updated preamble");
        let res_preamble = resolve_conflict_file(
            &canon,
            &dummy_key("src/service.rs"),
            Some(base_src.as_bytes()),
            Some(ours_preamble.as_bytes()),
            Some(theirs_beta.as_bytes()),
        );
        assert_eq!(
            res_preamble.verdict.outcome,
            FileResolutionOutcome::Unresolved
        );

        // 3) Same method edited by both sides -> must fail closed.
        let ours_alpha = base_src.replace("        1\n", "        10\n");
        let theirs_alpha = base_src.replace("        1\n", "        99\n");
        let res_same = resolve_conflict_file(
            &canon,
            &dummy_key("src/service.rs"),
            Some(base_src.as_bytes()),
            Some(ours_alpha.as_bytes()),
            Some(theirs_alpha.as_bytes()),
        );
        assert_eq!(res_same.verdict.outcome, FileResolutionOutcome::Unresolved);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_conflict_file_with_reason_surfaces_distinct_cli_failure_messages() {
        use std::os::unix::fs::PermissionsExt;

        let generic_overlap = "Overlapping or ambiguous edits (not eligible for Tier 1 mechanical or Tier 2 symbol-disjoint merge)";
        let base_src = "fn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    2\n}\n";
        let ours_src = "fn alpha() -> i32 {\n    10\n}\nfn beta() -> i32 {\n    2\n}\n";
        let theirs_src = "fn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    20\n}\n";
        let key = dummy_key("src/lib.rs");

        // 1) Missing devmap CLI binary.
        let missing_reason = {
            let _binding =
                crate::devmap::cli::bind_test_binary("/nonexistent/devmap-binary-missing");
            let (res, reason) = resolve_conflict_file_with_reason(
                Path::new("/nonexistent-repo-missing"),
                &key,
                Some(base_src.as_bytes()),
                Some(ours_src.as_bytes()),
                Some(theirs_src.as_bytes()),
            );
            assert_eq!(res.verdict.outcome, FileResolutionOutcome::Unresolved);
            reason.expect("missing CLI must return a diagnostic reason")
        };

        // 2) Timeout exceeding fallback deadline.
        let dir = tempfile::tempdir().unwrap();
        let slow_script = dir.path().join("slow-devmap.sh");
        std::fs::write(&slow_script, "#!/bin/sh\nsleep 5\n").unwrap();
        let mut perms = std::fs::metadata(&slow_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&slow_script, perms).unwrap();

        let timeout_reason = {
            let _binding = crate::devmap::cli::bind_test_binary(slow_script.to_string_lossy());
            TEST_FALLBACK_DEADLINE.with(|slot| slot.set(Some(Duration::from_millis(120))));
            let (res, reason) = resolve_conflict_file_with_reason(
                Path::new("/nonexistent-repo-timeout"),
                &key,
                Some(base_src.as_bytes()),
                Some(ours_src.as_bytes()),
                Some(theirs_src.as_bytes()),
            );
            TEST_FALLBACK_DEADLINE.with(|slot| slot.set(None));
            assert_eq!(res.verdict.outcome, FileResolutionOutcome::Unresolved);
            reason.expect("timeout must return a diagnostic reason")
        };

        // 3) Non-zero CLI exit with stderr diagnostic.
        let fail_script = dir.path().join("fail-devmap.sh");
        std::fs::write(
            &fail_script,
            "#!/bin/sh\necho 'parse panic: unexpected token' >&2\nexit 2\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&fail_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fail_script, perms).unwrap();

        let nonzero_reason = {
            let _binding = crate::devmap::cli::bind_test_binary(fail_script.to_string_lossy());
            let (res, reason) = resolve_conflict_file_with_reason(
                Path::new("/nonexistent-repo-nonzero"),
                &key,
                Some(base_src.as_bytes()),
                Some(ours_src.as_bytes()),
                Some(theirs_src.as_bytes()),
            );
            assert_eq!(res.verdict.outcome, FileResolutionOutcome::Unresolved);
            reason.expect("non-zero CLI exit must return a diagnostic reason")
        };

        for (label, reason) in [
            ("missing", &missing_reason),
            ("timeout", &timeout_reason),
            ("nonzero", &nonzero_reason),
        ] {
            assert_ne!(
                reason, generic_overlap,
                "{label} CLI failure must not collapse into generic overlap error"
            );
            assert!(
                reason.contains("Tier 2 DevMap CLI fallback failed:"),
                "{label} reason should identify CLI fallback failure, got: {reason}"
            );
        }

        assert_ne!(missing_reason, timeout_reason);
        assert_ne!(missing_reason, nonzero_reason);
        assert_ne!(timeout_reason, nonzero_reason);
        assert!(
            nonzero_reason.contains("parse panic: unexpected token"),
            "non-zero exit reason should preserve CLI stderr detail, got: {nonzero_reason}"
        );
    }
}
