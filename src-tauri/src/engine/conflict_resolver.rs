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
//!   - Plain imports added to one group (`.rs`, `.ts`/`.tsx`/`.js`/`.jsx`/`.mjs`/`.cjs`, `.py`, `.go`).
//!   - Structured manifests (`.json`, `.toml`) whose sides only added different keys or
//!     changed different values, checked by reading the merged file back.
//!   - Lockfiles that only gained packages (`Cargo.lock`, `package-lock.json`,
//!     `npm-shrinkwrap.json`, `yarn.lock`).
//! - **Tier 2 (DevMap symbol-disjoint source files)**:
//!   - Queries DevMap [`devmap_extract::model::Span`] ranges (including nested
//!     members inside containers such as `impl`, `class`, and `mod`) for the
//!     base file and verifies exact `content_hash` parity via
//!     [`devmap_extract::source_identity`].
//!   - Confirms `ours` and `theirs` edit the bodies of strictly disjoint symbols
//!     with no ancestor-descendant relationship (optionally combined with an
//!     additive import block or distinct new top-level declarations after the
//!     last symbol, which stay ahead of whatever follows them) with no
//!     declaration, container header, or inter-member preamble edits.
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
    /// Every [`IsolatedBaseExtractDir`] created on this thread.
    static TEST_BASE_EXTRACT_DIRS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The extraction directories created on this thread since the last call.
#[cfg(test)]
pub(crate) fn take_test_base_extract_dirs() -> Vec<PathBuf> {
    TEST_BASE_EXTRACT_DIRS.take()
}

/// Shortens the extraction deadline on this thread, for tests outside this module.
/// The one that uses it runs a shell script as `devmap`.
#[cfg(all(test, unix))]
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

impl ResolutionTier {
    /// What the rule goes by, for a person.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Tier1Imports => "added imports",
            Self::Tier1ManifestJson | Self::Tier1ManifestToml => "separate manifest keys",
            Self::Tier1Lockfile => "added lockfile packages",
            Self::Tier2DevMapSymbolDisjoint => "separate functions",
        }
    }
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

/// [`resolve_conflict_file_within`], with the reason when it is left unresolved.
pub(crate) fn resolve_with_budget(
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

    let Some(eol) = shared_eol([base, ours, theirs]) else {
        return unresolved("Mixed or changed line endings require manual resolution");
    };
    if [ours, theirs]
        .iter()
        .any(|side| side.ends_with('\n') != base.ends_with('\n'))
    {
        return unresolved("A changed final newline requires manual resolution");
    }

    let resolved = match try_tier1(key, [base, ours, theirs], eol) {
        Some(res) => Ok(res),
        None => try_tier2_devmap(repo, &key.path, [base, ours, theirs], eol, budget),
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

/// Tier 1 works on LF text and restores the file's own line ending at the end.
fn try_tier1(
    key: &ConflictFileKey,
    sides: [&str; 3],
    eol: &str,
) -> Option<(String, ResolutionTier)> {
    let [base, ours, theirs] = sides.map(|text| text.replace("\r\n", "\n"));
    let (merged, tier) = try_tier1_lf(key, &base, &ours, &theirs)?;
    Some((merged.replace('\n', eol), tier))
}

fn try_tier1_lf(
    key: &ConflictFileKey,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Option<(String, ResolutionTier)> {
    let path = Path::new(&key.path);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();

    // Tier 1c first: a lockfile is never merged as a plain .json or .toml.
    let lockfile = match file_name {
        "Cargo.lock" => Some(try_resolve_cargo_lock(base, ours, theirs)),
        "package-lock.json" | "npm-shrinkwrap.json" => {
            Some(try_resolve_package_lock(base, ours, theirs))
        }
        "yarn.lock" => Some(try_resolve_yarn_lock(base, ours, theirs)),
        // Another tool's lockfile, such as NuGet's `packages.lock.json`.
        name if name.to_ascii_lowercase().contains("lock.") => Some(None),
        _ => None,
    };
    if let Some(merged) = lockfile {
        return merged.map(|m| (m, ResolutionTier::Tier1Lockfile));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "json" => try_resolve_json_manifest(file_name, base, ours, theirs)
            .map(|m| (m, ResolutionTier::Tier1ManifestJson)),
        "toml" => try_resolve_toml_manifest(base, ours, theirs)
            .map(|m| (m, ResolutionTier::Tier1ManifestToml)),
        _ => {
            let lang = ImportLanguage::from_ext(&ext)?;
            try_resolve_pure_import_conflict(lang, base, ours, theirs)
                .map(|m| (m, ResolutionTier::Tier1Imports))
        }
    }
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

/// The one line ending all three versions use, or `None` when a file mixes
/// styles, holds a bare CR, or a side converted it. Writing such a merge back
/// would rewrite lines nobody changed.
fn shared_eol(texts: [&str; 3]) -> Option<&'static str> {
    let (mut lf, mut crlf) = (false, false);
    for text in texts {
        let mut previous = 0u8;
        for &byte in text.as_bytes() {
            if previous == b'\r' && byte != b'\n' {
                return None;
            }
            if byte == b'\n' {
                if previous == b'\r' {
                    crlf = true;
                } else {
                    lf = true;
                }
            }
            previous = byte;
        }
        if previous == b'\r' {
            return None;
        }
    }
    match (lf, crlf) {
        (true, true) => None,
        (_, crlf) => Some(if crlf { "\r\n" } else { "\n" }),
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

/// Whether `line` is one plain import and nothing else, so that a new line can
/// go before or after it without changing what the program does.
///
/// Refused: anything run for its side effects (`import './polyfill'`, Go `_` and
/// `.` imports, `from __future__`), several statements on one line, and a line
/// carrying a comment, which may be a directive such as `# type: ignore`.
fn is_plain_import(lang: ImportLanguage, line: &str, in_go_block: bool) -> bool {
    let line = line.trim();
    let slash_comment = line.contains("//") || line.contains("/*") || line.contains("*/");
    match lang {
        ImportLanguage::JsTs => {
            let body = line.strip_suffix(';').unwrap_or(line).trim_end();
            !slash_comment
                && line.starts_with("import ")
                && line.contains(" from ")
                && !body.contains(';')
                && (body.ends_with('\'') || body.ends_with('"'))
                && balanced_delimiters(line)
        }
        ImportLanguage::Rust => {
            !slash_comment
                && line.starts_with("use ")
                && line.strip_suffix(';').is_some_and(|l| !l.contains(';'))
                && balanced_delimiters(line)
        }
        ImportLanguage::Python => {
            if line.contains(['#', ';', '(', ')', '\\']) || line.starts_with("from __future__ ") {
                return false;
            }
            match line.strip_prefix("from ") {
                Some(rest) => rest
                    .split_once(" import ")
                    .is_some_and(|(_, names)| !names.trim().is_empty()),
                None => line
                    .strip_prefix("import ")
                    .is_some_and(|rest| !rest.trim().is_empty()),
            }
        }
        ImportLanguage::Go => {
            let spec = if in_go_block {
                line
            } else {
                match line.strip_prefix("import ") {
                    Some(spec) => spec.trim(),
                    None => return false,
                }
            };
            let path = match spec.split_once(' ') {
                Some((alias, path)) => {
                    if alias == "_" || !alias.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    {
                        return false;
                    }
                    path.trim()
                }
                None => spec,
            };
            !slash_comment
                && path.len() > 2
                && path
                    .strip_prefix('"')
                    .and_then(|p| p.strip_suffix('"'))
                    .is_some_and(|p| !p.contains('"'))
        }
    }
}

/// The names one import line touches.
#[derive(Debug, Default)]
struct ImportNames {
    /// What the rest of the file can call because of it.
    binds: HashSet<String>,
    /// What it looks up on the way, or sets as well: the first part of a Rust
    /// path, and the submodule `a` of `from .a import b`, which an
    /// `__init__.py` gains as an attribute.
    also: HashSet<String>,
}

/// The names of a plain import, or `None` when the line does not say them, as
/// with `import *`, or when it does more than import.
fn import_names(lang: ImportLanguage, line: &str) -> Option<ImportNames> {
    let line = line.trim();
    let in_go_block = lang == ImportLanguage::Go && !line.starts_with("import ");
    if !is_plain_import(lang, line, in_go_block) {
        return None;
    }
    let mut names = ImportNames::default();
    match lang {
        ImportLanguage::Python => {
            let from = line.strip_prefix("from ").map(|l| l.split_once(" import "));
            if let Some(Some((module, items))) = from {
                let submodule = module.trim().strip_prefix('.').unwrap_or_default();
                let submodule = submodule.split('.').next().unwrap_or_default().trim();
                names
                    .also
                    .extend((!submodule.is_empty()).then(|| submodule.to_string()));
                for item in items.split(',') {
                    names.binds.insert(bound_name(item)?);
                }
            } else {
                for item in line.strip_prefix("import ")?.split(',') {
                    // `import a.b` brings in `a`.
                    let item = match item.split_whitespace().count() {
                        1 => item.split('.').next()?,
                        _ => item,
                    };
                    names.binds.insert(bound_name(item)?);
                }
            }
        }
        ImportLanguage::JsTs => {
            let body = line.strip_suffix(';').unwrap_or(line).trim_end();
            let quote = body.chars().next_back()?;
            let module = body.strip_suffix(quote)?.rfind(quote)?;
            let clause = body[..module].trim_end().strip_suffix(" from")?;
            let clause = clause.strip_prefix("import ")?.trim();
            let clause = clause.strip_prefix("type ").unwrap_or(clause).trim();
            let (whole, named) = match clause.split_once('{') {
                Some((whole, named)) => {
                    let whole = whole.trim();
                    let whole = match whole {
                        "" => whole,
                        _ => whole.strip_suffix(',')?,
                    };
                    (whole, named.strip_suffix('}')?)
                }
                None => (clause, ""),
            };
            for item in whole.split(',').filter(|_| !whole.is_empty()) {
                let item = item.trim();
                names
                    .binds
                    .insert(bound_name(item.strip_prefix("* as ").unwrap_or(item))?);
            }
            for item in named.split(',').filter(|item| !item.trim().is_empty()) {
                let words: Vec<&str> = item.split_whitespace().collect();
                let words = match words[..] {
                    // `type a` and `type a as b`, but not `type as b`.
                    ["type", _] | ["type", _, _, _] => &words[1..],
                    _ => &words[..],
                };
                names.binds.insert(bound_name(&words.join(" "))?);
            }
        }
        ImportLanguage::Rust => {
            let tree = line.strip_prefix("use ")?.strip_suffix(';')?;
            rust_import_names(tree, None, &mut names)?;
        }
        ImportLanguage::Go => {
            let spec = line.strip_prefix("import ").unwrap_or(line).trim();
            let name = match spec.split_once(' ') {
                Some((alias, _)) => alias,
                None => {
                    let mut parts = spec.trim_matches('"').rsplit('/');
                    let last = parts.next()?;
                    let version = last.strip_prefix('v').is_some_and(|digits| {
                        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
                    });
                    // `math/rand/v2` is `rand`. A last part that is no name, as
                    // in `gopkg.in/yaml.v3`, does not say what the package is.
                    match version {
                        true => parts.next().unwrap_or(last),
                        false => last,
                    }
                }
            };
            names.binds.insert(bound_name(name)?);
        }
    }
    Some(names)
}

/// The name that `a` or `a as b` brings in.
fn bound_name(item: &str) -> Option<String> {
    let words: Vec<&str> = item.split_whitespace().collect();
    let name = match words[..] {
        [name] | [_, "as", name] => name,
        _ => return None,
    };
    let part_of_name = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let starts = name.chars().next().is_some_and(|c| !c.is_numeric());
    (starts && name.chars().all(part_of_name)).then(|| name.to_string())
}

/// Adds what `tree` of a `use` brings in. `parent` is the path in front of it.
/// `*` and `as _` bring in names that are not written there.
fn rust_import_names(tree: &str, parent: Option<&str>, names: &mut ImportNames) -> Option<()> {
    let tree = tree.trim();
    let (path, group) = match tree.split_once('{') {
        Some((path, group)) => (path.trim(), Some(group.strip_suffix('}')?)),
        None => (tree, None),
    };
    if parent.is_none() && (group.is_some() || path.contains("::")) {
        // Another import can bring in what this path starts with.
        let root = path.split("::").next().unwrap_or_default().trim();
        if !matches!(root, "" | "crate" | "self" | "super") {
            names.also.insert(root.to_string());
        }
    }
    let Some(group) = group else {
        let name = match path.rsplit("::").next()? {
            "self" => parent?.to_string(),
            last => bound_name(last)?,
        };
        return (name != "_").then(|| {
            names.binds.insert(name);
        });
    };
    let parent = match path.strip_suffix("::") {
        Some(path) => path.rsplit("::").next(),
        None if path.is_empty() => None,
        None => return None,
    };
    let mut depth = 0;
    let parts = group.split(|c| {
        depth += (c == '{') as i32 - (c == '}') as i32;
        c == ',' && depth == 0
    });
    for part in parts.filter(|part| !part.trim().is_empty()) {
        rust_import_names(part, parent, names)?;
    }
    Some(())
}

/// The names that only ours, and only theirs, newly imports.
///
/// `None` when a line that a side added or removed does not say its names, or when
/// the two sides bring in one name from two places: whichever import came last
/// would serve both.
fn new_import_names(
    lang: ImportLanguage,
    base: &[&str],
    ours: &[&str],
    theirs: &[&str],
) -> Option<[HashSet<String>; 2]> {
    let imports_nothing = |line: &&&str| {
        let line = line.trim();
        // Code can follow a comment that ends on its line.
        let comment = !line.contains("*/") || line.find("*/") == Some(line.len() - 2);
        is_preamble_line(lang, line) && comment
            || lang == ImportLanguage::Go && matches!(line, "import (" | ")")
    };
    if ours == theirs {
        return Some(Default::default());
    }
    let changed = |from: &[&str], to: &[&str]| -> Option<Vec<(String, ImportNames)>> {
        to.iter()
            .filter(|line| !from.contains(line) && !imports_nothing(line))
            .map(|line| Some((line.to_string(), import_names(lang, line)?)))
            .collect()
    };
    for side in [ours, theirs] {
        changed(side, base)?;
    }
    let (ours, theirs) = (changed(base, ours)?, changed(base, theirs)?);
    let clash = |a: &ImportNames, b: &ImportNames| {
        !a.binds.is_disjoint(&b.binds)
            || !a.binds.is_disjoint(&b.also)
            || !a.also.is_disjoint(&b.binds)
    };
    if ours
        .iter()
        .any(|(line, a)| theirs.iter().any(|(other, b)| line != other && clash(a, b)))
    {
        return None;
    }
    // A line both sides added means the same to both.
    let alone = |side: &[(String, ImportNames)], other: &[(String, ImportNames)]| {
        side.iter()
            .filter(|(line, _)| other.iter().all(|(known, _)| known != line))
            .flat_map(|(_, names)| names.binds.iter().cloned())
            .collect()
    };
    Some([alone(&ours, &theirs), alone(&theirs, &ours)])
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

/// The line after the import section at the top of a file, including a Go
/// block's closing `)`. `None` without one, or when it cannot be read line by line.
fn import_section_end(lang: ImportLanguage, lines: &[&str]) -> Option<usize> {
    let mut i = lines
        .iter()
        .position(|line| !is_preamble_line(lang, line.trim()))?;

    if lang == ImportLanguage::Go && lines[i].trim() == "import (" {
        let close = lines[i..].iter().position(|line| line.trim() == ")")?;
        return Some(i + close + 1);
    }

    let mut end = None;
    while i < lines.len() {
        let line = lines[i].trim();
        if is_single_line_import(lang, line) {
            end = Some(i + 1);
        } else if !line.is_empty() {
            // A multi-line import right after others: fail closed.
            if looks_like_import_start(lang, line) {
                return None;
            }
            break;
        }
        i += 1;
    }
    end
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

/// Merges files in which both sides did nothing but add plain imports to the
/// same group, a run of imports with no blank line or anything else in it.
///
/// The imports already there keep their order and nothing leaves its group. The
/// result is sorted when the whole group is sorted on both sides. Otherwise new
/// lines stay after the import they were written behind, in the order their side
/// wrote them. Every other shape is `None`.
fn merge_added_imports<'a>(
    lang: ImportLanguage,
    base: &[&'a str],
    ours: &[&'a str],
    theirs: &[&'a str],
) -> Option<Vec<&'a str>> {
    let shortest = base.len().min(ours.len()).min(theirs.len());
    let prefix = (0..shortest)
        .take_while(|&i| base[i] == ours[i] && base[i] == theirs[i])
        .count();
    let suffix = (1..=shortest - prefix)
        .take_while(|&i| {
            let last = base[base.len() - i];
            last == ours[ours.len() - i] && last == theirs[theirs.len() - i]
        })
        .count();
    let changed = |side: &[&'a str]| side.split_at(side.len() - suffix).0[prefix..].to_vec();
    let (base_changed, ours_changed, theirs_changed) =
        (changed(base), changed(ours), changed(theirs));
    if ours_changed == base_changed || theirs_changed == base_changed {
        return None;
    }

    let (above, below) = (&base[..prefix], base.split_at(base.len() - suffix).1);
    let open_go_block = above
        .iter()
        .rposition(|line| line.trim() == "import (")
        .is_some_and(|at| above[at..].iter().all(|line| line.trim() != ")"))
        && below.iter().any(|line| line.trim() == ")");
    let in_go_block = lang == ImportLanguage::Go && open_go_block;

    let indent = |line: &str| line.len() - line.trim_start().len();
    let sample = *ours_changed.first().or(theirs_changed.first())?;
    let indentation = &sample[..indent(sample)];
    let belongs = |line: &&&str| {
        line[..indent(line)] == *indentation && is_plain_import(lang, line, in_go_block)
    };
    if ![&base_changed, &ours_changed, &theirs_changed]
        .iter()
        .all(|lines| lines.iter().all(|line| belongs(&line)))
    {
        return None;
    }

    // The rest of the group, unchanged on both sides.
    let start = prefix - above.iter().rev().take_while(belongs).count();
    let end = below.iter().take_while(belongs).count();
    let group = |lines: &[&'a str]| -> Vec<&'a str> {
        [&base[start..prefix], lines, &below[..end]].concat()
    };
    let (was, ours, theirs) = (
        group(&base_changed),
        group(&ours_changed),
        group(&theirs_changed),
    );
    let known: HashSet<&str> = was.iter().copied().collect();
    let repeats = |lines: &Vec<&str>| lines.iter().collect::<HashSet<_>>().len() != lines.len();
    if [&was, &ours, &theirs].into_iter().any(repeats)
        || [&ours, &theirs]
            .iter()
            .any(|side| !side.iter().filter(|l| known.contains(**l)).eq(was.iter()))
    {
        return None;
    }
    new_import_names(lang, &was, &ours, &theirs)?;

    // Sorted only where both sides are: importing a module can run it, and in
    // Python the last import of a name wins.
    let merged = merged_order(&was, &ours, &theirs, false)?;

    // A comment, attribute or directive right above the group belongs to the
    // line under it, so that line must stay first.
    let attached = base[..start]
        .last()
        .is_some_and(|line| !line.trim().is_empty() && line.trim() != "import (");
    // An import there that is not plain, such as `import './polyfill'`, is one
    // that has to run before or after others.
    let runs_first = base[..start].last().is_some_and(|line| {
        let line = line.trim_start();
        ["import ", "import\"", "import'", "from ", "use "]
            .iter()
            .any(|start| line.starts_with(start))
            && line.trim_end() != "import ("
    });
    if runs_first {
        return None;
    }
    let first = merged.first();
    if attached && (first != ours.first() || first != theirs.first()) {
        return None;
    }
    Some([&base[..start], &merged, &below[end..]].concat())
}

/// The import sections of three versions, merged, and where each one ends.
/// A section only one side changed is taken as that side wrote it.
fn merge_import_header<'a>(
    lang: ImportLanguage,
    base: &[&'a str],
    ours: &[&'a str],
    theirs: &[&'a str],
) -> Option<(Vec<&'a str>, usize, usize, usize)> {
    let (b_end, o_end, t_end) = (
        import_section_end(lang, base)?,
        import_section_end(lang, ours)?,
        import_section_end(lang, theirs)?,
    );
    let (b, o, t) = (&base[..b_end], &ours[..o_end], &theirs[..t_end]);
    let merged = if o == b || o == t {
        t.to_vec()
    } else if t == b {
        o.to_vec()
    } else {
        merge_added_imports(lang, b, o, t)?
    };
    Some((merged, b_end, o_end, t_end))
}

fn try_resolve_pure_import_conflict(
    lang: ImportLanguage,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Option<String> {
    let lines = |text| str::split(text, '\n').collect::<Vec<_>>();
    merge_added_imports(lang, &lines(base), &lines(ours), &lines(theirs))
        .map(|merged| merged.join("\n"))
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

/// `text` as one JSON value, refused when an object in it names a key twice.
pub(crate) fn json_without_duplicate_keys(
    text: &str,
) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::from_str::<OrderedJson>(text)?;
    serde_json::from_str(text)
}

/// Parses `text` only when writing it back gives the same bytes. Anything else
/// (inline arrays, unusual number or escape spellings, uneven indentation) would
/// be reformatted by a merge.
fn parse_exact_json(text: &str) -> Option<OrderedJson> {
    let value: OrderedJson = serde_json::from_str(text).ok()?;
    (render_json(&value, json_indent(text), text.ends_with('\n'))? == text).then_some(value)
}

/// The whitespace in front of the first indented line.
fn json_indent(text: &str) -> &str {
    text.lines()
        .filter_map(|line| line.strip_suffix(line.trim_start()))
        .find(|indent| !indent.is_empty())
        .unwrap_or("  ")
}

fn render_json(value: &OrderedJson, indent: &str, trailing_newline: bool) -> Option<String> {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut out, formatter,
        ))
        .ok()?;
    if trailing_newline {
        out.push(b'\n');
    }
    String::from_utf8(out).ok()
}

/// Renders a merge of three texts that all use the indentation of `base`.
fn merge_json_text(
    [base, ours, theirs]: [&str; 3],
    merge: impl FnOnce(&OrderedJson, &OrderedJson, &OrderedJson) -> Option<OrderedJson>,
) -> Option<String> {
    let indent = json_indent(base);
    if json_indent(ours) != indent || json_indent(theirs) != indent {
        return None;
    }
    let values = [base, ours, theirs].map(parse_exact_json);
    let [Some(b), Some(o), Some(t)] = &values else {
        return None;
    };
    let merged = merge(b, o, t)?;
    render_json(&merged, indent, base.ends_with('\n'))
}

fn try_resolve_json_manifest(
    file_name: &str,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Option<String> {
    let order = if file_name == "package.json" {
        KeyOrder::PackageJson
    } else {
        KeyOrder::Matters
    };
    let sides = [base, ours, theirs];
    merge_exactly(sides, json_entries, || {
        merge_json_text(sides, |b, o, t| merge_json_value(b, o, t, order))
            .into_iter()
            .collect()
    })
}

/// Whether a key can mean something else after another key than before it.
#[derive(Clone, Copy, PartialEq)]
enum KeyOrder {
    Free,
    /// The top level of a `package.json`: free, like its maps of packages and
    /// scripts, but `exports`, `jest.moduleNameMapper` and others match in order.
    PackageJson,
    Matters,
}

impl KeyOrder {
    /// The order rule inside `key`.
    fn within(self, key: &str) -> Self {
        let free = matches!(
            key,
            "dependencies"
                | "devDependencies"
                | "peerDependencies"
                | "peerDependenciesMeta"
                | "optionalDependencies"
                | "scripts"
                | "engines"
        );
        match self {
            Self::Free => Self::Free,
            Self::PackageJson if free => Self::Free,
            _ => Self::Matters,
        }
    }
}

/// Merges by key what [`merge_exactly`] has found to be additions and changed
/// values. Keys that both sides put in the same place are `None` where their
/// order matters, because nothing says which comes first.
fn merge_json_value(
    base: &OrderedJson,
    ours: &OrderedJson,
    theirs: &OrderedJson,
    order: KeyOrder,
) -> Option<OrderedJson> {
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
    let (b_keys, o_keys, t_keys) = (json_keys(b), json_keys(o), json_keys(t));
    let mut merged = Vec::new();
    for key in merged_order(&b_keys, &o_keys, &t_keys, order == KeyOrder::Matters)? {
        let b = b_index.get(key).map(|&at| &b[at].1);
        let o = o_index.get(key).map(|&at| &o[at].1);
        let t = t_index.get(key).map(|&at| &t[at].1);
        let value = match (b, o, t) {
            (b, Some(o), t) if t == b => o.clone(),
            (b, o, Some(t)) if o == b => t.clone(),
            (Some(b), Some(o), Some(t)) => merge_json_value(b, o, t, order.within(key))?,
            _ => return None,
        };
        merged.push((key.to_string(), value));
    }
    Some(OrderedJson::Object(merged))
}

/// The most entries one side may touch. Every one is compared with every one of
/// the other side; a larger change is a person's to merge.
const MAX_EDITS_PER_SIDE: usize = 1_000;

/// One key or table of a structured file.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    /// The keys leading to it.
    path: Vec<String>,
    /// A `[table]` line rather than a key.
    is_header: bool,
    /// The table it is written under; a table's own path for its header.
    section: Vec<String>,
    /// The value as written; empty for a table, whose keys are entries.
    value: String,
    /// What the value names: its strings, and any keys inside its arrays.
    names: Vec<String>,
    /// The comments above, beside and inside it.
    comments: Vec<String>,
    /// The array of tables it is part of. A changed one shows no more than that
    /// its tables differ, not whether one was moved or removed.
    table_array: Option<Vec<String>>,
}

/// An entry one side added or changed.
#[derive(Debug, PartialEq)]
struct Edit<'a> {
    entry: &'a Entry,
    added: bool,
    touches_comment: bool,
}

/// What turns `from` into `to`, in file order. `None` unless that is only added
/// entries and changed values: nothing removed, renamed or moved.
fn additive_edits<'a>(from: &[Entry], to: &'a [Entry]) -> Option<Vec<Edit<'a>>> {
    let arrays: HashSet<_> = from.iter().filter_map(|e| e.table_array.as_ref()).collect();
    let mut left = from.iter().peekable();
    let mut edits = Vec::new();
    for entry in to {
        let was = left.next_if(|was| was.path == entry.path && was.is_header == entry.is_header);
        if was == Some(entry) {
            continue;
        }
        let in_old_array = entry
            .table_array
            .as_ref()
            .is_some_and(|array| arrays.contains(array));
        // Without a path: what belongs to the file rather than to an entry.
        if in_old_array || entry.path.is_empty() || edits.len() == MAX_EDITS_PER_SIDE {
            return None;
        }
        edits.push(Edit {
            entry,
            added: was.is_none(),
            touches_comment: was.map_or(&[][..], |was| &was.comments) != entry.comments,
        });
    }
    left.next().is_none().then_some(edits)
}

/// Resolves a structured file whose sides each only added entries or changed
/// values, touching neither the same entry, nor one the other's change names, nor
/// a comment in a table the other touched.
///
/// `candidates` builds the merged text. The first is taken that reads back as
/// `ours` plus exactly the edits of `theirs`, and as `theirs` plus exactly the
/// edits of `ours`: the check does not depend on how the text was merged.
fn merge_exactly(
    sides: [&str; 3],
    entries: impl Fn(&str) -> Option<Vec<Entry>>,
    candidates: impl FnOnce() -> Vec<String>,
) -> Option<String> {
    let [Some(b), Some(o), Some(t)] = sides.map(&entries) else {
        return None;
    };
    let ours = additive_edits(&b, &o)?;
    let theirs = additive_edits(&b, &t)?;
    if !edits_are_independent(&ours, &theirs) {
        return None;
    }
    candidates().into_iter().find(|merged| {
        entries(merged).is_some_and(|merged| {
            additive_edits(&o, &merged).as_ref() == Some(&theirs)
                && additive_edits(&t, &merged).as_ref() == Some(&ours)
        })
    })
}

/// The entries of a strict JSON object. A file with comments or trailing commas
/// has none.
fn json_entries(text: &str) -> Option<Vec<Entry>> {
    fn names(value: &OrderedJson, out: &mut Vec<String>) -> bool {
        match value {
            OrderedJson::Scalar(value) => {
                out.extend(value.as_str().map(str::to_string));
                false
            }
            OrderedJson::Array(items) => {
                items.iter().fold(false, |any, item| names(item, out) | any)
            }
            OrderedJson::Object(entries) => {
                for (key, value) in entries {
                    out.push(key.clone());
                    names(value, out);
                }
                true
            }
        }
    }
    fn walk(
        object: &[(String, OrderedJson)],
        path: &mut Vec<String>,
        out: &mut Vec<Entry>,
    ) -> Option<()> {
        for (key, value) in object {
            path.push(key.clone());
            let mut entry = Entry {
                path: path.clone(),
                is_header: false,
                section: Vec::new(),
                value: String::new(),
                names: Vec::new(),
                comments: Vec::new(),
                table_array: None,
            };
            if let OrderedJson::Object(entries) = value {
                out.push(entry);
                walk(entries, path, out)?;
            } else {
                entry.value = serde_json::to_string(value).ok()?;
                entry.table_array = names(value, &mut entry.names).then(|| path.clone());
                out.push(entry);
            }
            path.pop();
        }
        Some(())
    }
    let OrderedJson::Object(object) = parse_exact_json(text)? else {
        return None;
    };
    let mut out = Vec::new();
    walk(&object, &mut Vec::new(), &mut out)?;
    Some(out)
}

/// Whether text names `name` as a whole word.
fn mentions(text: &str, name: &str) -> bool {
    let part_of_word = |c: char| c.is_alphanumeric() || c == '_';
    !name.is_empty()
        && text.match_indices(name).any(|(at, _)| {
            !text[..at].chars().next_back().is_some_and(part_of_word)
                && !text[at + name.len()..]
                    .chars()
                    .next()
                    .is_some_and(part_of_word)
        })
}

/// Whether the two sides can be merged without one changing what the other relied
/// on: they touch different entries, neither names an entry the other touched
/// (such as a feature that turns on a dependency), and a table whose comments one
/// side edits is left alone by the other.
fn edits_are_independent(ours: &[Edit], theirs: &[Edit]) -> bool {
    let collide = |o: &Edit, t: &Edit| {
        (o.entry.path == t.entry.path && o.entry.is_header == t.entry.is_header)
            || ((o.touches_comment || t.touches_comment) && o.entry.section == t.entry.section)
    };
    if ours.iter().any(|o| theirs.iter().any(|t| collide(o, t))) {
        return false;
    }

    /// An edit together with the ones inside the table it added.
    struct Change<'a> {
        path: &'a [String],
        keys: Vec<&'a String>,
        names: Vec<&'a String>,
    }
    fn changes<'a>(edits: &[Edit<'a>]) -> Vec<Change<'a>> {
        let mut changes: Vec<Change> = Vec::new();
        for edit in edits {
            let path = &edit.entry.path;
            let inside = |change: &&mut Change| path.starts_with(change.path);
            match changes.iter_mut().find(inside).filter(|_| edit.added) {
                Some(change) => {
                    change.keys.extend(&path[change.path.len()..]);
                    change.names.extend(&edit.entry.names);
                }
                None => changes.push(Change {
                    path,
                    keys: Vec::new(),
                    names: edit.entry.names.iter().collect(),
                }),
            }
        }
        changes
    }
    let names = |a: &Change, b: &Change| {
        a.path.last() == b.path.last()
            || a.keys.iter().any(|key| b.path.contains(key))
            || a.names.iter().any(|text| {
                let mut entries = b.path.iter().chain(b.keys.iter().copied());
                entries.any(|name| mentions(text, name))
            })
    };
    let (ours, theirs) = (changes(ours), changes(theirs));
    !ours
        .iter()
        .any(|o| theirs.iter().any(|t| names(o, t) || names(t, o)))
}

fn json_keys(entries: &[(String, OrderedJson)]) -> Vec<&str> {
    entries.iter().map(|(key, _)| key.as_str()).collect()
}

/// The items of `ours` and `theirs` in one order that keeps each side's own.
///
/// Items both sides have follow the side that moved them. An item only one side
/// has stays behind the shared item it followed there, and two sorted sides give
/// a sorted result. `None` when both sides moved shared items differently, or,
/// where order matters, when both put an item in the same place and nothing says
/// which comes first.
fn merged_order<'a>(
    base: &[&str],
    ours: &[&'a str],
    theirs: &[&'a str],
    order_matters: bool,
) -> Option<Vec<&'a str>> {
    let in_ours: HashSet<&str> = ours.iter().copied().collect();
    let shared: HashSet<&str> = theirs
        .iter()
        .copied()
        .filter(|item| in_ours.contains(item))
        .collect();
    let shared_of = |side: &[&'a str]| -> Vec<&'a str> {
        side.iter()
            .copied()
            .filter(|item| shared.contains(item))
            .collect()
    };
    let (ours_order, theirs_order) = (shared_of(ours), shared_of(theirs));
    let base_order = base.iter().filter(|item| shared.contains(**item));
    let spine = if ours_order == theirs_order || base_order.clone().eq(theirs_order.iter()) {
        ours_order
    } else if base_order.eq(ours_order.iter()) {
        theirs_order
    } else {
        return None;
    };

    let own = |side: &[&'a str]| {
        let mut after: BTreeMap<Option<&'a str>, Vec<&'a str>> = BTreeMap::new();
        let mut previous = None;
        for &item in side {
            if shared.contains(item) {
                previous = Some(item);
            } else {
                after.entry(previous).or_default().push(item);
            }
        }
        after
    };
    let (ours_own, theirs_own) = (own(ours), own(theirs));
    if order_matters && ours_own.keys().any(|at| theirs_own.contains_key(at)) {
        return None;
    }

    let mut order = Vec::with_capacity(ours.len() + theirs.len());
    for at in std::iter::once(None).chain(spine.into_iter().map(Some)) {
        order.extend(at);
        order.extend(ours_own.get(&at).into_iter().flatten());
        order.extend(theirs_own.get(&at).into_iter().flatten());
    }
    if !order_matters && ours.is_sorted() && theirs.is_sorted() {
        order.sort_unstable();
    }
    Some(order)
}

/// The tables and keys of a TOML file in the order they are written, with the
/// comments that belong to each: those above it and at the end of its last line.
/// `None` for an inline table over several lines, whose comments this would miss.
fn toml_entries(text: &str) -> Option<Vec<Entry>> {
    use std::ops::Range;
    use toml_edit::{Item, Key, Table, Value};

    /// A table header or key, with its value, at its place in the file.
    type Written = (Range<usize>, Vec<Entry>);

    struct Walk<'t> {
        text: &'t str,
        out: Vec<Written>,
    }

    /// Collects what a value names; `true` when it holds a table.
    fn names(value: &Value, out: &mut Vec<String>) -> bool {
        match value {
            Value::String(text) => out.push(text.value().clone()),
            Value::Array(items) => {
                return items.iter().fold(false, |any, item| names(item, out) | any)
            }
            Value::InlineTable(table) => {
                for (key, value) in table.iter() {
                    out.push(key.to_string());
                    names(value, out);
                }
                return true;
            }
            _ => {}
        }
        false
    }

    impl Walk<'_> {
        fn value(&self, entry: &Entry, value: &Value, out: &mut Vec<Entry>) -> Option<()> {
            let raw = &self.text[value.span()?];
            let mut entry = entry.clone();
            match value {
                Value::InlineTable(table) => {
                    if raw.contains('\n') {
                        return None;
                    }
                    out.push(entry.clone());
                    for (key, value) in table.iter() {
                        let mut path = entry.path.clone();
                        path.push(key.to_string());
                        let inner = Entry {
                            path,
                            ..entry.clone()
                        };
                        self.value(&inner, value, out)?;
                    }
                }
                _ => {
                    entry.value = raw.to_string();
                    if names(value, &mut entry.names) && entry.table_array.is_none() {
                        entry.table_array = Some(entry.path.clone());
                    }
                    if value.is_array() {
                        let comments = raw.lines().filter(|line| line.contains('#'));
                        entry.comments.extend(comments.map(str::to_string));
                    }
                    out.push(entry);
                }
            }
            Some(())
        }

        /// `section` is the entry of the table header that `table` is under.
        fn table(&mut self, table: &Table, section: &Entry, path: &[String]) -> Option<()> {
            for (name, item) in table.iter() {
                let key: &Key = table.key(name)?;
                let mut path = path.to_vec();
                path.push(name.to_string());
                let entry = Entry {
                    path: path.clone(),
                    is_header: false,
                    ..section.clone()
                };
                match item {
                    Item::None => {}
                    Item::Value(value) => {
                        let at = key.span()?.start..value.span()?.end;
                        let mut entries = Vec::new();
                        self.value(&entry, value, &mut entries)?;
                        self.out.push((at, entries));
                    }
                    // `a.b = 1` is written under the header that `a` is under.
                    Item::Table(inner) if inner.is_dotted() => self.table(inner, section, &path)?,
                    Item::Table(inner) => self.header(inner, path, section.table_array.clone())?,
                    Item::ArrayOfTables(tables) => {
                        for (at, inner) in tables.iter().enumerate() {
                            let array = section.table_array.clone().unwrap_or(path.clone());
                            let mut path = path.clone();
                            path.push(format!("#{at}"));
                            self.header(inner, path, Some(array))?;
                        }
                    }
                }
            }
            Some(())
        }

        fn header(
            &mut self,
            table: &Table,
            path: Vec<String>,
            table_array: Option<Vec<String>>,
        ) -> Option<()> {
            let header = Entry {
                path: path.clone(),
                is_header: true,
                section: path.clone(),
                value: String::new(),
                names: Vec::new(),
                comments: Vec::new(),
                table_array,
            };
            if !table.is_implicit() {
                self.out.push((table.span()?, vec![header.clone()]));
            }
            self.table(table, &header, &path)
        }
    }

    let document = toml_edit::Document::parse(text).ok()?;
    let mut walk = Walk {
        text,
        out: Vec::new(),
    };
    let file = Entry {
        path: Vec::new(),
        is_header: true,
        section: Vec::new(),
        value: String::new(),
        names: Vec::new(),
        comments: Vec::new(),
        table_array: None,
    };
    walk.table(document.as_table(), &file, &[])?;
    // Comments after the last entry belong to no entry.
    walk.out.push((text.len()..text.len(), vec![file]));
    walk.out.sort_by_key(|(at, _)| at.start);

    let comment = |line: &str| {
        let line = line.trim();
        line.starts_with('#').then(|| line.to_string())
    };
    let mut end = 0;
    for at in 0..walk.out.len() {
        let start = walk.out[at].0.start;
        let mut between = text.get(end..start)?.split('\n');
        if at > 0 {
            let beside = between.next().and_then(comment);
            walk.out[at - 1].1[0].comments.extend(beside);
        }
        walk.out[at].1[0]
            .comments
            .extend(between.filter_map(comment));
        end = walk.out[at].0.end;
    }
    Some(walk.out.into_iter().flat_map(|(_, entry)| entry).collect())
}

/// Merges line by line, so comments, order and formatting stay as each side wrote
/// them.
fn try_resolve_toml_manifest(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let sides = [base, ours, theirs];
    merge_exactly(sides, toml_entries, || {
        // Where both sides added lines at one point, a new key must come before a
        // new table, and only one of the two orders reads that way.
        [(ours, theirs), (theirs, ours)]
            .into_iter()
            .filter_map(|(first, second)| merge_lines(base, first, second))
            .filter(|merged| adds_up(sides, merged))
            .collect()
    })
}

/// Whether `merged` has every line as often as both changes together make it,
/// blank lines included.
fn adds_up([base, ours, theirs]: [&str; 3], merged: &str) -> bool {
    let lines = |a: &'_ str, b: &'_ str| -> Vec<String> {
        let mut lines: Vec<String> = a
            .split('\n')
            .chain(b.split('\n'))
            .map(str::to_string)
            .collect();
        lines.sort_unstable();
        lines
    };
    lines(merged, base) == lines(ours, theirs)
}

/// Applies the line changes of both sides to `base`. `None` when they touch the
/// same lines or make the same change, unless both only add at that point: `first`
/// then goes first.
fn merge_lines(base: &str, first: &str, second: &str) -> Option<String> {
    let [base, first, second] = [base, first, second].map(|t| t.split('\n').collect::<Vec<_>>());
    let first = compute_line_hunks(&base, &first, 0)?;
    let second = compute_line_hunks(&base, &second, 0)?;
    if second.iter().any(|hunk| first.contains(hunk)) {
        return None;
    }
    let mut hunks: Vec<(usize, LineHunk)> = first.into_iter().map(|h| (0, h)).collect();
    hunks.extend(second.into_iter().map(|h| (1, h)));
    hunks.sort_by_key(|(side, h)| (h.base_start, h.base_end, *side));

    let mut out: Vec<&str> = Vec::new();
    let mut cursor = 0;
    for (_, hunk) in &hunks {
        if hunk.base_start < cursor {
            return None;
        }
        out.extend(&base[cursor..hunk.base_start]);
        out.extend(hunk.replacement.iter().map(String::as_str));
        cursor = hunk.base_end;
    }
    out.extend(&base[cursor..]);
    Some(out.join("\n"))
}

// ── Tier 1c: Lockfiles ───────────────────────────────────────────────────────
//
// A lockfile is merged only when both sides did nothing but gain packages. Once
// a side removed or changed one, no text merge can tell whether what the other
// side added still resolves against it, so that is left for a person.

/// `(b, o, t)` of an entry that nobody removed or changed, or that is new.
fn gained<T: PartialEq + Clone>(
    base: Option<&T>,
    ours: Option<&T>,
    theirs: Option<&T>,
) -> Option<T> {
    match (base, ours, theirs) {
        (_, Some(o), Some(t)) if o == t => Some(o.clone()),
        (None, Some(new), None) | (None, None, Some(new)) => Some(new.clone()),
        _ => None,
    }
}

/// Merges two objects member by member. A member either side removed is `None`.
fn merge_members(
    base: &OrderedJson,
    ours: &OrderedJson,
    theirs: &OrderedJson,
    member: impl Fn(
        &str,
        Option<&OrderedJson>,
        Option<&OrderedJson>,
        Option<&OrderedJson>,
    ) -> Option<OrderedJson>,
) -> Option<OrderedJson> {
    let (OrderedJson::Object(b), OrderedJson::Object(o), OrderedJson::Object(t)) =
        (base, ours, theirs)
    else {
        return None;
    };
    let index = |side: &[(String, OrderedJson)]| -> BTreeMap<String, OrderedJson> {
        side.iter().cloned().collect()
    };
    let (b_index, o_index, t_index) = (index(b), index(o), index(t));
    if b_index
        .keys()
        .any(|key| !o_index.contains_key(key) || !t_index.contains_key(key))
    {
        return None;
    }
    merged_order(&json_keys(b), &json_keys(o), &json_keys(t), false)?
        .into_iter()
        .map(|key| {
            member(key, b_index.get(key), o_index.get(key), t_index.get(key))
                .map(|value| (key.to_string(), value))
        })
        .collect::<Option<Vec<_>>>()
        .map(OrderedJson::Object)
}

fn try_resolve_package_lock(base: &str, ours: &str, theirs: &str) -> Option<String> {
    fn gain_all(
        _: &str,
        b: Option<&OrderedJson>,
        o: Option<&OrderedJson>,
        t: Option<&OrderedJson>,
    ) -> Option<OrderedJson> {
        // Refused even when both sides changed an entry the same way.
        gained(b, o, t).filter(|value| b.is_none_or(|b| b == value))
    }
    let is_dependency_map = |key: &str| {
        matches!(
            key,
            "dependencies"
                | "devDependencies"
                | "optionalDependencies"
                | "peerDependencies"
                | "peerDependenciesMeta"
        )
    };
    // The root project, `""`, is the one entry that may change: it lists what
    // the project asks for, and may gain dependencies.
    let root_project = |b: &OrderedJson, o: &OrderedJson, t: &OrderedJson| {
        merge_members(b, o, t, |key, b, o, t| match (b, o, t) {
            (Some(_), Some(ov), Some(tv)) if ov == tv && !is_dependency_map(key) => {
                Some(ov.clone())
            }
            _ if !is_dependency_map(key) => None,
            (b, Some(ov), Some(tv)) => {
                let none = OrderedJson::Object(Vec::new());
                merge_members(b.unwrap_or(&none), ov, tv, gain_all)
            }
            (b, o, t) => gained(b, o, t),
        })
    };
    let packages = |b: &OrderedJson, o: &OrderedJson, t: &OrderedJson| {
        merge_members(b, o, t, |key, b, o, t| match (b, o, t) {
            (Some(bv), Some(ov), Some(tv)) if key.is_empty() => root_project(bv, ov, tv),
            (b, o, t) => gain_all(key, b, o, t),
        })
    };
    merge_json_text([base, ours, theirs], |b, o, t| {
        merge_members(b, o, t, |key, b, o, t| match (b, o, t) {
            // Two lockfile formats never mix.
            (b, o, t) if key == "lockfileVersion" => (b == o && b == t).then(|| b.cloned())?,
            (Some(bv), Some(ov), Some(tv)) => match key {
                "packages" => packages(bv, ov, tv),
                "dependencies" => merge_members(bv, ov, tv, gain_all),
                _ if ov == tv => Some(ov.clone()),
                _ if ov == bv => Some(tv.clone()),
                _ if tv == bv => Some(ov.clone()),
                _ => None,
            },
            (b, o, t) => gained(b, o, t),
        })
    })
}

/// A lockfile made of blank-line separated entries.
struct StanzaLock<'a> {
    header: &'a str,
    /// `(sort key, text)` in file order.
    stanzas: Vec<(String, &'a str)>,
}

impl<'a> StanzaLock<'a> {
    /// `None` unless the file is exactly `header` and then one entry after
    /// another, so that writing it back changes nothing.
    fn parse(
        text: &'a str,
        starts_entry: impl Fn(&str) -> bool,
        key: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        let mut at = 0;
        let start = text.split_inclusive('\n').find_map(|line| {
            let here = at;
            at += line.len();
            starts_entry(line.trim_end_matches('\n')).then_some(here)
        })?;
        let (header, rest) = text.split_at(start);
        let stanzas = rest
            .strip_suffix('\n')
            .unwrap_or(rest)
            .split("\n\n")
            .map(|stanza| {
                let clean = starts_entry(stanza.lines().next()?)
                    && !stanza
                        .lines()
                        .skip(1)
                        .any(|line| starts_entry(line) || line.is_empty());
                Some((clean.then(|| key(stanza))??, stanza))
            })
            .collect::<Option<Vec<_>>>()?;
        let distinct: HashSet<&str> = stanzas.iter().map(|(key, _)| key.as_str()).collect();
        (distinct.len() == stanzas.len()).then_some(Self { header, stanzas })
    }

    fn keys(&self) -> Vec<&str> {
        self.stanzas.iter().map(|(key, _)| key.as_str()).collect()
    }

    /// Merges entry by entry; `both` handles one that both files still have and
    /// at least one side changed, even when both changed it the same way.
    fn merge(
        base: &Self,
        ours: &Self,
        theirs: &Self,
        both: impl Fn(&str, &str, &str) -> Option<String>,
    ) -> Option<Vec<String>> {
        if base.header != ours.header || base.header != theirs.header {
            return None;
        }
        let index =
            |lock: &Self| -> BTreeMap<String, &'a str> { lock.stanzas.iter().cloned().collect() };
        let (b, o, t) = (index(base), index(ours), index(theirs));
        if b.keys().any(|k| !o.contains_key(k) || !t.contains_key(k)) {
            return None;
        }
        merged_order(&base.keys(), &ours.keys(), &theirs.keys(), false)?
            .into_iter()
            .map(|key| match (b.get(key), o.get(key), t.get(key)) {
                (Some(bs), Some(os), Some(ts)) if os != bs || ts != bs => both(bs, os, ts),
                (b, o, t) => gained(b, o, t).map(str::to_string),
            })
            .collect()
    }
}

/// Numbers compare as numbers, so `9.0.0` sorts before `10.0.0` as Cargo writes it.
fn numeric_sort_key(version: &str) -> String {
    let mut out = String::new();
    let mut digits = String::new();
    for c in version.chars().chain(std::iter::once('\0')) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if !digits.is_empty() {
            out.push_str(&format!("{digits:0>20}"));
            digits.clear();
        }
        out.push(c);
    }
    out
}

fn try_resolve_cargo_lock(base: &str, ours: &str, theirs: &str) -> Option<String> {
    fn field<'s>(stanza: &'s str, name: &str) -> Option<&'s str> {
        stanza.lines().find_map(|line| {
            line.strip_prefix(name)?
                .strip_prefix(" = \"")?
                .strip_suffix('"')
        })
    }
    let parse = |text| {
        StanzaLock::parse(
            text,
            |line| line.starts_with('['),
            |stanza| {
                // `[metadata]` or `[[patch.unused]]`: not a package.
                (stanza.lines().next() == Some("[[package]]")).then_some(())?;
                let version = numeric_sort_key(field(stanza, "version")?);
                let source = field(stanza, "source").unwrap_or_default();
                Some(format!("{}\0{version}\0{source}", field(stanza, "name")?))
            },
        )
    };
    let (b, o, t) = (parse(base)?, parse(ours)?, parse(theirs)?);
    let merged = StanzaLock::merge(&b, &o, &t, merge_cargo_lock_dependencies)?;

    // Cargo shortens a dependency to `name`, or `name version`, only while one
    // package answers to it. Both sides adding another version of a crate leaves
    // such an entry with two meanings.
    let mut answers: BTreeMap<String, usize> = BTreeMap::new();
    for stanza in &merged {
        let (name, version) = (field(stanza, "name")?, field(stanza, "version")?);
        *answers.entry(name.to_string()).or_default() += 1;
        *answers.entry(format!("{name} {version}")).or_default() += 1;
    }
    let ambiguous = merged.iter().flat_map(|stanza| stanza.lines()).any(|line| {
        line.strip_prefix(" \"")
            .and_then(|l| l.strip_suffix("\","))
            .is_some_and(|dep| answers.get(dep).is_some_and(|&n| n > 1))
    });
    if ambiguous {
        return None;
    }
    Some(join_stanzas(base, b.header, &merged))
}

fn join_stanzas(base: &str, header: &str, stanzas: &[String]) -> String {
    let end = if base.ends_with('\n') { "\n" } else { "" };
    format!("{header}{}{end}", stanzas.join("\n\n"))
}

/// One package both files have: resolved only when nothing but its
/// `dependencies` grew, as when two branches each add a crate.
fn merge_cargo_lock_dependencies(base: &str, ours: &str, theirs: &str) -> Option<String> {
    /// The lines before the list, its entries, and the lines after it.
    fn split(stanza: &str) -> Option<(Vec<&str>, Vec<&str>, Vec<&str>)> {
        let lines: Vec<&str> = stanza.lines().collect();
        let Some(start) = lines.iter().position(|l| *l == "dependencies = [") else {
            return Some((lines, Vec::new(), Vec::new()));
        };
        let end = start + lines[start..].iter().position(|l| *l == "]")?;
        let deps = lines[start + 1..end].to_vec();
        deps.is_sorted_by(|a, b| a < b)
            .then(|| (lines[..start].to_vec(), deps, lines[end + 1..].to_vec()))
    }
    let (before, base_deps, after) = split(base)?;
    let (ours_before, ours_deps, ours_after) = split(ours)?;
    let (theirs_before, theirs_deps, theirs_after) = split(theirs)?;
    if [&ours_before, &theirs_before] != [&before; 2]
        || [&ours_after, &theirs_after] != [&after; 2]
        || base_deps
            .iter()
            .any(|dep| !ours_deps.contains(dep) || !theirs_deps.contains(dep))
    {
        return None;
    }

    let deps: BTreeSet<&str> = ours_deps.into_iter().chain(theirs_deps).collect();
    let mut lines = before;
    lines.push("dependencies = [");
    lines.extend(deps);
    lines.push("]");
    lines.extend(after);
    Some(lines.join("\n"))
}

fn try_resolve_yarn_lock(base: &str, ours: &str, theirs: &str) -> Option<String> {
    // An entry starts at column 0 and is headed by every range it answers:
    // `a@^1.0.0, a@^1.2.0:`.
    fn parse(text: &str) -> Option<StanzaLock<'_>> {
        StanzaLock::parse(
            text,
            |line| !line.is_empty() && !line.starts_with([' ', '\t', '#']),
            |stanza| stanza.lines().next()?.strip_suffix(':').map(str::to_string),
        )
    }
    let (b, o, t) = (parse(base)?, parse(ours)?, parse(theirs)?);
    let merged = StanzaLock::merge(&b, &o, &t, |_, _, _| None)?;
    // One range answered twice: each side resolved it its own way.
    let mut ranges = HashSet::new();
    let unique = merged
        .iter()
        .filter_map(|stanza| stanza.lines().next()?.strip_suffix(':'))
        .flat_map(|head| head.split(','))
        .all(|range| ranges.insert(range.trim().trim_matches('"').to_string()));
    if !unique {
        return None;
    }

    let entries = |text: &str| -> Option<Vec<Entry>> {
        let lock = parse(text)?;
        let entry = |path: Vec<String>, value: &str| Entry {
            path,
            is_header: false,
            section: Vec::new(),
            value: value.to_string(),
            names: Vec::new(),
            comments: Vec::new(),
            table_array: None,
        };
        let packages = lock.stanzas.iter();
        let packages = packages.map(|(head, text)| entry(vec![head.clone()], text));
        Some(
            std::iter::once(entry(Vec::new(), lock.header))
                .chain(packages)
                .collect(),
        )
    };
    let sides = [base, ours, theirs];
    let merged = join_stanzas(base, b.header, &merged);
    merge_exactly(sides, entries, || {
        Some(merged)
            .filter(|merged| adds_up(sides, merged))
            .into_iter()
            .collect()
    })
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
    name: String,
    /// A function or method, rather than a class or module around some.
    is_function: bool,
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

    let mut raw_spans: Vec<(Span, &str, bool)> = Vec::new();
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
        // A span may take in the line break after the symbol, which would make the
        // next line, or one past the end of the file, its last.
        let text = base_text[row.span_start..row.span_end].trim_end();
        if text.is_empty() {
            return Err(Tier2Failure::InvalidOrStaleSpans(
                "DevMap returned a blank symbol span".into(),
            ));
        }
        raw_spans.push((
            Span {
                start_byte: row.span_start,
                end_byte: row.span_start + text.len(),
            },
            &row.name,
            ["function", "method"]
                .iter()
                .any(|kind| row.kind.eq_ignore_ascii_case(kind)),
        ));
    }
    if raw_spans.is_empty() {
        return Err(Tier2Failure::InvalidOrStaleSpans(
            "DevMap returned no non-file symbol spans for base file".into(),
        ));
    }

    // Sort by start ascending, then end descending so enclosing containers come first.
    raw_spans.sort_by(|(a, ..), (b, ..)| {
        a.start_byte
            .cmp(&b.start_byte)
            .then_with(|| b.end_byte.cmp(&a.end_byte))
    });

    let mut nodes: Vec<SymbolNode> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();

    for (span, name, is_function) in raw_spans {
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
            name: name.rsplit([':', '.']).next().unwrap_or(name).to_string(),
            is_function,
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
                    #[cfg(test)]
                    TEST_BASE_EXTRACT_DIRS.with_borrow_mut(|dirs| dirs.push(path.clone()));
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
    [base, ours, theirs]: [&str; 3],
    eol: &str,
    budget: &mut DevMapFallbackBudget,
) -> Result<(String, ResolutionTier), Tier2Failure> {
    let tree = load_fresh_devmap_symbol_tree(repo, rel_path, base, budget)?;
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    merge_disjoint_symbols(
        ImportLanguage::from_ext(&ext),
        &tree,
        [base, ours, theirs],
        eol,
    )
    .map(|merged| (merged, ResolutionTier::Tier2DevMapSymbolDisjoint))
    .ok_or(Tier2Failure::OverlappingOrAmbiguous)
}

/// Merges edits to different symbols of `base`, whose symbols are `tree`.
fn merge_disjoint_symbols(
    import_lang: Option<ImportLanguage>,
    tree: &SymbolTree,
    [base, ours, theirs]: [&str; 3],
    eol: &str,
) -> Option<String> {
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

    let headers = [
        &base_lines[..base_body_start],
        &ours_lines[..ours_body_start],
        &theirs_lines[..theirs_body_start],
    ];
    let [ours_imported, theirs_imported] = match import_lang {
        Some(lang) => new_import_names(lang, headers[0], headers[1], headers[2])?,
        None => Default::default(),
    };

    // Ensure no symbol overlaps the import prefix we already merged.
    if tree
        .roots
        .iter()
        .any(|&idx| tree.nodes[idx].start_line < base_body_start)
    {
        return None;
    }

    let base_body = &base_lines[base_body_start..];
    let ours_body = &ours_lines[ours_body_start..];
    let theirs_body = &theirs_lines[theirs_body_start..];

    let ours_hunks = compute_line_hunks(base_body, ours_body, base_body_start)?;
    let theirs_hunks = compute_line_hunks(base_body, theirs_body, base_body_start)?;

    let last_symbol_end = tree
        .roots
        .iter()
        .map(|&idx| tree.nodes[idx].end_line)
        .max()?;

    // Classify every hunk from `ours` and `theirs`.
    let mut ours_touched_symbols: HashSet<usize> = HashSet::new();
    let mut theirs_touched_symbols: HashSet<usize> = HashSet::new();
    let mut ours_new_symbols: Vec<&LineHunk> = Vec::new();
    let mut theirs_new_symbols: Vec<&LineHunk> = Vec::new();
    let mut regular_hunks: Vec<LineHunk> = Vec::new();

    for hunk in &ours_hunks {
        if let Some(sym_idx) = classify_hunk_against_tree(hunk, tree, &base_lines) {
            ours_touched_symbols.insert(sym_idx);
            regular_hunks.push(hunk.clone());
        } else if is_trailing_new_symbol_insertion(hunk, last_symbol_end, base_lines.len()) {
            ours_new_symbols.push(hunk);
        } else {
            // Hunk touches file-level preamble, container header/signature,
            // inter-member preamble, or crosses a symbol boundary.
            return None;
        }
    }

    for hunk in &theirs_hunks {
        if let Some(sym_idx) = classify_hunk_against_tree(hunk, tree, &base_lines) {
            // Fail closed if both sides touch the same symbol or have an
            // ancestor-descendant relationship.
            if ours_touched_symbols
                .iter()
                .any(|&o_idx| symbols_conflict(tree, o_idx, sym_idx))
            {
                return None;
            }
            theirs_touched_symbols.insert(sym_idx);
            regular_hunks.push(hunk.clone());
        } else if is_trailing_new_symbol_insertion(hunk, last_symbol_end, base_lines.len()) {
            theirs_new_symbols.push(hunk);
        } else {
            return None;
        }
    }

    // Symbols added after the last one must have distinct names.
    if !ours_new_symbols.is_empty() && !theirs_new_symbols.is_empty() {
        let ours_names = extract_declared_symbol_names(&ours_new_symbols)?;
        let theirs_names = extract_declared_symbol_names(&theirs_new_symbols)?;
        if ours_names.is_empty()
            || theirs_names.is_empty()
            || !ours_names.is_disjoint(&theirs_names)
        {
            return None;
        }
    }

    // Each side was written without seeing the other. When one names what the
    // other changed or added, such as a caller of a function whose result now
    // differs, text that merges cleanly can still be wrong.
    struct Side {
        /// What it changed, added or removed.
        names: HashSet<String>,
        /// What its new imports bring in. Another import is no use of these.
        imported: HashSet<String>,
        /// The code it changed or added.
        code: Vec<String>,
        imports: Vec<String>,
    }
    let refers = |code: &[String], names: &HashSet<String>| {
        code.iter()
            .any(|line| names.iter().any(|name| mentions(line, name)))
    };
    let body = |node: &SymbolNode| -> Vec<String> {
        let body = &base_lines[node.start_line..=node.end_line];
        body.iter().map(|line| line.to_string()).collect()
    };
    let side = |touched: &HashSet<usize>,
                hunks: &[LineHunk],
                new_symbols: &[&LineHunk],
                header: &[&str],
                imported: HashSet<String>| {
        let mut names = extract_declared_symbol_names(new_symbols).unwrap_or_default();
        // What a removed or rewritten import used to bring in.
        let removed = headers[0].iter().filter(|line| !header.contains(line));
        for line in removed {
            names.extend(imported_words(line));
            let bound = import_lang.and_then(|lang| import_names(lang, line));
            names.extend(bound.into_iter().flat_map(|names| names.binds));
        }
        // A function that already used such a name now does something else.
        let rebound: HashSet<String> = names.union(&imported).cloned().collect();
        let uses_rebound = |node: &&SymbolNode| refers(&body(node), &rebound);
        names.extend(
            tree.nodes
                .iter()
                .filter(uses_rebound)
                .map(|n| n.name.clone()),
        );

        let mut code: Vec<String> = hunks.iter().flat_map(|h| h.replacement.clone()).collect();
        for &idx in touched {
            code.extend(body(&tree.nodes[idx]));
            // Whoever uses what the symbol is part of uses the symbol.
            let enclosing = std::iter::successors(Some(idx), |&idx| tree.nodes[idx].parent);
            names.extend(enclosing.map(|idx| tree.nodes[idx].name.clone()));
        }
        let imports = header.iter().filter(|line| !headers[0].contains(line));
        Side {
            names,
            imported,
            code,
            imports: imports.map(|line| line.to_string()).collect(),
        }
    };
    let ours_side = side(
        &ours_touched_symbols,
        &ours_hunks,
        &ours_new_symbols,
        headers[1],
        ours_imported,
    );
    let theirs_side = side(
        &theirs_touched_symbols,
        &theirs_hunks,
        &theirs_new_symbols,
        headers[2],
        theirs_imported,
    );
    let uses = |a: &Side, b: &Side| {
        refers(&a.code, &b.names) || refers(&a.imports, &b.names) || refers(&a.code, &b.imported)
    };
    if uses(&ours_side, &theirs_side) || uses(&theirs_side, &ours_side) {
        return None;
    }

    // New symbols stay where they were written: whatever follows that point, such
    // as a `__main__` guard, still follows them. At one point, ours comes first.
    let mut hunks: Vec<&LineHunk> = regular_hunks.iter().collect();
    hunks.extend(ours_new_symbols);
    hunks.extend(theirs_new_symbols);
    hunks.sort_by_key(|h| (h.base_start, h.base_end));

    let mut out_lines: Vec<&str> = prefix_lines;
    let mut cursor = base_body_start;
    let mut previous_insertion = None;
    for hunk in hunks {
        // Two sides may only meet at one point by both adding new symbols there.
        let insertion = (hunk.base_start == hunk.base_end).then_some(hunk.base_start);
        let same_point = insertion.is_some() && insertion == previous_insertion;
        if hunk.base_start < cursor
            || hunk.base_end > base_lines.len()
            || (same_point && hunk.base_start <= last_symbol_end)
        {
            return None;
        }
        out_lines.extend(&base_lines[cursor..hunk.base_start]);
        let blank = |line: &&str| line.trim().is_empty();
        if same_point
            && !out_lines.last().is_some_and(blank)
            && !hunk.replacement.first().is_some_and(|l| blank(&l.as_str()))
        {
            out_lines.push("");
        }
        out_lines.extend(hunk.replacement.iter().map(String::as_str));
        cursor = hunk.base_end;
        previous_insertion = insertion;
    }
    out_lines.extend(&base_lines[cursor..]);

    let mut merged = out_lines.join(eol);
    if trailing_newline && !merged.is_empty() {
        merged.push_str(eol);
    }

    Some(merged)
}

/// The words of an import line apart from the syntax around them.
fn imported_words(line: &str) -> impl Iterator<Item = String> + '_ {
    line.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| {
            !matches!(
                *word,
                "" | "_"
                    | "import"
                    | "from"
                    | "use"
                    | "as"
                    | "type"
                    | "pub"
                    | "crate"
                    | "self"
                    | "super"
            )
        })
        .map(str::to_string)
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

/// Maps `hunk` to the symbol of `tree` it changes: the innermost one around it,
/// or the outermost function around that one, whose callers get the change too.
///
/// Fails closed (`None`) if `hunk` overlaps multiple siblings, crosses a symbol
/// boundary, or lands inside a container node outside its child symbols (such
/// as a container header, shared signature, inter-member preamble, or closing
/// brace). Only the body counts: the other side may rely on the declaration,
/// and nothing here can tell, so changing, renaming or removing it is `None` too.
fn classify_hunk_against_tree(
    hunk: &LineHunk,
    tree: &SymbolTree,
    base_lines: &[&str],
) -> Option<usize> {
    let idx = classify_hunk_in_candidates(hunk, &tree.roots, &tree.nodes, base_lines.len())?;
    let node = &tree.nodes[idx];
    let changed = std::iter::successors(Some(idx), |&idx| tree.nodes[idx].parent)
        .filter(|&idx| tree.nodes[idx].is_function)
        .last()
        .unwrap_or(idx);
    let declaration = base_lines[node.start_line];
    if node.start_line == node.end_line {
        // `fn a() -> i32 { 1 }`: only what is between its braces may differ.
        let around = |line: &'_ str| -> Option<(String, String)> {
            let (before, rest) = line.split_once('{')?;
            let (body, after) = rest.rsplit_once('}')?;
            (!body.contains(['{', '}'])).then(|| (before.into(), after.into()))
        };
        let [line] = hunk.replacement.as_slice() else {
            return None;
        };
        let same = around(declaration).is_some_and(|was| around(line) == Some(was));
        return (same && hunk.base_end == hunk.base_start + 1).then_some(changed);
    }
    let opens = body_opening_line(&base_lines[node.start_line..=node.end_line])?;
    // A line no deeper than the declaration ends the body, so the hunk also
    // holds something else, such as the next function.
    let indent = |line: &str| line.len() - line.trim_start().len();
    let inside = hunk
        .replacement
        .iter()
        .all(|line| line.trim().is_empty() || indent(line) > indent(declaration));
    (inside && hunk.base_start > node.start_line + opens).then_some(changed)
}

/// The line of a declaration that opens its body: the first one that ends in
/// `{` or `:` outside the parameter list. `None` for a one-line declaration.
fn body_opening_line(declaration: &[&str]) -> Option<usize> {
    let mut open_parens = 0i32;
    declaration.iter().position(|line| {
        open_parens += line.matches('(').count() as i32 - line.matches(')').count() as i32;
        open_parens == 0 && line.trim_end().ends_with(['{', ':'])
    })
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

/// Whether `hunk` only adds declarations somewhere after the last symbol.
fn is_trailing_new_symbol_insertion(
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
    for hunk in hunks {
        for line in &hunk.replacement {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
                continue;
            }
            // Only top-level (unindented) lines can start a new symbol declaration.
            if line.starts_with(' ') || line.starts_with('\t') {
                if names.is_empty() {
                    // The rest of the symbol above.
                    return None;
                }
                continue;
            }
            if let Some(name) = parse_top_level_decl_name(trimmed) {
                if !names.insert(name) {
                    return None;
                }
            } else if !matches!(trimmed, "}" | "};") {
                // Top-level code that is not a declaration, such as a call or a
                // decorator, may run in an order that matters -> fail closed.
                return None;
            }
        }
    }
    Some(names)
}

/// The name of a new declaration that runs nothing when its file is loaded.
///
/// Classes are left out: Python runs a class body, and base classes and
/// frameworks can register each one in turn. So is a declaration with a call in
/// its parameters, which Python evaluates as the default value.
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
            if !ident.is_empty() && trimmed.matches('(').count() <= 1 {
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

    // Stripping the common suffix first can read a new function as starting with
    // the closing brace of the one above it. Move each insertion as far down as it
    // reads the same, so it is seen where it was written.
    let mut limit = base.len();
    for hunk in hunks.iter_mut().rev() {
        let mut at = hunk.base_start - base_line_offset;
        if hunk.base_start == hunk.base_end {
            while at < limit && hunk.replacement.first().is_some_and(|l| l == base[at]) {
                hunk.replacement.rotate_left(1);
                at += 1;
            }
            hunk.base_start = base_line_offset + at;
            hunk.base_end = hunk.base_start;
        }
        limit = at;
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

    fn merge_in(repo: &Path, path: &str, [base, ours, theirs]: [&str; 3]) -> Option<String> {
        resolve_conflict_file(
            repo,
            &dummy_key(path),
            Some(base.as_bytes()),
            Some(ours.as_bytes()),
            Some(theirs.as_bytes()),
        )
        .verdict
        .resolved_bytes
        .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    fn merge(path: &str, sides: [&str; 3]) -> Option<String> {
        merge_in(Path::new("/nonexistent"), path, sides)
    }

    fn merge_package_json(base: &str, ours: &str, theirs: &str) -> Option<String> {
        merge("package.json", [base, ours, theirs])
    }

    /// Each side adds one line to `group`: ours `ours`, theirs `theirs`.
    fn add_to_group(path: &str, group: &str, ours: &str, theirs: &str) -> Option<String> {
        let tail = "\n\nbody\n";
        let base = format!("{group}{tail}");
        let side = |line: &str| format!("{group}\n{line}{tail}");
        merge(path, [&base, &side(ours), &side(theirs)])
    }

    #[test]
    fn an_import_that_does_more_than_import_goes_to_a_person() {
        // The first two are the order bugs a reviewer found: each sorted before
        // the line it has to follow.
        for (path, group, ours, theirs) in [
            (
                "plot.py",
                "import numpy",
                "import matplotlib; matplotlib.use('Agg')",
                "import matplotlib.pyplot as plt",
            ),
            (
                "main.ts",
                "import App from './App';",
                "import './overrides.css'; // must win over anything from './App'",
                "import Nav from './Nav';",
            ),
            (
                "a.go",
                "import \"os\"",
                "import _ \"embed\"",
                "import \"fmt\"",
            ),
            (
                "a.go",
                "import \"os\"",
                "import . \"dot/pkg\"",
                "import \"fmt\"",
            ),
            (
                "a.py",
                "import os",
                "import re  # type: ignore",
                "import sys",
            ),
            (
                "a.py",
                "import os",
                "import re, os; os.environ['A'] = '1'",
                "import sys",
            ),
            (
                "a.ts",
                "import a from 'a';",
                "import b from 'b'; run();",
                "import c from 'c';",
            ),
            (
                "a.ts",
                "import a from 'a';",
                "import b from 'b'; // eslint-disable-line",
                "import c from 'c';",
            ),
            ("a.rs", "use a::A;", "use b::B; use c::C;", "use d::D;"),
            ("a.rs", "use a::A;", "use b::B; // first", "use d::D;"),
            // Never resolved, and must stay so.
            (
                "a.ts",
                "import a from 'a';",
                "import './polyfill';",
                "import c from 'c';",
            ),
            (
                "a.py",
                "import os",
                "from __future__ import annotations",
                "import sys",
            ),
            ("a.rs", "use a::A;", "#[cfg(test)] use b::B;", "use d::D;"),
            (
                "a.c",
                "#include <a.h>",
                "#include \"config.h\"",
                "#include <b.h>",
            ),
            (
                "a.cpp",
                "#include <a.h>",
                "#include <windows.h>",
                "#include <b.h>",
            ),
            (
                "a.css",
                "@import 'a.css';",
                "@import 'print.css';",
                "@import 'b.css';",
            ),
        ] {
            assert_eq!(
                add_to_group(path, group, ours, theirs),
                None,
                "{path}: {ours}"
            );
        }
    }

    #[test]
    fn imports_never_leave_their_group() {
        let base = "import z from './z';\n\nimport a from 'a';\nimport c from 'c';\n\nrun();\n";
        let add = |line: &str| {
            base.replace(
                "import c from 'c';\n",
                &format!("import c from 'c';\n{line}\n"),
            )
        };
        // The blank line and the group above stay as they are.
        assert_eq!(
            merge("a.ts", [base, &add("import e from 'e';"), &add("import d from 'd';")]).as_deref(),
            Some("import z from './z';\n\nimport a from 'a';\nimport c from 'c';\nimport d from 'd';\nimport e from 'e';\n\nrun();\n")
        );
        // Added to different groups, or as a group of its own.
        let above = base.replace(
            "import z from './z';\n",
            "import z from './z';\nimport y from './y';\n",
        );
        assert_eq!(
            merge("a.ts", [base, &above, &add("import d from 'd';")]),
            None
        );
        assert_eq!(
            merge(
                "a.ts",
                [
                    base,
                    &add("\nimport q from 'q';"),
                    &add("import d from 'd';")
                ]
            ),
            None
        );
    }

    #[test]
    fn added_imports_do_not_reorder_what_was_there() {
        let base = "import sys\nimport os\n\nmain()\n";
        let ours = "import sys\nimport os\nimport re\n\nmain()\n";
        let theirs = "import sys\nimport os\nimport abc\n\nmain()\n";
        assert_eq!(
            merge("a.py", [base, ours, theirs]).as_deref(),
            Some("import sys\nimport os\nimport re\nimport abc\n\nmain()\n")
        );
    }

    #[test]
    fn imports_a_side_wrote_out_of_order_stay_in_that_order() {
        // One import is in order whatever it is, and says nothing about the group.
        for (path, was, unsorted, sorted) in [
            (
                "a.py",
                "import os",
                "import gevent_setup\nimport app",
                "import sys",
            ),
            // In order before both sides, and not in ours.
            (
                "a.py",
                "import abc\nimport os",
                "import setup\nimport app",
                "import sys",
            ),
            (
                "a.ts",
                "import base from './base';",
                "import setup from './setup';\nimport app from './app';",
                "import view from './view';",
            ),
        ] {
            assert_eq!(
                add_to_group(path, was, unsorted, sorted),
                Some(format!("{was}\n{unsorted}\n{sorted}\n\nbody\n")),
                "{path}"
            );
            assert_eq!(
                add_to_group(path, was, sorted, unsorted),
                Some(format!("{was}\n{sorted}\n{unsorted}\n\nbody\n")),
                "{path}, the other way round"
            );
        }
        // A group that is new on both sides.
        assert_eq!(
            merge(
                "a.py",
                [
                    "# app\n\n\nbody\n",
                    "# app\n\nimport setup\nimport app\n\nbody\n",
                    "# app\n\nimport sys\n\nbody\n",
                ]
            )
            .as_deref(),
            Some("# app\n\nimport setup\nimport app\nimport sys\n\nbody\n")
        );
        // Both wrote the same two, each in its own order.
        assert_eq!(
            add_to_group(
                "a.py",
                "import abc",
                "import setup\nimport app",
                "import app\nimport setup"
            ),
            None
        );
    }

    #[test]
    fn a_line_attached_to_an_import_keeps_that_import_under_it() {
        for (path, attached, group, ours, theirs) in [
            (
                "a.rs",
                "#[cfg(unix)]",
                "use m::M;",
                "use b::B;",
                "use c::C;",
            ),
            (
                "a.ts",
                "// @ts-expect-error",
                "import m from 'm';",
                "import b from 'b';",
                "import c from 'c';",
            ),
            ("a.py", "# isort: off", "import m", "import b", "import c"),
        ] {
            let base = format!("{attached}\n{group}\n\nbody\n");
            let side = |line: &str| format!("{attached}\n{line}\n{group}\n\nbody\n");
            assert_eq!(
                merge(path, [&base, &side(ours), &side(theirs)]),
                None,
                "{path}"
            );
        }
    }

    #[test]
    fn mixed_or_converted_line_endings_go_to_a_person() {
        let base = "use a::A;\nuse b::B;\n\nfn main() {}\n";
        let ours = "use a::A;\nuse b::B;\nuse c::C;\n\nfn main() {}\n";
        let theirs = "use a::A;\nuse b::B;\nuse d::D;\n\nfn main() {}\n";
        assert!(merge("a.rs", [base, ours, theirs]).is_some());
        let one_crlf = |text: &str| text.replacen('\n', "\r\n", 1);
        let crlf = |text: &str| text.replace('\n', "\r\n");
        // One CRLF line used to convert the whole file.
        for (what, sides) in [
            (
                "one CRLF line",
                [one_crlf(base), one_crlf(ours), one_crlf(theirs)],
            ),
            (
                "one side mixed",
                [base.into(), one_crlf(ours), theirs.into()],
            ),
            (
                "one side converted",
                [base.into(), crlf(ours), theirs.into()],
            ),
            (
                "bare CR",
                [base, ours, theirs].map(|t| t.replacen("A;", "A;\r", 1)),
            ),
        ] {
            assert_eq!(
                merge("a.rs", [&sides[0], &sides[1], &sides[2]]),
                None,
                "{what}"
            );
        }
        let expected = merge("a.rs", [base, ours, theirs]).unwrap();
        assert_eq!(
            merge("a.rs", [&crlf(base), &crlf(ours), &crlf(theirs)]),
            Some(crlf(&expected))
        );
    }

    #[test]
    fn a_json_merge_keeps_line_endings_and_indentation() {
        let base = "{\n    \"scripts\": {\n        \"a\": \"1\"\n    }\n}\n";
        let add =
            |key: &str| base.replace("\"1\"\n", &format!("\"1\",\n        \"{key}\": \"2\"\n"));
        let expected = "{\n    \"scripts\": {\n        \"a\": \"1\",\n        \"b\": \"2\",\n        \"c\": \"2\"\n    }\n}\n";
        let crlf = |text: &str| text.replace('\n', "\r\n");
        let tabs = |text: &str| text.replace("    ", "\t");
        for change in
            [&|t: &str| t.to_string() as String, &crlf, &tabs] as [&dyn Fn(&str) -> String; 3]
        {
            let sides = [change(base), change(&add("b")), change(&add("c"))];
            assert_eq!(
                merge("package.json", [&sides[0], &sides[1], &sides[2]]),
                Some(change(expected))
            );
        }
        // Formatting a merge cannot reproduce is left alone.
        let inline = |text: &str| text.replacen("{\n", "{\n    \"files\": [\"x\", \"y\"],\n", 1);
        assert_eq!(
            merge(
                "package.json",
                [&inline(base), &inline(&add("b")), &inline(&add("c"))]
            ),
            None
        );
    }

    #[test]
    fn json_and_toml_changes_that_name_each_other_go_to_a_person() {
        let cargo = "[features]\ndefault = []\n\n[dependencies]\nserde = \"1\"\nurl = \"2\"\n";
        let uses_url = cargo.replace("default = []\n", "default = []\nnet = [\"dep:url\"]\n");
        let drops_url = cargo.replace("url = \"2\"\n", "");
        assert_eq!(merge("Cargo.toml", [cargo, &uses_url, &drops_url]), None);
        assert_eq!(merge("Cargo.toml", [cargo, &drops_url, &uses_url]), None);

        let package = "{\n  \"scripts\": {\n    \"build\": \"tsc\"\n  }\n}\n";
        let calls = package.replace("\"tsc\"\n", "\"tsc\",\n    \"ship\": \"npm run build\"\n");
        let renames = package.replace("\"build\"", "\"compile\"");
        assert_eq!(merge("package.json", [package, &calls, &renames]), None);
    }

    #[test]
    fn json_key_order_is_only_free_where_it_is_known_to_be() {
        let base = "{\n  \"moduleNameMapper\": {\n    \"^@/(.*)$\": \"src/$1\"\n  }\n}\n";
        let add = |key: &str| {
            base.replace(
                "src/$1\"\n",
                &format!("src/$1\",\n    \"{key}\": \"mock\"\n"),
            )
        };
        // The first matching pattern wins, and nothing says which goes first.
        let sides = [base, &add("css$"), &add("less$")];
        assert_eq!(merge("package.json", sides), None);
        assert_eq!(merge("jest.config.json", sides), None);
        let deps = |text: &str| text.replace("moduleNameMapper", "dependencies");
        assert!(merge(
            "package.json",
            [&deps(base), &deps(sides[1]), &deps(sides[2])]
        )
        .is_some());
    }

    #[test]
    fn a_toml_merge_keeps_each_sides_comments_and_order() {
        let base = "[package]\nname = \"demo\"\n\n[dependencies]\nserde = \"1\"\nurl = \"2\"\n";
        // A change to a comment alone used to be lost.
        let ours = base.replace("[package]\n", "[package]\n# Published as `demo`.\n");
        let theirs = base.replace("serde = \"1\"\n", "serde = \"1\"\nlog = \"0.4\" # logs\n");
        assert_eq!(
            merge("Cargo.toml", [base, &ours, &theirs]).as_deref(),
            Some("[package]\n# Published as `demo`.\nname = \"demo\"\n\n[dependencies]\nserde = \"1\"\nlog = \"0.4\" # logs\nurl = \"2\"\n")
        );
        // An array has an order; two sides adding to one is a person's call.
        let array = "[a]\nx = [\n  \"1\",\n]\n";
        assert_eq!(
            merge(
                "a.toml",
                [
                    array,
                    "[a]\nx = [\n  \"1\",\n  \"2\",\n]\n",
                    "[a]\nx = [\n  \"1\",\n  \"3\",\n]\n"
                ]
            ),
            None
        );
        // A table and a key added at one point: the key stays in its own table.
        let table = "[a]\nx = 1\n";
        assert_eq!(
            merge(
                "a.toml",
                [table, "[a]\nx = 1\n[b]\nz = 3\n", "[a]\nx = 1\ny = 2\n"]
            )
            .as_deref(),
            Some("[a]\nx = 1\ny = 2\n[b]\nz = 3\n")
        );
    }

    /// Merges `base` with each side's `(from, to)` replacement, both ways round.
    fn merge_edits(path: &str, base: &str, ours: (&str, &str), theirs: (&str, &str)) -> bool {
        let side = |(from, to): (&str, &str)| {
            assert_eq!(base.matches(from).count(), 1, "{from:?} in {base}");
            base.replace(from, to)
        };
        let (ours, theirs) = (side(ours), side(theirs));
        let merged = merge(path, [base, &ours, &theirs]);
        assert_eq!(
            merged.is_some(),
            merge(path, [base, &theirs, &ours]).is_some()
        );
        merged.is_some()
    }

    #[test]
    fn a_toml_comment_never_changes_tables() {
        let base = "[beta]\nversion = \"1\"\n\n[delta]\nversion = \"2\"\n\n[omega]\nx = 1\n";
        let beta = "[beta]\nversion = \"1\"\n";
        let adds = |comment: &str| {
            format!("[alpha]\nversion = \"1\"\n\n[beta]\nversion = \"1\"{comment}\n")
        };
        // The new table looks like `[beta]` line by line, so a comment on `[beta]`
        // used to end up on it.
        let pinned = (beta, "[beta]\nversion = \"1\" # pin2\n");
        assert!(!merge_edits(
            "a.toml",
            base,
            pinned,
            (beta, &adds(" # pin1"))
        ));
        assert!(!merge_edits(
            "a.toml",
            base,
            pinned,
            (beta, &adds(" # pin2"))
        ));

        // A comment belongs to the table under it, the one it is in, or the array
        // it is in, and the other side leaves that table alone.
        let new_key = ("[delta]\n", "[delta]\nnew = 1\n");
        for (from, to) in [
            ("[delta]\n", "# Kept for v1.\n[delta]\n"),
            ("version = \"2\"\n", "version = \"2\" # pin\n"),
            ("version = \"2\"\n", "version = \"2\"\nmore = 2 # why\n"),
            (
                "version = \"2\"\n",
                "version = \"2\"\nmore = [\n  1, # why\n]\n",
            ),
        ] {
            assert!(!merge_edits("a.toml", base, new_key, (from, to)), "{to}");
        }
        let commented = base.replace("[delta]", "# Kept for v1.\n[delta]");
        let drops = ("# Kept for v1.\n", "");
        assert!(!merge_edits("a.toml", &commented, new_key, drops));
        assert!(merge_edits(
            "a.toml",
            &commented,
            ("x = 1\n", "x = 1\nnew = 1\n"),
            drops
        ));
        // After the last entry it belongs to none.
        let end = ("x = 1\n", "x = 1\n# end\n");
        assert!(!merge_edits("a.toml", base, new_key, end));
    }

    #[test]
    fn structured_files_only_gain_keys_and_change_values() {
        let toml = "[a]\nx = 1\ny = { p = 1, q = 2 }\n\n[b]\nz = 3\n\n[[bin]]\nname = \"m\"\n";
        let json = "{\n  \"a\": {\n    \"x\": 1,\n    \"y\": 2\n  },\n  \"b\": {\n    \"z\": 3\n  },\n  \"c\": [\n    {\n      \"n\": 1\n    }\n  ]\n}\n";
        let (toml_adds, json_adds) = (
            ("z = 3\n", "z = 3\nnew = 1\n"),
            ("\"z\": 3\n", "\"z\": 3,\n    \"new\": 1\n"),
        );
        // The other side may change a value, or add a key somewhere else.
        for (path, base, adds, from, to) in [
            ("a.toml", toml, toml_adds, "x = 1\n", "x = 2\n"),
            (
                "a.toml",
                toml,
                toml_adds,
                "x = 1\n",
                "x = { version = 1 }\n",
            ),
            ("a.toml", toml, toml_adds, "q = 2 }", "q = 2, r = 3 }"),
            ("a.toml", toml, toml_adds, "[b]\n", "[a.c]\nw = 1\n\n[b]\n"),
            ("a.json", json, json_adds, "\"x\": 1", "\"x\": 7"),
            (
                "a.json",
                json,
                json_adds,
                "\"x\": 1",
                "\"w\": 1,\n    \"x\": 1",
            ),
        ] {
            assert!(merge_edits(path, base, adds, (from, to)), "{to}");
        }
        // Not remove, rename or move one, nor touch an array of tables.
        for (path, base, adds, from, to) in [
            ("a.toml", toml, toml_adds, "x = 1\n", ""),
            ("a.toml", toml, toml_adds, "x = 1", "w = 1"),
            ("a.toml", toml, toml_adds, "p = 1, q = 2", "q = 2"),
            ("a.toml", toml, toml_adds, "p = 1, q = 2", "q = 2, p = 1"),
            (
                "a.toml",
                toml,
                toml_adds,
                "x = 1\ny = { p = 1, q = 2 }",
                "y = { p = 1, q = 2 }\nx = 1",
            ),
            (
                "a.toml",
                toml,
                toml_adds,
                "name = \"m\"\n",
                "name = \"m\"\n\n[[bin]]\nname = \"n\"\n",
            ),
            (
                "a.toml",
                toml,
                toml_adds,
                "name = \"m\"\n",
                "name = \"m\"\npath = \"p\"\n",
            ),
            ("a.json", json, json_adds, "    \"x\": 1,\n", ""),
            (
                "a.json",
                json,
                json_adds,
                "\"x\": 1,\n    \"y\": 2",
                "\"y\": 2,\n    \"x\": 1",
            ),
            ("a.json", json, json_adds, "\"n\": 1", "\"n\": 2"),
        ] {
            assert!(!merge_edits(path, base, adds, (from, to)), "{to}");
        }
        // Tables that swap places move too, whatever they hold.
        let swapped = "[b]\nz = 3\n\n[a]\nx = 1\n";
        let tables = "[a]\nx = 1\n\n[b]\nz = 3\n";
        let changed = "[a]\nx = 2\n\n[b]\nz = 3\n";
        assert_eq!(merge("a.toml", [tables, swapped, changed]), None);

        // The same key, table or change on both sides is touched by both.
        let twice = |path, base, adds| merge_edits(path, base, adds, adds);
        assert!(!twice("a.toml", toml, toml_adds));
        assert!(!twice("a.json", json, json_adds));
        assert!(!merge_edits(
            "a.toml",
            toml,
            ("[b]\n", "[n]\nl = 1\n\n[b]\n"),
            ("[[bin]]\n", "[n]\nr = 1\n\n[[bin]]\n")
        ));
    }

    #[test]
    fn json_with_comments_or_trailing_commas_goes_to_a_person() {
        let plain = "{\n  \"compilerOptions\": {\n    \"strict\": true\n  },\n  \"files\": {}\n}\n";
        let ours = ("true\n", "true,\n    \"noEmit\": true\n");
        let theirs = ("\"files\": {}", "\"files\": {},\n  \"extends\": \"./b\"");
        for path in ["tsconfig.json", "package.json", "settings.json"] {
            assert!(merge_edits(path, plain, ours, theirs));
            for odd in [
                plain.replacen("{\n", "{\n  // note\n", 1),
                plain.replacen("{\n", "{\n  /* note */\n", 1),
                plain.replace("  },\n", "  }, // note\n"),
                plain.replace("{}\n}", "{}\n  // end\n}"),
                format!("// note\n{plain}"),
                plain.replace("{}\n}", "{},\n}"),
            ] {
                assert!(!merge_edits(path, &odd, ours, theirs), "{odd}");
            }
            // Also when only one side brings the comment or comma in.
            let adds_comment = ("  \"files\"", "  // note\n  \"files\"");
            let adds_comma = ("\"files\": {}", "\"files\": {},");
            assert!(!merge_edits(path, plain, ours, adds_comment));
            assert!(!merge_edits(path, plain, ours, adds_comma));
        }
    }

    /// The check on the result catches a wrong merge however it was made.
    #[test]
    fn a_merge_that_is_not_both_sides_edits_is_never_returned() {
        let base = "[a]\nx = 1\n\n[b]\ny = 2\n";
        let ours = "[a]\nx = 1\nn = 1\n\n[b]\ny = 2\n";
        let theirs = "[a]\nx = 1\n\n[b]\ny = 2 # why\n";
        let right = "[a]\nx = 1\nn = 1\n\n[b]\ny = 2 # why\n";
        let check = |merged: &str| {
            merge_exactly([base, ours, theirs], toml_entries, || vec![merged.into()])
        };
        assert_eq!(check(right).as_deref(), Some(right));
        for wrong in [
            ours,
            theirs,
            "[a]\nx = 1 # why\nn = 1\n\n[b]\ny = 2\n",
            "[a]\nn = 1\nx = 1\n\n[b]\ny = 2 # why\n",
            "[b]\ny = 2 # why\n\n[a]\nx = 1\nn = 1\n",
            "[a]\nx = 1\nn = 1\nextra = 1\n\n[b]\ny = 2 # why\n",
            "[a]\nx = 1\nn = 1\n\n[b]\ny = 2 # why\n# extra\n",
            "not toml",
        ] {
            assert_eq!(check(wrong), None, "{wrong}");
        }
    }

    /// A `Cargo.lock` of `(name, version, dependencies)`.
    fn cargo_lock(packages: &[(&str, &str, &[&str])]) -> String {
        let mut out = String::from("version = 4\n");
        for (name, version, deps) in packages {
            out.push_str(&format!(
                "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n"
            ));
            if !deps.is_empty() {
                out.push_str("dependencies = [\n");
                deps.iter()
                    .for_each(|dep| out.push_str(&format!(" \"{dep}\",\n")));
                out.push_str("]\n");
            }
        }
        out
    }

    #[test]
    fn a_cargo_lock_only_gains_packages() {
        let base = cargo_lock(&[("app", "0.1.0", &["serde"]), ("serde", "1.0.1", &[])]);
        let gains_log = cargo_lock(&[
            ("app", "0.1.0", &["log", "serde"]),
            ("log", "0.4.0", &[]),
            ("serde", "1.0.1", &[]),
        ]);
        let gains_url = cargo_lock(&[
            ("app", "0.1.0", &["serde", "url"]),
            ("serde", "1.0.1", &[]),
            ("url", "2.0.0", &["serde"]),
        ]);
        assert_eq!(
            merge("Cargo.lock", [&base, &gains_log, &gains_url]),
            Some(cargo_lock(&[
                ("app", "0.1.0", &["log", "serde", "url"]),
                ("log", "0.4.0", &[]),
                ("serde", "1.0.1", &[]),
                ("url", "2.0.0", &["serde"]),
            ]))
        );

        let upgrade =
            |version| cargo_lock(&[("app", "0.1.0", &["serde"]), ("serde", version, &[])]);
        let drops_serde = cargo_lock(&[("app", "0.1.0", &[])]);
        let metadata = |text: &str| format!("{text}\n[metadata]\n\"checksum a\" = \"1\"\n");
        let second = |version| {
            cargo_lock(&[
                ("app", "0.1.0", &["serde"]),
                ("serde", "1.0.1", &[]),
                ("serde", version, &[]),
            ])
        };
        for (what, ours, theirs) in [
            (
                "both upgrade one package",
                upgrade("1.0.2"),
                upgrade("1.0.3"),
            ),
            (
                "one upgrades what the other's new package needs",
                upgrade("1.0.2"),
                gains_url.clone(),
            ),
            (
                "one removes what the other's new package needs",
                drops_serde,
                gains_url.clone(),
            ),
            (
                "one changes the format",
                base.replace("version = 4", "version = 3"),
                gains_url.clone(),
            ),
            (
                "a trailing section",
                metadata(&gains_log),
                metadata(&gains_url),
            ),
            (
                "a name that now means two packages",
                second("2.0.0"),
                gains_url.clone(),
            ),
        ] {
            assert_eq!(merge("Cargo.lock", [&base, &ours, &theirs]), None, "{what}");
            assert_eq!(
                merge("Cargo.lock", [&base, &theirs, &ours]),
                None,
                "{what}, swapped"
            );
        }
    }

    #[test]
    fn a_cargo_lock_that_lists_a_dependency_twice_goes_to_a_person() {
        let lock = |deps: &[&str]| cargo_lock(&[("app", "0.1.0", deps), ("x", "1.0.0", &[])]);
        let (base, ours) = (lock(&["x"]), lock(&["x", "x"]));
        let theirs = cargo_lock(&[
            ("app", "0.1.0", &["x", "y"]),
            ("x", "1.0.0", &[]),
            ("y", "1.0.0", &[]),
        ]);
        assert_eq!(merge("Cargo.lock", [&base, &ours, &theirs]), None);
    }

    /// Nobody can tell from the text whether the packages only one side added
    /// still fit an entry that changed, even when both sides changed it alike.
    #[test]
    fn a_lock_entry_both_sides_changed_the_same_way_goes_to_a_person() {
        let source = |text: &str| {
            text.replace(
                "name = \"serde\"\nversion = \"1.0.1\"\n",
                "name = \"serde\"\nversion = \"1.0.1\"\nsource = \"registry+https://mirror\"\n",
            )
        };
        let base = cargo_lock(&[("app", "0.1.0", &["serde"]), ("serde", "1.0.1", &[])]);
        let gains = |name| {
            cargo_lock(&[
                ("app", "0.1.0", &["serde"]),
                (name, "1.0.0", &["serde"]),
                ("serde", "1.0.1", &[]),
            ])
        };
        assert!(merge("Cargo.lock", [&base, &gains("b"), &gains("c")]).is_some());
        assert_eq!(
            merge(
                "Cargo.lock",
                [&base, &source(&gains("b")), &source(&gains("c"))]
            ),
            None
        );

        // Both stop needing `c`, and each adds a crate.
        let base = cargo_lock(&[("app", "0.1.0", &["c"]), ("c", "1.0.0", &[])]);
        let adds = |name, needs: &[&str]| {
            cargo_lock(&[
                ("app", "0.1.0", needs),
                ("c", "1.0.0", &[]),
                (name, "1.0.0", &[]),
            ])
        };
        let merge_crates =
            |needs| merge("Cargo.lock", [&base, &adds("d", needs), &adds("e", needs)]);
        assert!(merge_crates(&["c"]).is_some());
        assert_eq!(merge_crates(&[]), None);

        // The same upgrade in `packages`.
        let base = package_lock(3, &[("x", "1.0.0", None)]);
        let gains = |name, version| package_lock(3, &[(name, "1.0.0", None), ("x", version, None)]);
        let merge_lock = |version| {
            let (ours, theirs) = (gains("a", version), gains("b", version));
            merge("package-lock.json", [&base, &ours, &theirs])
        };
        assert!(merge_lock("1.0.0").is_some());
        assert_eq!(merge_lock("2.0.0"), None);

        let base = "{\n  \"lockfileVersion\": 2,\n  \"dependencies\": {\n    \"x\": {\n      \"version\": \"1.0.0\"\n    }\n  }\n}\n";
        let gains = |name: &str, version: &str| {
            base.replace(
                "    \"x\"",
                &format!("    \"{name}\": {{\n      \"version\": \"1.0.0\"\n    }},\n    \"x\""),
            )
            .replace(
                "\"x\": {\n      \"version\": \"1.0.0\"",
                &format!("\"x\": {{\n      \"version\": \"{version}\""),
            )
        };
        let merge = |version| {
            merge(
                "package-lock.json",
                [base, &gains("a", version), &gains("b", version)],
            )
        };
        assert!(merge("1.0.0").is_some());
        assert_eq!(merge("2.0.0"), None);
    }

    /// A `package-lock.json` of `(name, version, needs)`.
    fn package_lock(version: u32, packages: &[(&str, &str, Option<&str>)]) -> String {
        let mut entries = vec![format!(
            "    \"\": {{\n      \"name\": \"app\",\n      \"dependencies\": {{\n{}\n      }}\n    }}",
            packages.iter().map(|(name, _, _)| format!("        \"{name}\": \"*\"")).collect::<Vec<_>>().join(",\n")
        )];
        entries.extend(packages.iter().map(|(name, version, needs)| {
            let needs = needs.map_or(String::new(), |dep| {
                format!(",\n      \"dependencies\": {{\n        \"{dep}\": \"^1.0.0\"\n      }}")
            });
            format!(
                "    \"node_modules/{name}\": {{\n      \"version\": \"{version}\"{needs}\n    }}"
            )
        }));
        format!(
            "{{\n  \"name\": \"app\",\n  \"lockfileVersion\": {version},\n  \"packages\": {{\n{}\n  }}\n}}\n",
            entries.join(",\n")
        )
    }

    #[test]
    fn a_package_lock_only_gains_packages() {
        for path in ["package-lock.json", "npm-shrinkwrap.json"] {
            let base = package_lock(3, &[("x", "1.0.0", None)]);
            let gains_a = package_lock(3, &[("a", "1.0.0", None), ("x", "1.0.0", None)]);
            let gains_y = package_lock(3, &[("x", "1.0.0", None), ("y", "1.0.0", Some("x"))]);
            assert_eq!(
                merge(path, [&base, &gains_a, &gains_y]),
                Some(package_lock(
                    3,
                    &[
                        ("a", "1.0.0", None),
                        ("x", "1.0.0", None),
                        ("y", "1.0.0", Some("x"))
                    ]
                ))
            );
            for (what, ours) in [
                (
                    "one upgrades what the other's new package needs",
                    package_lock(3, &[("x", "2.0.0", None)]),
                ),
                (
                    "one removes what the other's new package needs",
                    package_lock(3, &[("z", "1.0.0", None)]),
                ),
                (
                    "one changes the format",
                    package_lock(2, &[("x", "1.0.0", None)]),
                ),
            ] {
                assert_eq!(
                    merge(path, [&base, &ours, &gains_y]),
                    None,
                    "{path}: {what}"
                );
                assert_eq!(
                    merge(path, [&base, &gains_y, &ours]),
                    None,
                    "{path}: {what}, swapped"
                );
            }
        }
    }

    #[test]
    fn a_yarn_lock_only_gains_packages() {
        let lock = |entries: &[&str]| format!("# yarn lockfile v1\n\n\n{}\n", entries.join("\n\n"));
        let (x, a, y) = (
            "x@^1.0.0:\n  version \"1.0.0\"",
            "a@^1.0.0:\n  version \"1.0.0\"",
            "y@^1.0.0:\n  version \"1.0.0\"\n  dependencies:\n    x \"^1.0.0\"",
        );
        let base = lock(&[x]);
        assert_eq!(
            merge("yarn.lock", [&base, &lock(&[a, x]), &lock(&[x, y])]),
            Some(lock(&[a, x, y]))
        );
        for (what, ours) in [
            (
                "one upgrades what the other's new package needs",
                lock(&[&x.replace("\"1.0.0\"", "\"1.9.0\"")]),
            ),
            ("one removes what the other's new package needs", lock(&[a])),
            (
                "one answers a range twice",
                lock(&[x, "y@^1.0.0, y@^1.2.0:\n  version \"1.2.0\""]),
            ),
            ("both add the same package", lock(&[a, x, y])),
        ] {
            assert_eq!(
                merge("yarn.lock", [&base, &ours, &lock(&[x, y])]),
                None,
                "{what}"
            );
        }
        // Another tool's lockfile is not a plain manifest.
        let nuget = "{\n  \"a\": \"1\"\n}\n";
        let add = |key: &str| nuget.replace("\"1\"\n", &format!("\"1\",\n  \"{key}\": \"1\"\n"));
        assert_eq!(
            merge("packages.lock.json", [nuget, &add("b"), &add("c")]),
            None
        );
    }

    /// Merges two versions of `src` in a repository whose DevMap store lists its
    /// `functions`, each running to the next blank line.
    fn merge_functions(
        path: &str,
        src: &str,
        functions: &[&str],
        ours: &str,
        theirs: &str,
    ) -> Option<String> {
        let spans: Vec<(&str, usize, usize)> = functions
            .iter()
            .map(|name| {
                let line = src
                    .lines()
                    .find(|l| l.contains(&format!("{name}(")) && !l.starts_with(' '))
                    .unwrap();
                let start = src.find(line).unwrap();
                let end = src[start..]
                    .find("\n\n")
                    .map_or(src.trim_end().len(), |n| start + n);
                (*name, start, end)
            })
            .collect();
        merge_symbols(path, src, &spans, ours, theirs)
    }

    /// Merges two versions of `src` in a repository whose DevMap store lists
    /// `symbols`, given as in [`seed_devmap_generation`].
    fn merge_symbols(
        path: &str,
        src: &str,
        symbols: &[(&str, usize, usize)],
        ours: &str,
        theirs: &str,
    ) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-b", "main", "."]);
        let repo = dir.path().canonicalize().unwrap();
        seed_devmap_generation(
            &devmap_extract::paths::store_path(&repo),
            &repo,
            1,
            1,
            &"1".repeat(40),
            path,
            src,
            symbols,
        );
        merge_in(&repo, path, [src, ours, theirs])
    }

    /// One file per language: an import, then `read_a` and `read_b`.
    struct ImportCase {
        paths: &'static [&'static str],
        import: &'static str,
        function: fn(&str, &str) -> String,
    }

    impl ImportCase {
        fn file(&self, path: &str, import: &str, a: &str, b: &str) -> String {
            let import = if import.is_empty() {
                String::new()
            } else {
                format!("{import}\n")
            };
            let package = if path.ends_with(".go") {
                "package app\n\n"
            } else {
                ""
            };
            format!(
                "{package}{}\n{import}\n{}\n{}",
                self.import,
                (self.function)("read_a", a),
                (self.function)("read_b", b)
            )
        }

        /// Ours adds `ours` and uses its name in `read_a`; theirs adds `theirs`
        /// and has `read_b` run `call`. Resolved both ways round, or neither.
        fn merge(
            &self,
            path: &str,
            [ours, a]: [&str; 2],
            [theirs, b]: [&str; 2],
        ) -> Option<String> {
            let base = self.file(path, "", "1", "2");
            let ours = self.file(path, ours, a, "2");
            let theirs = self.file(path, theirs, "1", b);
            let functions = ["read_a", "read_b"];
            let merged = merge_functions(path, &base, &functions, &ours, &theirs);
            let swapped = merge_functions(path, &base, &functions, &theirs, &ours);
            assert_eq!(
                merged.is_some(),
                swapped.is_some(),
                "{path}\n{ours}\n{theirs}"
            );
            merged
        }
    }

    const PYTHON: ImportCase = ImportCase {
        paths: &["app.py"],
        import: "import os",
        function: |name, body| format!("def {name}(p):\n    return {body}\n"),
    };
    const JS_TS: ImportCase = ImportCase {
        paths: &["a.ts", "a.tsx", "a.js", "a.jsx", "a.mjs", "a.cjs"],
        import: "import os from 'os';",
        function: |name, body| format!("export function {name}(p) {{\n  return {body};\n}}\n"),
    };
    const RUST: ImportCase = ImportCase {
        paths: &["a.rs"],
        import: "use std::fs;",
        function: |name, body| format!("pub fn {name}(p: u8) -> u8 {{\n    {body}\n}}\n"),
    };
    const GO: ImportCase = ImportCase {
        paths: &["a.go"],
        import: "import \"os\"",
        function: |name, body| format!("func {name}(p int) int {{\n\treturn {body}\n}}\n"),
    };

    /// Two imports that bind one name in different ways, for each form a
    /// language has.
    const SAME_NAME: &[(ImportCase, &str, &[[&str; 2]])] = &[
        (
            PYTHON,
            "dumps(p)",
            &[
                ["from marshal import dumps", "from json import dumps"],
                [
                    "from marshal import dump as dumps",
                    "from json import dumps",
                ],
                ["from marshal import load, dumps", "from json import dumps"],
                ["import marshal as dumps", "from json import dumps"],
                ["import marshal as dumps", "import dumps.fast"],
                ["from . import dumps", "from .json import dumps"],
            ],
        ),
        (
            JS_TS,
            "parse(p)",
            &[
                ["import { parse } from 'a';", "import { parse } from 'b';"],
                ["import parse from 'a';", "import { parse } from 'b';"],
                [
                    "import { x as parse } from 'a';",
                    "import { parse } from 'b';",
                ],
                [
                    "import * as parse from 'a';",
                    "import b, { parse } from 'b';",
                ],
                [
                    "import parse, { x } from 'a';",
                    "import b, * as parse from 'b';",
                ],
                [
                    "import type { parse } from 'a';",
                    "import { parse } from 'b';",
                ],
                [
                    "import { type parse } from 'a';",
                    "import { default as parse } from 'b'",
                ],
                ["import $ from 'jquery';", "import { $ } from 'zx';"],
            ],
        ),
        (
            RUST,
            "parse(p)",
            &[
                ["use a::parse;", "use b::parse;"],
                ["use a::x as parse;", "use b::parse;"],
                ["use a::{x, parse};", "use b::parse;"],
                ["use a::{x::{self as parse}, y};", "use b::{c::{parse}};"],
                ["use a::parse::{self, x};", "use b::parse;"],
                // The second path starts at what the first brings in.
                ["use a::json;", "use json::parse;"],
            ],
        ),
        (
            GO,
            "rand.Int(p)",
            &[
                ["import \"crypto/rand\"", "import \"math/rand\""],
                ["import rand \"example.com/dice\"", "import \"math/rand\""],
                ["import \"crypto/rand\"", "import \"math/rand/v2\""],
                ["import \"crypto/rand\"", "import rand \"math/rand\""],
            ],
        ),
    ];

    #[test]
    fn two_new_imports_of_one_name_go_to_a_person() {
        let mut wrong = Vec::new();
        for (case, call, pairs) in SAME_NAME {
            for path in case.paths {
                for [ours, theirs] in *pairs {
                    // Each side uses its own, and neither sees the other's.
                    if case.merge(path, [ours, call], [theirs, call]).is_some() {
                        wrong.push(format!("{path}, functions: {ours} / {theirs}"));
                    }
                    // Nothing but the imports, as in a file of re-exports.
                    if case.merge(path, [ours, "1"], [theirs, "2"]).is_some() {
                        wrong.push(format!("{path}, imports: {ours} / {theirs}"));
                    }
                }
            }
        }
        // A Go block, where a line is only the path.
        let block =
            |line: &str| format!("package app\n\nimport (\n\t\"os\"\n{line})\n\nfunc a() {{}}\n");
        let sides = ["", "\t\"crypto/rand\"\n", "\t\"math/rand\"\n"].map(block);
        if merge("a.go", sides.each_ref().map(String::as_str)).is_some() {
            wrong.push("a.go, in a block".into());
        }
        // Two re-exports: the package has one `dumps`.
        let init = |line: &str| format!("from .core import run\n{line}\n__all__ = []\n");
        let sides = ["", "from .fast import dumps\n", "from .slow import dumps\n"].map(init);
        if merge("pkg/__init__.py", sides.each_ref().map(String::as_str)).is_some() {
            wrong.push("pkg/__init__.py".into());
        }
        assert_eq!(wrong, [""; 0], "merged all the same");
    }

    #[test]
    fn a_new_import_of_a_name_the_other_side_uses_goes_to_a_person() {
        let mut wrong = Vec::new();
        for (case, name, imports) in [
            (
                PYTHON,
                "open",
                &[
                    "from gzip import open",
                    "from gzip import x, y as open",
                    "import gzip as open",
                    "import open.x",
                    // Nothing says which names these bring in.
                    "from gzip import *",
                ][..],
            ),
            (
                JS_TS,
                "fetch",
                &[
                    "import fetch from 'node-fetch';",
                    "import { fetch } from 'undici';",
                    "import { request as fetch } from 'undici';",
                    "import * as fetch from 'undici';",
                    "import undici, { fetch } from 'undici'",
                    "import type { fetch } from 'undici';",
                ],
            ),
            (
                RUST,
                "drop",
                &[
                    "use a::drop;",
                    "use a::x as drop;",
                    "use a::{b, c::{drop}};",
                    "use a::drop::{self};",
                    "use a::*;",
                    "use a::{b, c::*};",
                    "use a::Trait as _;",
                ],
            ),
            (
                GO,
                "copy",
                &[
                    "import \"example.com/copy\"",
                    "import copy \"example.com/x\"",
                    "import \"example.com/copy/v3\"",
                    "import . \"example.com/x\"",
                    "import _ \"example.com/x\"",
                    // Nothing says what this package calls itself.
                    "import \"example.com/go-copy\"",
                    "import \"gopkg.in/copy.v3\"",
                ],
            ),
        ] {
            let call = format!("{name}(p)");
            for path in case.paths {
                for import in imports {
                    if case.merge(path, [import, "1"], ["", &call]).is_some() {
                        wrong.push(format!("{path}: {import}"));
                    }
                }
            }
        }
        assert_eq!(wrong, [""; 0], "merged all the same");
    }

    #[test]
    fn imports_keep_a_written_order_that_decides_a_name() {
        // Sorted, `from marshal` would come first and lose to the module.
        let twice = "import marshal as dumps\nfrom marshal import dumps";
        assert_eq!(
            add_to_group("a.py", "import abc", twice, "import re").as_deref(),
            Some("import abc\nimport marshal as dumps\nfrom marshal import dumps\nimport re\n\nbody\n")
        );
        // `from gzip import *` may bring in an `open` of its own.
        assert_eq!(
            add_to_group(
                "a.py",
                "from gzip import *\nimport abc",
                "from codecs import open",
                "import re"
            )
            .as_deref(),
            Some("from gzip import *\nimport abc\nfrom codecs import open\nimport re\n\nbody\n")
        );
    }

    #[test]
    fn an_attribute_or_comment_stays_above_its_unnamed_import() {
        for (path, group, ours, theirs) in [
            (
                "a.rs",
                "#[cfg(unix)]\nuse c::*;\nuse d::D;",
                "use a::A;",
                "use b::B;",
            ),
            (
                "a.py",
                "# type: ignore\nfrom z import *\nimport re",
                "from a import b",
                "import abc",
            ),
        ] {
            assert_eq!(
                add_to_group(path, group, ours, theirs),
                Some(format!("{group}\n{ours}\n{theirs}\n\nbody\n"))
            );
            // Above another import on one side, it could belong to either.
            let (line, imports) = group.split_once('\n').unwrap();
            let side = |first: &str, last: &str| format!("{line}\n{first}{imports}{last}\n");
            let above = side(&format!("{ours}\n"), "");
            let below = side("", &format!("\n{theirs}"));
            assert_eq!(merge(path, [&side("", ""), &above, &below]), None);
        }
    }

    #[test]
    fn a_removed_star_import_or_a_name_imported_again_goes_to_a_person() {
        // Nobody can say what the removed line brought in.
        let base = PYTHON.file("app.py", "from gzip import *", "1", "2");
        let ours = PYTHON.file("app.py", "", "3", "2");
        let theirs = PYTHON.file("app.py", "from gzip import *", "1", "open(p)");
        let functions = ["read_a", "read_b"];
        assert_eq!(
            merge_functions("app.py", &base, &functions, &ours, &theirs),
            None
        );
        // Both add one line, and theirs then imports its name again.
        let both = "from json import dumps";
        let again = "from json import dumps\nfrom marshal import dumps";
        assert_eq!(
            PYTHON.merge("app.py", [both, "dumps(p)"], [again, "4"]),
            None
        );
    }

    #[test]
    fn a_new_import_changes_the_functions_that_already_used_its_name() {
        // `helper` read with the builtin; ours makes it `gzip.open`, and theirs
        // starts to call it.
        let file = |import: &str, a: &str, b: &str| {
            let functions = [("helper", "open(p)"), ("read_a", a), ("read_b", b)];
            let functions = functions.map(|(name, body)| (PYTHON.function)(name, body));
            format!("import os\n{import}\n{}", functions.join("\n"))
        };
        let merged = |import: &str| {
            merge_functions(
                "app.py",
                &file("", "1", "2"),
                &["helper", "read_a", "read_b"],
                &file(import, "3", "2"),
                &file("", "1", "helper(p)"),
            )
        };
        assert!(merged("from gzip import compress\n").is_some());
        assert_eq!(merged("from gzip import open\n"), None);
    }

    #[test]
    fn new_imports_of_different_names_still_merge() {
        for (case, ours, theirs) in [
            (
                PYTHON,
                ["from marshal import dumps", "dumps(p)"],
                ["from json import loads", "loads(p)"],
            ),
            (
                PYTHON,
                ["import json", "json.loads(p)"],
                ["from json import dumps", "dumps(p)"],
            ),
            (
                PYTHON,
                ["from .models import A", "A(p)"],
                ["from .models import B as C", "C(p)"],
            ),
            (
                JS_TS,
                ["import a, { b as c } from 'x';", "a(c, p)"],
                ["import * as x from 'x';", "x.b(p)"],
            ),
            (
                RUST,
                ["use a::{b, c as d};", "b(d, p)"],
                ["use a::c;", "c(p)"],
            ),
            (
                GO,
                ["import \"net\"", "net.Dial(p)"],
                ["import \"net/http\"", "http.Get(p)"],
            ),
            (
                GO,
                ["import \"math/rand/v2\"", "rand.Int(p)"],
                ["import v2 \"example.com/x\"", "v2.Int(p)"],
            ),
        ] {
            for path in case.paths {
                let merged = case.merge(path, ours, theirs).unwrap_or_else(|| {
                    panic!("{path}: {ours:?} / {theirs:?} goes to a person");
                });
                for text in ours.iter().chain(&theirs) {
                    assert!(merged.contains(text), "{path}: {text}\n{merged}");
                }
            }
        }
        // Both sides add the same line: they saw the same name.
        let same = "from json import dumps";
        assert!(PYTHON
            .merge("app.py", [same, "dumps(p)"], [same, "dumps(p, 1)"])
            .is_some());
    }

    #[test]
    fn a_change_inside_a_nested_function_changes_the_outer_one() {
        const SRC: &str = "def outer(p):\n    def inner(q):\n        return 1\n    def other(q):\n        return 2\n    return inner(p)\n\nclass Job:\n    def run(self):\n        return 3\n    def stop(self):\n        return 4\n\ndef free(p):\n    return 5\n";
        let span = |name: &'static str, from: &str, to: &str| {
            (
                name,
                SRC.find(from).unwrap(),
                SRC.find(to).unwrap() + to.len(),
            )
        };
        let symbols = [
            span("outer", "def outer", "return inner(p)"),
            span("inner", "def inner", "return 1"),
            span("other", "def other", "return 2"),
            span("Class Job", "class Job", "return 4"),
            span("run", "def run", "return 3"),
            span("stop", "def stop", "return 4"),
            span("free", "def free", "return 5"),
        ];
        let edit = |from: &str, to: &str| SRC.replace(from, to);
        let merged = |ours: &str, theirs: &str| {
            let merge = |ours, theirs| merge_symbols("app.py", SRC, &symbols, ours, theirs);
            let merged = merge(ours, theirs);
            assert_eq!(merged, merge(theirs, ours));
            merged
        };
        let inner = edit("return 1", "return 10");
        for (what, ours, theirs) in [
            ("a new call to the outer one", &inner, "outer(p)"),
            (
                "a new call to a method's class",
                &edit("return 3", "return 30"),
                "Job().stop()",
            ),
        ] {
            assert_eq!(
                merged(ours, &edit("return 5", &format!("return {theirs}"))),
                None,
                "{what}"
            );
        }
        assert_eq!(
            merged(&inner, &edit("return 2", "return 20")),
            None,
            "two parts of one function"
        );
        // Unrelated: another function, or two methods of one class.
        assert!(merged(&inner, &edit("return 5", "return 50")).is_some());
        assert!(merged(
            &edit("return 3", "return 30"),
            &edit("return 4", "return 40")
        )
        .is_some());
    }

    const APP_PY: &str = "import sys\n\ndef load(a):\n    b = a\n    return b\n\ndef save(a):\n    b = a\n    return b\n\n\nif __name__ == \"__main__\":\n    sys.exit(load(1))\n";

    #[test]
    fn functions_both_sides_add_stay_ahead_of_the_code_that_follows() {
        let add = |name: &str, body: &str| {
            APP_PY.replace(
                "\n\n\nif __name__",
                &format!("\n\ndef {name}(a):\n    {body}\n\n\nif __name__"),
            )
        };
        let merged = merge_functions(
            "app.py",
            APP_PY,
            &["load", "save"],
            &add("fetch", "return 2"),
            &add("store", "return 3"),
        )
        .unwrap();
        assert_eq!(
            merged,
            APP_PY.replace(
                "\n\n\nif __name__",
                "\n\ndef fetch(a):\n    return 2\n\ndef store(a):\n    return 3\n\n\nif __name__"
            )
        );
        // One calls the other's: neither side saw the final function.
        let calls = add("store", "return fetch(a)");
        assert_eq!(
            merge_functions(
                "app.py",
                APP_PY,
                &["load", "save"],
                &add("fetch", "return 2"),
                &calls
            ),
            None
        );
        // One edit that also extends the last function counts as changing both.
        let extends = add("fetch", "return 2").replacen(
            "    return b\n\ndef fetch",
            "    return b\n    log(b)\n\ndef fetch",
            1,
        );
        for caller in ["save", "fetch"] {
            let calls = APP_PY.replacen("    b = a\n", &format!("    b = {caller}(a)\n"), 1);
            let merged = merge_functions("app.py", APP_PY, &["load", "save"], &extends, &calls);
            assert_eq!(merged, None, "a caller of {caller}");
        }
        // Code that runs on load, not a declaration.
        for line in [
            "register(save)",
            "@app.route",
            "class Job(Base):",
            "def b(a=connect()):",
        ] {
            let ours = APP_PY.replace(
                "\n\n\nif __name__",
                &format!("\n\n{line}\n    pass\n\n\nif __name__"),
            );
            let merged = merge_functions(
                "app.py",
                APP_PY,
                &["load", "save"],
                &ours,
                &add("store", "return 3"),
            );
            assert_eq!(merged, None, "{line}");
        }
    }

    #[test]
    fn a_one_line_function_may_only_change_between_its_braces() {
        let base = "fn a(x: u8) -> u8 { 1 }\n\nfn b() -> u8 { 2 }\n";
        let theirs = base.replace("{ 2 }", "{ 20 }");
        let with = |line: &str| {
            let ours = base.replace("fn a(x: u8) -> u8 { 1 }", line);
            merge_functions("a.rs", base, &["a", "b"], &ours, &theirs)
        };
        assert_eq!(
            with("fn a(x: u8) -> u8 { 10 }").as_deref(),
            Some("fn a(x: u8) -> u8 { 10 }\n\nfn b() -> u8 { 20 }\n")
        );
        for line in [
            "fn a(x: u16) -> u8 { 1 }",
            "pub fn a(x: u8) -> u8 { 1 }",
            "fn a(x: u8) -> u8 { b() }",
            "fn a(x: u8) -> u8 { if x { 1 } }",
            "fn a(x: u8) -> u8 { 1 } fn c() {}",
            "fn a(x: u8) -> u8 {\n    1\n}",
            "",
        ] {
            assert_eq!(with(line), None, "{line}");
        }
    }

    #[test]
    fn a_function_changed_under_its_caller_goes_to_a_person() {
        let edit = |from: &str, to: &str| APP_PY.replacen(from, to, 1);
        let load = "def load(a):\n    b = a\n    return b\n";
        let save = "def save(a):\n    b = a\n    return b\n";
        let save_twice = edit(save, "def save(a):\n    b = a + a\n    return b\n");
        let merge = |ours: &str| {
            let merged = merge_functions("app.py", APP_PY, &["load", "save"], ours, &save_twice);
            let swapped = merge_functions("app.py", APP_PY, &["load", "save"], &save_twice, ours);
            assert_eq!(merged, swapped);
            merged
        };
        // Bodies that do not refer to each other.
        assert_eq!(
            merge(&edit(load, "def load(a):\n    b = a - 1\n    return b\n")),
            Some(save_twice.replacen(
                "def load(a):\n    b = a\n",
                "def load(a):\n    b = a - 1\n",
                1
            ))
        );
        for (what, replacement) in [
            (
                "a new call to the changed function",
                "def load(a):\n    b = save(a)\n    return b\n",
            ),
            (
                "a changed signature",
                "def load(a, c):\n    b = a\n    return b\n",
            ),
            (
                "a renamed function",
                "def read(a):\n    b = a\n    return b\n",
            ),
            ("a removed function", ""),
        ] {
            assert_eq!(merge(&edit(load, replacement)), None, "{what}");
        }

        // The import the other side's new code uses.
        let uses_sys = edit(load, "def load(a):\n    b = sys.argv\n    return b\n");
        let no_sys = APP_PY.replace("import sys\n", "import os\n");
        let functions = ["load", "save"];
        assert_eq!(
            merge_functions("app.py", APP_PY, &functions, &uses_sys, &no_sys),
            None
        );
        assert!(merge_functions("app.py", APP_PY, &functions, &save_twice, &no_sys).is_some());

        // A caller that was already there, whichever part of it changed.
        let calls = APP_PY.replace(load, "def load(a):\n    b = save(a)\n    return b\n");
        let ours = calls.replacen("return b", "return b + 1", 1);
        let theirs = calls.replace(save, "def save(a):\n    b = a + a\n    return b\n");
        assert_eq!(
            merge_functions("app.py", &calls, &["load", "save"], &ours, &theirs),
            None
        );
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
        // One side reordered and the other added: nothing says where the new key
        // goes in the new order.
        assert_eq!(
            merge_package_json(
                &of(&["a", "b", "c"]),
                &of(&["b", "a", "c"]),
                &of(&["a", "b", "c", "d"])
            ),
            None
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
        // A name alone is a function; another kind goes in front of its name.
        let kind_and_name = |symbol: &'_ str| match symbol.split_once(' ') {
            Some((kind, name)) => (kind.to_string(), name.to_string()),
            None => ("Function".to_string(), symbol.to_string()),
        };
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
            .map(|(symbol, start, end)| {
                let (kind, name) = kind_and_name(symbol);
                serde_json::json!({
                    "name": name,
                    "qualified_name": format!("{rel_path}::{name}"),
                    "kind": kind,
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
        for (ord, (symbol, start, end)) in symbols.iter().enumerate() {
            let (kind, name) = kind_and_name(symbol);
            let qname = format!("{rel_path}::{name}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1)",
                (
                    payload_id,
                    ord as i64,
                    &name,
                    &qname,
                    &kind,
                    *start as i64,
                    *end as i64,
                ),
            )
            .unwrap();
        }
    }

    /// Runs `f` and checks that the one extraction directory it created is gone.
    /// By path and not by a count of the temp dir, which other tests' own
    /// extractions change while this one runs.
    fn with_extract_dirs_removed<T>(f: impl FnOnce() -> T) -> T {
        take_test_base_extract_dirs();
        let out = f();
        let created = take_test_base_extract_dirs();
        assert_eq!(
            created.len(),
            1,
            "one extraction directory per run: {created:?}"
        );
        for dir in created {
            assert!(
                !dir.exists(),
                "isolated temp directory must be removed on exit: {}",
                dir.display()
            );
        }
        out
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
        let tree = with_extract_dirs_removed(|| {
            load_fresh_devmap_symbol_tree(
                Path::new("/nonexistent-repo-for-fallback"),
                "src/lib.rs",
                base_src,
                &mut DevMapFallbackBudget::single_file(),
            )
        });
        let tree = tree.expect("fallback devmap CLI must extract base spans");
        assert_eq!(tree.roots.len(), 2);
        assert_eq!(tree.nodes.len(), 2);
    }

    #[test]
    fn fallback_returns_cli_error_when_devmap_cli_is_missing() {
        let _binding = crate::devmap::cli::bind_test_binary("/nonexistent/devmap-binary-missing");
        let base_src = "fn alpha() -> i32 {\n    1\n}\n";
        let tree = with_extract_dirs_removed(|| {
            load_fresh_devmap_symbol_tree(
                Path::new("/nonexistent-repo-for-missing-cli"),
                "src/lib.rs",
                base_src,
                &mut DevMapFallbackBudget::single_file(),
            )
        });
        assert!(matches!(tree, Err(Tier2Failure::DevMapCliFailed(_))));
    }

    #[cfg(unix)]
    #[test]
    fn fallback_returns_timeout_error_and_removes_temp_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let slow_script = dir.path().join("slow-devmap.sh");
        std::fs::write(&slow_script, "#!/bin/sh\nsleep 60\n").unwrap();
        let mut perms = std::fs::metadata(&slow_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&slow_script, perms).unwrap();

        let _binding = crate::devmap::cli::bind_test_binary(slow_script.to_string_lossy());
        TEST_FALLBACK_DEADLINE.with(|slot| slot.set(Some(Duration::from_millis(120))));
        let start = std::time::Instant::now();
        let tree = with_extract_dirs_removed(|| {
            load_fresh_devmap_symbol_tree(
                Path::new("/nonexistent-repo-for-timeout"),
                "src/lib.rs",
                "fn alpha() -> i32 {\n    1\n}\n",
                &mut DevMapFallbackBudget::single_file(),
            )
        });
        let elapsed = start.elapsed();
        TEST_FALLBACK_DEADLINE.with(|slot| slot.set(None));

        assert!(
            matches!(tree, Err(Tier2Failure::DevMapCliFailed(_))),
            "timed-out CLI fallback must fail closed with DevMapCliFailed, got {tree:?}"
        );
        assert!(
            elapsed < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "fallback must enforce strict timeout, elapsed={elapsed:?}"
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
            "serde = { version = \"1.0\", features = [\"derive\"] }\nlog = \"0.4\"\n",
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
        // In two parts, because the licence check reads the rest of such a line as a licence.
        let license = concat!("# SPDX-License-", "Identifier: MIT OR Apache-2.0");
        assert!(merged.contains(license));
        // REUSE-IgnoreEnd
        assert!(merged.contains("name = \"demo\" # package name comment"));
        assert!(merged.contains("notes = \"\"\"\nmulti-line\ndescription\n\"\"\""));
        assert!(merged.contains("# Feature flags stay multi-line."));
        assert!(merged.contains("default = [\n    \"alpha\",\n    \"beta\",\n]"));
        assert!(merged.contains("[[bin]]\nname = \"waylode\"\npath = \"src/main.rs\""));
        assert!(merged.contains("[[bin]]\nname = \"wl\"\npath = \"src/bin/wl.rs\""));
        assert!(merged.contains("# Core serialization"));
        assert!(merged.contains("serde = { version = \"1.0\", features = [\"derive\"] }"));
        assert!(merged.contains("log = \"0.4\""));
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
                ("Struct Service", impl_s, impl_e),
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
                ("Class Calculator", cls_s, cls_e),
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
                ("Module tests", mod_s, mod_e),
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
                ("Struct Service", impl_s, impl_e),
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
        std::fs::write(&slow_script, "#!/bin/sh\nsleep 60\n").unwrap();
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
