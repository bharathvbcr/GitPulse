// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Code intelligence module: in-process devmap querying over devmap's resolved state directory.
//!
//! Links `devmap-query` and `devmap-store` directly without requiring a background
//! daemon or Unix socket. Provides fast symbol search, impact analysis, dependency
//! tracing, and dead code detection.

use crate::engine::git_cli::validate_repo_git_safe;
use crate::ipc_error::CommandError;
use devmap_query::contract::RepositoryAttribution;
use devmap_query::devmap_analyze::{
    DeadClusterReport, DeadEvidence, DeadSymbolReport, ExcludedPopulation, TestReachability,
};
use devmap_query::{
    Cancel, NameQueryFilter, Request, ResolutionAvailability, Response, Rung, RungHistogram,
    ScopeReport, SourceFreshness, StoreQueryEngine, UnresolvedNamesakes,
};
use devmap_resolve::model::ResolvedEdge;
use devmap_store::{CoverageGaps, Store, CURRENT_SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default token budget for in-process query operations.
pub mod blast;
pub use blast::{
    blast_report, blast_since, change_context_impact, ChangeImpactSummary, CodeintelBlastFile,
    CodeintelBlastFreshness, CodeintelBlastImpactedSymbol, CodeintelBlastModule,
    CodeintelBlastOwner, CodeintelBlastPayload, CodeintelBlastScope, CodeintelBlastSeed,
    CodeintelBlastTest, CodeintelBlastUnattributed, MAX_BLAST_DEPTH,
};
pub mod suspects;
pub use suspects::{
    suspects, CodeintelSuspect, CodeintelSuspectScope, CodeintelSuspectsPayload,
    CodeintelTouchedSymbol,
};
pub mod worktree_overlay;
pub use worktree_overlay::{
    load_worktree_overlay, provision_worktree_devmap, provision_worktree_devmap_stacked,
    provision_worktree_devmap_zero_copy, refuse_legacy_base_store_ref, sync_worktree_overlay,
    DevmapWorktreeProvision, StackedBaseMeta, WorktreeOverlayReport, MAX_OVERLAY_DIRTY_FILES,
    MAX_OVERLAY_FILE_BYTES,
};

pub const DEFAULT_CODEINTEL_BUDGET: u32 = 2000;

/// Hard cap on symbols returned for one file. A megabyte of generated source
/// can declare thousands of symbols; the collision and diff callers need a
/// bounded page, not the whole corpus.
pub const MAX_FILE_SYMBOLS: usize = 256;

/// Schema version this GitPulse build can read. Pinned to the linked
/// `devmap_store` constant so a re-vendor that drifts fails a test rather than
/// shipping a dead panel.
pub const SUPPORTED_STORE_SCHEMA: i32 = CURRENT_SCHEMA_VERSION;

/// Upstream `MAX_NEIGHBOR_TARGETS` — chunk affected-tests / neighbors seeds here.
pub const MAX_NEIGHBOR_TARGETS: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelSymbolHit {
    pub symbol_name: String,
    pub file_path: String,
    pub kind: String,
    pub span_start_line: u32,
    pub span_end_line: u32,
    pub source_span: String,
    /// Why `source_span` is empty, when it is empty because the file could not
    /// be read rather than because the symbol has no body.
    ///
    /// The engine computes this (`SymbolHit::source_unavailable_reason`) for
    /// exactly the case where the map names a file the working tree no longer
    /// has — a stale generation, a different checkout, a deleted file. Dropping
    /// it made a hit whose source could not be read render identically to one
    /// whose source is genuinely blank.
    pub source_unavailable_reason: Option<String>,
    /// Bytes withheld by the query budget, distinct from unreadable source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_span_omitted_bytes: Option<u32>,
    pub score: f32,
}

/// One symbol declared in a single file, with line spans for hunk joins.
///
/// Unlike a search hit this carries no source body and no score — the caller
/// already named the file, and the join is on line ranges.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelFileSymbol {
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: String,
    pub span_start_line: u32,
    pub span_end_line: u32,
}

/// Bounded symbols-in-file read against one DevMap generation.
///
/// `head_matches` is the whole point of carrying `requested_head_sha` and
/// `generation_head_sha` together: a caller that joins these spans to a
/// working-tree diff must refuse the join when the index was built at a
/// different commit. An empty `items` with `available: true` and
/// `head_matches: true` means the file genuinely has no indexed symbols;
/// `available: false` means the check could not run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelFileSymbols {
    pub available: bool,
    pub reason: Option<String>,
    pub file_path: String,
    pub requested_head_sha: String,
    pub generation_id: Option<u32>,
    pub generation_head_sha: Option<String>,
    /// True only when `generation_head_sha` equals `requested_head_sha`.
    pub head_matches: bool,
    pub items: Vec<CodeintelFileSymbol>,
    pub total: u32,
    pub shown: u32,
    pub truncated: bool,
}

impl CodeintelFileSymbols {
    fn unavailable(
        file_path: impl Into<String>,
        requested_head_sha: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
            file_path: file_path.into(),
            requested_head_sha: requested_head_sha.into(),
            generation_id: None,
            generation_head_sha: None,
            head_matches: false,
            items: Vec::new(),
            total: 0,
            shown: 0,
            truncated: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelEdge {
    pub source_file: String,
    pub target_file: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelDeadSymbol {
    pub symbol_name: String,
    pub file_path: String,
    pub confidence: f32,
    pub is_exempt: bool,
    pub exemption_reason: Option<String>,
    /// The unresolved call sites that name the symbol: why the row may be live
    /// code. Absent when the generation recorded none for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<DeadEvidence>,
    /// `tested_only` when tests still reach the symbol: deleting it breaks
    /// them. Absent on a generation that did not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_reachability: Option<TestReachability>,
    /// How many test entry points reach the symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_caller_count: Option<u32>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelRungHistogram {
    pub deterministic: usize,
    pub high: usize,
    pub speculative: usize,
    pub filtered_out: usize,
}

impl From<RungHistogram> for CodeintelRungHistogram {
    fn from(h: RungHistogram) -> Self {
        Self {
            deterministic: h.deterministic,
            high: h.high,
            speculative: h.speculative,
            filtered_out: h.filtered_out,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelResponse<T> {
    /// Whole-tree freshness for the generation behind this answer. Always an
    /// object: `fresh: null` plus a reason means the check did not run — never
    /// confuse that with a verified stale/fresh bool.
    pub source_freshness: SourceFreshness,
    pub available: bool,
    pub reason: Option<String>,
    pub items: Vec<T>,
    pub total: u32,
    pub shown: u32,
    pub truncated: bool,
    /// Set when the producer stopped early — distinct from budget truncation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
    /// What a reader of a complete answer should still know, such as a target
    /// whose name matches both a file and a symbol. Not a partial-answer flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What the uncommitted-worktree overlay contributed or could not: symbols recovered
    /// by the fallback scan, an unreadable overlay, or a failed or capped live change
    /// list. Present means the answer is not a plain index read; it is not an early stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_note: Option<String>,
    /// Population across the resolution ladder before any `min_rung` filter. For
    /// a trace, which is a whole path or none, the links of the path returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rungs: Option<CodeintelRungHistogram>,
    /// Groups of symbols that reference only each other. Set by `dead_symbols`:
    /// empty means the scan found none, absent that it did not run (see
    /// `dead_clusters_incomplete`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_clusters: Option<Vec<DeadClusterReport>>,
    /// Clusters found and not listed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dead_clusters_truncated: usize,
    /// Why `dead_clusters` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_clusters_incomplete: Option<String>,
    /// The uncalled symbols `dead_symbols` did not list, counted by language
    /// and reason, so a short list does not read as a clean one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded: Option<ExcludedPopulation>,
    /// Call sites that name an `impact` target and could not be bound to it:
    /// candidates to check, not callers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_namesakes: Option<UnresolvedNamesakes>,
    /// The path, language and kind filters the answer was restricted to, with
    /// the scoped and whole corpus sizes. Absent when nothing was narrowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeReport>,
}

impl<T> CodeintelResponse<T> {
    fn unverified_freshness() -> SourceFreshness {
        SourceFreshness::unverified(
            "this query did not verify whole-tree freshness; ask status for a live check",
        )
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            source_freshness: Self::unverified_freshness(),
            available: false,
            reason: Some(reason.into()),
            items: Vec::new(),
            total: 0,
            shown: 0,
            truncated: false,
            walk_incomplete: None,
            note: None,
            overlay_note: None,
            rungs: None,
            dead_clusters: None,
            dead_clusters_truncated: 0,
            dead_clusters_incomplete: None,
            excluded: None,
            unresolved_namesakes: None,
            scope: None,
        }
    }

    pub fn ok(items: Vec<T>, total: u32, shown: u32, truncated: bool) -> Self {
        Self {
            source_freshness: Self::unverified_freshness(),
            available: true,
            reason: None,
            items,
            total,
            shown,
            truncated,
            walk_incomplete: None,
            note: None,
            overlay_note: None,
            rungs: None,
            dead_clusters: None,
            dead_clusters_truncated: 0,
            dead_clusters_incomplete: None,
            excluded: None,
            unresolved_namesakes: None,
            scope: None,
        }
    }
}

fn merge_source_freshness(left: SourceFreshness, right: SourceFreshness) -> SourceFreshness {
    match (left.fresh, right.fresh) {
        (Some(false), _) => left,
        (_, Some(false)) => right,
        (Some(true), Some(true)) => left,
        _ => SourceFreshness::unverified(
            "combined answer did not verify whole-tree freshness for every facet",
        ),
    }
}

/// How many files the indexed generation could not read, or read only in part,
/// by kind. A fresh index is still missing whatever these count.
///
/// Counts alone, so the size is fixed: `devmap status --json` lists the paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelCoverageGaps {
    /// Discovery refused the path (unreadable, not text, a link out of the tree).
    pub discovery_refused: usize,
    pub parse_failed: usize,
    /// Declarations recovered by pattern after the grammar failed.
    pub pattern_recovered: usize,
    /// Parsed, but this build reads no calls for the language.
    pub call_blind: usize,
    /// Parsed, but this build reads no imports for the language.
    pub import_blind: usize,
    /// The extractor declined the file, such as a minified bundle.
    pub not_parsed: usize,
    /// Parsed with error nodes: part of the file is missing.
    pub partial_parse: usize,
    /// A resolution budget cut the candidate callers.
    pub resolution_budget: usize,
    /// Skipped for exceeding the source size limit.
    pub over_limit: usize,
    /// Skipped by index policy.
    pub excluded_by_policy: usize,
}

impl From<&CoverageGaps> for CodeintelCoverageGaps {
    fn from(gaps: &CoverageGaps) -> Self {
        // No `..`: a kind devmap adds must not compile until it is counted here.
        let CoverageGaps {
            discovery_refused,
            parse_failed,
            pattern_recovered,
            call_blind,
            import_blind,
            not_parsed,
            over_limit,
            excluded_by_policy,
            partial_parse,
            resolution_budget,
        } = gaps;
        Self {
            discovery_refused: discovery_refused.total,
            parse_failed: parse_failed.total,
            pattern_recovered: pattern_recovered.total,
            call_blind: call_blind.total,
            import_blind: import_blind.total,
            not_parsed: not_parsed.total,
            partial_parse: partial_parse.total,
            resolution_budget: resolution_budget.total,
            over_limit: over_limit.total,
            excluded_by_policy: excluded_by_policy.total,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelStatus {
    pub available: bool,
    #[serde(default)]
    pub is_fresh: Option<bool>,
    #[serde(default)]
    pub freshness_reason: Option<String>,
    /// Independent checks; null means this reader could not verify that facet.
    #[serde(default)]
    pub source_freshness: Option<bool>,
    #[serde(default)]
    pub analyzer_freshness: Option<bool>,
    #[serde(default)]
    pub pending_count: Option<usize>,
    pub db_path: String,
    pub generation_id: Option<u32>,
    pub total_files: Option<u32>,
    pub total_symbols: Option<u32>,
    pub total_edges: Option<u32>,
    pub reason: Option<String>,
    /// `schema_mismatch` when the map is in a format this build does not read.
    #[serde(default)]
    pub index_state: Option<String>,
    /// What rebuilds it. `None` when a rebuild is not the remedy.
    #[serde(default)]
    pub recovery_command: Option<String>,
    /// Files the generation could not read whole. `None` when no generation
    /// was read, never when it had no gaps. For a stacked lane these are the
    /// base generation's, as the file and symbol totals are.
    #[serde(default)]
    pub coverage_gaps: Option<CodeintelCoverageGaps>,
    /// Changed files the indexer has given up retrying: the map still holds
    /// what they were before.
    #[serde(default)]
    pub quarantined_count: Option<usize>,
}

/// Locates the code intelligence SQLite database for a repository.
pub fn devmap_db_path(repo_path: &str) -> PathBuf {
    map_path(Path::new(repo_path))
}

/// Locates the zero-copy mmap CSR graph sidecar (`<db_path>.csr`) for a repository.
#[cfg(test)]
fn devmap_csr_path(repo_path: &str) -> PathBuf {
    Store::csr_sidecar_path(&map_path(Path::new(repo_path)))
}

fn map_path(repo: &Path) -> PathBuf {
    devmap_query::paths::store_path(repo)
}

/// Parses unified-0 worktree diff hunks relative to `base_head_sha` (or `HEAD`)
/// via [`dc_regress::change::parse_diff`], bounded by
/// [`dc_regress::change::DIFF_OUTPUT_CAP`].
///
/// Shared between the worktree CSR overlay (`worktree_overlay.rs`) and
/// `waylode_change_context`'s bounded blast probe (`blast.rs`) so modified
/// dirty files seed only changed line ranges instead of whole files.
pub(crate) fn collect_worktree_diff_changes(
    repo: &Path,
    base_head_sha: Option<&str>,
) -> Result<std::collections::BTreeMap<String, dc_regress::change::FileChange>, String> {
    collect_worktree_diff_changes_with_cap(repo, base_head_sha, dc_regress::change::DIFF_OUTPUT_CAP)
}

pub(crate) fn collect_worktree_diff_changes_with_cap(
    repo: &Path,
    base_head_sha: Option<&str>,
    output_cap: usize,
) -> Result<std::collections::BTreeMap<String, dc_regress::change::FileChange>, String> {
    let base_ref = base_head_sha.filter(|s| !s.is_empty()).unwrap_or("HEAD");
    collect_diff_changes(repo, &[base_ref], output_cap)
}

/// The same ranges for what `commit` changes against `base`, read from the
/// object store alone: no checkout of either is needed.
pub(crate) fn collect_commit_diff_changes(
    repo: &Path,
    base: &str,
    commit: &str,
) -> Result<std::collections::BTreeMap<String, dc_regress::change::FileChange>, String> {
    collect_diff_changes(
        repo,
        &["--no-textconv", base, commit],
        dc_regress::change::DIFF_OUTPUT_CAP,
    )
}

fn collect_diff_changes(
    repo: &Path,
    revisions: &[&str],
    output_cap: usize,
) -> Result<std::collections::BTreeMap<String, dc_regress::change::FileChange>, String> {
    let mut args = vec!["diff", "--unified=0", "--no-color", "--no-ext-diff"];
    args.extend_from_slice(revisions);
    args.push("--");
    let (stdout, incomplete) = crate::engine::git_cli::git_bytes_capped(repo, &args, output_cap)
        .map_err(|err| format!("working-tree diff failed ({})", err.into_message()))?;
    if incomplete.is_some() {
        return Err(format!(
            "working-tree diff exceeded {output_cap} byte cap; fell back to whole-file seeding"
        ));
    }
    let diff_text = std::str::from_utf8(&stdout).map_err(|_| {
        "working-tree diff was not valid UTF-8; fell back to whole-file seeding".to_string()
    })?;
    let change_set = dc_regress::change::parse_diff(diff_text).map_err(|err| {
        format!(
            "working-tree diff could not be parsed ({}); fell back to whole-file seeding",
            err.describe()
        )
    })?;
    let mut by_path = std::collections::BTreeMap::new();
    for fc in change_set.files {
        by_path.insert(fc.path.clone(), fc);
    }
    Ok(by_path)
}

/// Resolves `repo_path` through the same gate every other repository-scoped
/// surface uses, and returns the canonical work tree.
///
/// The six entry points below took the caller's string and joined it straight
/// onto the map path, checking only that the resulting file existed. So `""`
/// resolved against the *server process's own* working directory and answered
/// about whatever repository it happened to be started in, and `"../other"`
/// reached out of the repository the caller named — a cross-repository read
/// driven purely by an argument documented as "absolute path to a git
/// repository". `gitpulse_status`, `gitpulse_ledger_events` and
/// `gitpulse_task_view` already refuse both; these did not.
///
/// [`validate_repo`] canonicalizes, so `..` segments and symlinks are resolved
/// *before* the map path is built rather than left for the filesystem to follow
/// afterwards, and it is the existing owner of this decision rather than a
/// second path policy standing beside it.
fn resolve_repo(repo_path: &str) -> Result<PathBuf, CommandError> {
    validate_repo_git_safe(repo_path)
}

/// A code map this build can not read because it is in another format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MapFormatMismatch {
    found: i32,
}

impl MapFormatMismatch {
    fn is_older(self) -> bool {
        self.found < SUPPORTED_STORE_SCHEMA
    }

    fn message(self) -> String {
        let found = self.found;
        if self.is_older() {
            format!(
                "The code map was built by an older version (format {found}; this one reads \
                 {SUPPORTED_STORE_SCHEMA}). Rebuild it with Build index, or \
                 `devmap build --manifest`. If this message stays after rebuilding, update \
                 devmap."
            )
        } else {
            format!(
                "The code map was built by a newer version (format {found}; this one reads \
                 {SUPPORTED_STORE_SCHEMA}). Update devmap or Waylode."
            )
        }
    }

    /// Only an older map is rebuilt. A rebuild does not write a newer one.
    fn recovery_command(self) -> Option<&'static str> {
        self.is_older().then_some("devmap build --manifest")
    }
}

/// Whether the store at `db_path` refused to open because of its format.
///
/// An older map is refused by type. So is a newer one with no reader floor; one
/// whose floor is above this build is refused in prose, so the stamp says it.
fn format_mismatch_of(db_path: &Path, error: &rusqlite::Error) -> Option<MapFormatMismatch> {
    if let Some((found, _)) = Store::unsupported_schema_versions(error) {
        return Some(MapFormatMismatch { found });
    }
    Store::stored_schema_version(db_path)
        .ok()
        .flatten()
        .filter(|found| *found > SUPPORTED_STORE_SCHEMA)
        .map(|found| MapFormatMismatch { found })
}

/// The format mismatch of the map `repo` holds itself, if that is why it can
/// not be read. `None` for a missing map and for every other failure.
fn map_format_mismatch(repo: &Path) -> Option<MapFormatMismatch> {
    let db_path = map_path(repo);
    if !db_path.is_file() {
        return None;
    }
    let error = Store::open_read_only(&db_path).err()?;
    format_mismatch_of(&db_path, &error)
}

/// What stands at `repo`'s own map path, asked before a copy of another
/// checkout's map is put there.
enum OwnMap {
    /// Readable, this checkout's, and holding this generation.
    Indexed(u32),
    /// Nothing of this checkout's to lose: no file, no generation, an older
    /// format, damage, or a map built for another folder.
    Replaceable,
    /// Stays as it is, for this reason.
    Kept(String),
}

/// Why nothing is to be written at `path` for `repo`, or `None` when it stays
/// inside `repo`. Links are followed on the nearest part of `path` that exists.
fn leads_outside(repo: &Path, path: &Path) -> Option<String> {
    let unread = |why: std::io::Error| {
        Some(format!(
            "this worktree's code map could not be read, so it was left in place: {why}"
        ))
    };
    let root = match std::fs::canonicalize(repo) {
        Ok(root) => root,
        Err(error) => return unread(error),
    };
    for part in path.ancestors() {
        match std::fs::symlink_metadata(part) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return unread(error),
            Ok(_) => {}
        }
        return match std::fs::canonicalize(part) {
            Ok(real) if real.starts_with(&root) => None,
            Ok(_) => Some("this worktree's code map folder leads outside the worktree".to_string()),
            Err(error) => unread(error),
        };
    }
    unread(std::io::ErrorKind::NotFound.into())
}

/// Whether the map was read to be another folder's: its newest generation names
/// a root that is not `repo`, there or gone. `false` when that cannot be told.
fn built_for_another_folder(store: &Store, repo: &Path) -> bool {
    let Ok(Some(root)) = store.stored_latest_generation_repo_root() else {
        return false;
    };
    let root = Path::new(&root);
    if !root.is_absolute() {
        return false;
    }
    match std::fs::canonicalize(root) {
        Ok(real) => std::fs::canonicalize(repo).is_ok_and(|repo| real != repo),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Reads without write access and converts nothing. A map is replaceable only
/// when that is what was read from it: anything that could not be told keeps it,
/// and so does a format newer than this build, whatever else is true of it.
fn classify_own_map(repo: &Path) -> OwnMap {
    let db_path = map_path(repo);
    let state_dir = devmap_query::paths::state_dir(repo);
    let state_is_in_repo = state_dir.strip_prefix(repo).is_ok();
    if state_is_in_repo {
        if let Some(reason) = leads_outside(repo, &db_path) {
            return OwnMap::Kept(reason);
        }
    } else if std::fs::symlink_metadata(&state_dir).is_ok() {
        if let Some(reason) = leads_outside(&state_dir, &db_path) {
            return OwnMap::Kept(reason);
        }
    }
    let newer = |found: i32| {
        OwnMap::Kept(format!(
            "this worktree's code map was written by a newer DevMap (schema {found}); \
             update Waylode"
        ))
    };
    let unread = |why: String| {
        OwnMap::Kept(format!(
            "this worktree's code map could not be read, so it was left in place: {why}"
        ))
    };
    let damaged = |error: &rusqlite::Error| {
        Store::sqlite_error_is_corrupt(error)
            || error.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase)
    };
    match std::fs::metadata(&db_path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return unread("it is not a regular file".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return OwnMap::Replaceable,
        Err(error) => return unread(error.to_string()),
    }
    let found = match Store::open_read_only(&db_path) {
        Ok(store) => match store.latest_generation_id() {
            Ok(Some(generation)) => match store.validate_repo_root(repo) {
                Ok(()) => OwnMap::Indexed(generation),
                Err(_) if built_for_another_folder(&store, repo) => OwnMap::Replaceable,
                Err(error) => OwnMap::Kept(format!(
                    "this worktree's code map was left in place: {error}"
                )),
            },
            Ok(None) => OwnMap::Replaceable,
            Err(error) if damaged(&error) => OwnMap::Replaceable,
            Err(error) => unread(error.to_string()),
        },
        Err(error) => match format_mismatch_of(&db_path, &error) {
            Some(mismatch) if mismatch.is_older() => OwnMap::Replaceable,
            Some(mismatch) => newer(mismatch.found),
            None if damaged(&error) => OwnMap::Replaceable,
            None => unread(error.to_string()),
        },
    };
    // A newer format can open here and still hold no generation this build sees.
    if matches!(found, OwnMap::Replaceable) {
        if let Ok(Some(stamped)) = Store::stored_schema_version(&db_path) {
            if stamped > SUPPORTED_STORE_SCHEMA {
                return newer(stamped);
            }
        }
    }
    found
}

/// Why `repo`'s own map gives no symbol graph, or `None` when it has no map.
/// For a caller that already found the graph unavailable: a map that is there
/// and could not be read is not the same as none.
pub(crate) fn unread_map_reason(repo: &Path) -> Option<String> {
    let repo = resolve_repo(&repo.to_string_lossy()).ok()?;
    if !map_path(&repo).exists() {
        return None;
    }
    Some(match open_local_indexed_store(&repo) {
        Err(error) => error,
        Ok(_) => "The code map has no symbol graph to read.".to_string(),
    })
}

/// Why a check that needs `repo`'s symbols did not run although `repo` has a
/// map. `None` when the graph was read, and for a missing map.
pub(crate) fn semantic_layer_unchecked(repo: &Path, graph_available: bool) -> Option<String> {
    if graph_available {
        return None;
    }
    unread_map_reason(repo).map(|why| format!("Symbol-level collisions not checked. {why}"))
}

enum OpenedRepoStore {
    Local(Store),
    Stacked {
        store: Store,
        meta: StackedBaseMeta,
        stacked: Box<devmap_query::StackedStore>,
    },
}

impl OpenedRepoStore {
    fn store(&self) -> &Store {
        match self {
            Self::Local(store) | Self::Stacked { store, .. } => store,
        }
    }

    fn stacked(&self) -> Option<&devmap_query::StackedStore> {
        match self {
            Self::Local(_) => None,
            Self::Stacked { stacked, .. } => Some(stacked.as_ref()),
        }
    }

    fn into_store(self) -> Store {
        match self {
            Self::Local(store) | Self::Stacked { store, .. } => store,
        }
    }

    fn into_store_and_stacked(self) -> (Store, Option<devmap_query::StackedStore>) {
        match self {
            Self::Local(store) => (store, None),
            Self::Stacked { store, stacked, .. } => (store, Some(*stacked)),
        }
    }
}

fn open_local_store(repo: &Path) -> Result<Store, String> {
    let db_path = map_path(repo);
    if !db_path.exists() {
        return Err(format!(
            "No devmap database at {}",
            db_path.to_string_lossy()
        ));
    }
    let store =
        Store::open_read_only(&db_path).map_err(|e| match format_mismatch_of(&db_path, &e) {
            Some(mismatch) => mismatch.message(),
            None => format!("Failed to open devmap database: {e}"),
        })?;
    store
        .validate_repo_root(repo)
        .map_err(|error| error.to_string())?;
    Ok(store)
}

pub(super) fn open_local_indexed_store(repo: &Path) -> Result<Store, String> {
    let store = open_local_store(repo)?;
    match store.latest_generation_id() {
        Ok(Some(_)) => Ok(store),
        Ok(None) => Err(format!(
            "No generation indexed in {}; the code map has not been built yet",
            map_path(repo).to_string_lossy()
        )),
        Err(e) => Err(format!("Failed to read devmap generation: {e}")),
    }
}

fn open_store_any(repo: &Path) -> Result<OpenedRepoStore, String> {
    worktree_overlay::refuse_legacy_base_store_ref(repo).map_err(CommandError::into_message)?;
    let has_stacked = worktree_overlay::has_stack_lease_or_legacy_ref(repo);
    let prefer_stacked = has_stacked && worktree_overlay::is_sparse_worktree(repo);
    if prefer_stacked {
        match worktree_overlay::open_verified_stacked_store(repo) {
            Ok(Some((store, meta, stacked))) => {
                return Ok(OpenedRepoStore::Stacked {
                    store,
                    meta,
                    stacked: Box::new(stacked),
                });
            }
            Ok(None) => {}
            Err(e) => return Err(e.into_message()),
        }
    }
    if map_path(repo).exists() {
        return open_local_store(repo).map(OpenedRepoStore::Local);
    }
    if has_stacked {
        match worktree_overlay::open_verified_stacked_store(repo) {
            Ok(Some((store, meta, stacked))) => {
                return Ok(OpenedRepoStore::Stacked {
                    store,
                    meta,
                    stacked: Box::new(stacked),
                });
            }
            Ok(None) => {}
            Err(e) => return Err(e.into_message()),
        }
    }
    Err(format!(
        "No devmap database at {}",
        map_path(repo).to_string_lossy()
    ))
}

/// The store file `repo` is answered from, or `None` when there is none to read.
///
/// Makes the choice [`open_store_any`] makes, in the same order: keep the two
/// in step, or an answer names a store it was not read from.
fn answering_store_path(repo: &Path) -> Option<String> {
    worktree_overlay::refuse_legacy_base_store_ref(repo).ok()?;
    let local = map_path(repo);
    let has_local = local.exists();
    if worktree_overlay::has_stack_lease_or_legacy_ref(repo)
        && (!has_local || worktree_overlay::is_sparse_worktree(repo))
    {
        match worktree_overlay::open_verified_stacked_store(repo) {
            Ok(Some((_, meta, _))) => return Some(meta.base_db_path),
            Ok(None) => {}
            Err(_) => return None,
        }
    }
    has_local.then(|| local.to_string_lossy().into_owned())
}

/// Which checkout and store an answer for `repo_path` was read from, for the
/// MCP surface: one server process answers for many repositories, so a caller
/// checks `root` before it trusts the rest.
///
/// A path that was refused was not read at all, so it has an empty `root` and
/// no store, never the caller's own words back as if they had been checked.
pub fn repository_attribution(repo_path: &str) -> RepositoryAttribution {
    match resolve_repo(repo_path) {
        Ok(repo) => RepositoryAttribution::new(
            repo.to_string_lossy(),
            answering_store_path(&repo),
            "repo_path",
        ),
        Err(_) => RepositoryAttribution::new("", None, "unresolved"),
    }
}

#[cfg(test)]
fn open_store(repo: &Path) -> Result<Store, String> {
    open_store_any(repo).map(OpenedRepoStore::into_store)
}

/// Opens the store AND requires that it actually hold an indexed generation.
///
/// The five query surfaces below all answered from a store that opened but held
/// nothing, and `CodeintelResponse::ok` with an empty list is indistinguishable
/// from a completed search that found no matches. So a repository whose map had
/// never been built — or was still building — reported "no callers", "no
/// dependencies" and "no dead symbols": a check that could not run, rendering
/// exactly like one that ran and found nothing clean.
///
/// `status` deliberately does NOT use this. It has to tell "no database",
/// "no generation yet" and "database unreadable" apart, because those call for
/// three different actions, and collapsing them here would lose that.
fn open_indexed_store_any(repo: &Path) -> Result<OpenedRepoStore, String> {
    let opened = open_store_any(repo)?;
    match opened.store().latest_generation_id() {
        Ok(Some(_)) => Ok(opened),
        Ok(None) => Err(format!(
            "No generation indexed in {}; the code map has not been built yet",
            map_path(repo).to_string_lossy()
        )),
        Err(e) => Err(format!("Failed to read devmap generation: {e}")),
    }
}

fn open_indexed_store(repo: &Path) -> Result<Store, String> {
    open_indexed_store_any(repo).map(OpenedRepoStore::into_store)
}

/// Validates the repository and opens its built map — the whole preamble every
/// query surface shares.
pub(crate) fn open_repo_map(repo_path: &str) -> Result<Store, CommandError> {
    open_indexed_store(&resolve_repo(repo_path)?).map_err(CommandError::from)
}

fn open_repo_map_with_stacked(
    repo_path: &str,
) -> Result<(Store, Option<devmap_query::StackedStore>), CommandError> {
    open_indexed_store_any(&resolve_repo(repo_path)?)
        .map(OpenedRepoStore::into_store_and_stacked)
        .map_err(CommandError::from)
}

/// Opens a zero-copy [`devmap_store::CsrGraphReader`] for the repository's latest
/// DevMap generation (using `<db_path>.csr` via `mmap` when present and matching,
/// or materialising from `generation_edges`).
pub fn open_repo_csr_graph(repo_path: &str) -> Result<devmap_store::CsrGraphReader, CommandError> {
    let opened = open_indexed_store_any(&resolve_repo(repo_path)?).map_err(CommandError::from)?;
    let reader_opt = match opened {
        OpenedRepoStore::Local(store) => store
            .open_latest_csr_sidecar()
            .map_err(|e| CommandError::from(format!("Failed to open CSR graph: {e}")))?,
        OpenedRepoStore::Stacked {
            store,
            meta,
            stacked,
        } => match worktree_overlay::open_verified_stacked_csr(&meta, &stacked)? {
            Some(reader) => Some(reader),
            None => store
                .open_latest_csr_sidecar()
                .map_err(|e| CommandError::from(format!("Failed to open CSR graph: {e}")))?,
        },
    };
    match reader_opt {
        Some(reader) => Ok(reader),
        None => Err(CommandError::from(format!(
            "No generation indexed in {}; the code map has not been built yet",
            devmap_db_path(repo_path).to_string_lossy()
        ))),
    }
}

/// Refuses a blank query argument instead of answering it.
///
/// A whitespace-only search query is not a search that found nothing: the
/// engine short-circuits it to an empty *Available* response, which renders as
/// "no symbol matches that" for a caller who asked nothing. The other surfaces
/// funnel a blank argument into "… is not indexed" or "… has no indexed
/// traversal start" — true statements that name the map rather than the
/// mistake, and that read as a finding about the repository.
fn require_argument(label: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{label} must not be blank"));
    }
    Ok(())
}

/// Carries the engine's own refusal across the wire boundary.
///
/// `devmap-query` answers `Unavailable { reason }` whenever it could not resolve
/// what was asked: the file is not indexed, the file could not be parsed, the
/// target has no indexed traversal start, there is no indexed path between two
/// symbols. Every call site here used to funnel that through
/// [`CodeintelResponse::ok`], which hardcodes `available: true, reason: None` —
/// so a typo'd or newly added symbol came back `total: 0, items: []`, byte for
/// byte what a symbol with genuinely no callers returns. An agent following this
/// repository's own instruction to check its blast radius before editing read
/// that as "nothing calls this, safe to change". The reason the engine went to
/// the trouble of computing is the only thing separating the two cases, so it is
/// what crosses the boundary.
fn from_engine<S, T>(response: Response<S>, map: impl Fn(S) -> T) -> CodeintelResponse<T> {
    // No `..`: a field devmap adds must not compile until it is carried or
    // listed here as left out.
    let Response {
        items,
        total,
        shown,
        truncated,
        resolution,
        walk_incomplete,
        note,
        rungs,
        source_freshness,
        dead_clusters,
        dead_clusters_truncated,
        dead_clusters_incomplete,
        excluded,
        unresolved_namesakes,
        scope,
        // `total - shown`, and a cut to the result budget would leave it stale.
        hidden: _,
        tokens_used: _,
        // Typed forms of what `walk_incomplete` and `reason` say, and hints.
        honesty: _,
        index_state: _,
        recovery_action: _,
        recovery: _,
        // File-level verdicts, and what only an unused filter sets.
        unreachable_files: _,
        unreachable_files_detailed: _,
        unwired_candidates: _,
        unwired_candidates_detailed: _,
        unwired_excluded: _,
        unwired_incomplete: _,
        access_accounting: _,
        delta_basis: _,
    } = response;
    let mut out = match resolution {
        ResolutionAvailability::Unavailable { reason } => CodeintelResponse::unavailable(reason),
        ResolutionAvailability::Available => CodeintelResponse::ok(
            items.into_iter().map(map).collect(),
            total,
            shown,
            truncated,
        ),
    };
    out.walk_incomplete = walk_incomplete.and_then(|reason| {
        fold_qualification_reason(std::iter::once(reason), QUALIFICATION_MAX_CHARS)
    });
    out.note = note;
    out.rungs = rungs.map(CodeintelRungHistogram::from);
    out.source_freshness = source_freshness;
    out.dead_clusters = dead_clusters;
    out.dead_clusters_truncated = dead_clusters_truncated;
    out.dead_clusters_incomplete = dead_clusters_incomplete;
    out.excluded = excluded;
    out.unresolved_namesakes = unresolved_namesakes;
    out.scope = scope;
    out
}

fn parse_min_rung(min_rung: Option<&str>) -> Result<Option<Rung>, String> {
    match min_rung.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("deterministic") => Ok(Some(Rung::Deterministic)),
        Some("high") => Ok(Some(Rung::High)),
        Some("speculative") => Ok(Some(Rung::Speculative)),
        Some(other) => Err(format!(
            "min_rung must be deterministic|high|speculative, got {other}"
        )),
    }
}

fn map_edge(edge: ResolvedEdge) -> CodeintelEdge {
    CodeintelEdge {
        source_file: edge.source_file,
        target_file: edge.target_file,
        source_symbol: edge.source_symbol,
        target_symbol: edge.target_symbol,
        confidence: edge.confidence.0,
    }
}

/// Cooperative cancel token for long walks — thin alias over the kernel's.
pub type QueryCancel = Cancel;

/// Wall-clock backstop for long UI walks. Freeing the await without tripping
/// this flag leaves the blocking traversal running on the pool.
pub const QUERY_CANCEL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// The one shared deadline timer behind every cancellable query.
///
/// A single long-lived thread sleeps on a condvar until the earliest
/// registered deadline (with no timeout at all when nothing is registered, so
/// an idle process takes no wakeups) and trips that query's cancel flag.
/// Registering is a map insert, not a thread, so query rate cannot exhaust
/// threads and the deadline cannot silently disappear under load.
mod deadline_timer {
    use super::Cancel;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    /// Most deadlines held at once. A registration past it fails closed; it is
    /// far above any UI call rate times the 30 s deadline.
    pub(super) const MAX_PENDING: usize = 65_536;

    /// Identifies one registration so it can be withdrawn on completion.
    pub(super) type TimerKey = (Instant, u64);

    #[derive(Default)]
    struct State {
        next_id: u64,
        due: BTreeMap<TimerKey, Cancel>,
        closed: bool,
    }

    #[derive(Default)]
    struct Shared {
        state: Mutex<State>,
        wake: Condvar,
        /// Times the worker loop has come round, so a test can tell an idle
        /// sleep from a spin.
        #[cfg(test)]
        passes: std::sync::atomic::AtomicU64,
        /// Worker passes that should panic, so a test can drive the restart path.
        #[cfg(test)]
        panics_left: std::sync::atomic::AtomicU32,
    }

    impl Shared {
        fn lock(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn run(&self) {
            // Declared before `state`, so it drops after the lock is released.
            let _fail_closed = TripPendingOnUnwind(self);
            let mut state = self.lock();
            loop {
                if state.closed {
                    return;
                }
                #[cfg(test)]
                self.passes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                #[cfg(test)]
                if self
                    .panics_left
                    .try_update(
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                        |n| n.checked_sub(1),
                    )
                    .is_ok()
                {
                    panic!("injected deadline timer panic");
                }
                let now = Instant::now();
                let mut fired = Vec::new();
                while let Some(entry) = state.due.first_entry() {
                    if entry.key().0 > now {
                        break;
                    }
                    fired.push(entry.remove());
                }
                if !fired.is_empty() {
                    // Trip outside the lock so registration is never held up.
                    drop(state);
                    for cancel in fired {
                        cancel.cancel();
                    }
                    state = self.lock();
                    continue;
                }
                let wait = state
                    .due
                    .keys()
                    .next()
                    .map(|(at, _)| at.saturating_duration_since(now));
                state = match wait {
                    None => self
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner),
                    Some(wait) => {
                        self.wake
                            .wait_timeout(state, wait)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                };
            }
        }
    }

    /// A worker that panics may be restarted, or may be given up on for good,
    /// and either way the deadlines it held are no longer guaranteed. Tripping
    /// them is the fail-closed answer: a cancelled query reports itself, an
    /// untimed one runs on unseen.
    struct TripPendingOnUnwind<'a>(&'a Shared);

    impl Drop for TripPendingOnUnwind<'_> {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                return;
            }
            let pending = std::mem::take(&mut self.0.lock().due);
            for cancel in pending.into_values() {
                cancel.cancel();
            }
        }
    }

    pub(super) struct DeadlineTimer {
        shared: Arc<Shared>,
        thread: JoinHandle<()>,
    }

    impl DeadlineTimer {
        pub(super) fn start() -> std::io::Result<Self> {
            let shared = Arc::new(Shared::default());
            let worker = Arc::clone(&shared);
            let thread =
                crate::supervisor::spawn_service(super::DEADLINE_THREAD, move || worker.run())?;
            Ok(Self { shared, thread })
        }

        /// False once the supervised thread has given up (repeated panics), at
        /// which point nothing registered would ever fire.
        pub(super) fn is_running(&self) -> bool {
            !self.thread.is_finished()
        }

        /// Trip `cancel` after `after`. Errors, rather than leaving the query
        /// untimed, when the timer cannot honour the deadline.
        pub(super) fn register(
            &self,
            cancel: &Cancel,
            after: Duration,
        ) -> Result<TimerKey, String> {
            if !self.is_running() {
                return Err("the deadline timer thread has stopped".into());
            }
            let at = Instant::now()
                .checked_add(after)
                .ok_or_else(|| "the query deadline overflows the clock".to_string())?;
            let mut state = self.shared.lock();
            if state.closed {
                return Err("the deadline timer is shut down".into());
            }
            if state.due.len() >= MAX_PENDING {
                return Err(format!("{MAX_PENDING} query deadlines are already pending"));
            }
            let key = (at, state.next_id);
            state.next_id += 1;
            let earliest = state.due.keys().next().is_none_or(|first| key < *first);
            state.due.insert(key, cancel.clone());
            drop(state);
            if earliest {
                self.shared.wake.notify_one();
            }
            Ok(key)
        }

        /// Withdraw a registration. False when it already fired or was removed.
        pub(super) fn deregister(&self, key: &TimerKey) -> bool {
            self.shared.lock().due.remove(key).is_some()
        }

        #[cfg(test)]
        pub(super) fn pending(&self) -> usize {
            self.shared.lock().due.len()
        }
    }

    impl Drop for DeadlineTimer {
        fn drop(&mut self) {
            self.shared.lock().closed = true;
            self.shared.wake.notify_all();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::test_support::coverage_relaxed;
        use std::sync::atomic::Ordering;
        use std::sync::Weak;

        fn passes(timer: &DeadlineTimer) -> u64 {
            timer.shared.passes.load(Ordering::Relaxed)
        }

        #[test]
        fn an_idle_timer_sleeps_without_waking() {
            let timer = DeadlineTimer::start().expect("start timer");
            std::thread::sleep(coverage_relaxed(Duration::from_millis(300)));
            // One pass to find nothing to do, then an untimed wait: a spin or a
            // poll interval would count in the hundreds.
            assert!(passes(&timer) <= 2, "idle passes: {}", passes(&timer));
        }

        #[test]
        fn a_far_deadline_is_one_timed_wait_not_a_poll() {
            let timer = DeadlineTimer::start().expect("start timer");
            let cancel = Cancel::new();
            timer
                .register(&cancel, Duration::from_secs(3600))
                .expect("register");
            std::thread::sleep(coverage_relaxed(Duration::from_millis(300)));
            assert!(passes(&timer) <= 3, "passes: {}", passes(&timer));
            assert!(!cancel.is_cancelled());
        }

        fn timer_with_policy(
            name: &'static str,
            policy: crate::supervisor::Policy,
        ) -> DeadlineTimer {
            let shared = Arc::new(Shared::default());
            let worker = Arc::clone(&shared);
            let thread = crate::supervisor::spawn_service_with(name, policy, move || worker.run())
                .expect("start timer");
            DeadlineTimer { shared, thread }
        }

        fn fragile(max_fast_failures: u32) -> crate::supervisor::Policy {
            crate::supervisor::Policy {
                base: Duration::from_millis(1),
                cap: Duration::from_millis(2),
                healthy_after: Duration::from_secs(60),
                max_fast_failures,
            }
        }

        fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
            let limit = Instant::now() + coverage_relaxed(Duration::from_secs(5));
            while !done() {
                assert!(Instant::now() < limit, "timed out: {what}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn a_worker_that_gives_up_leaves_no_registered_query_untimed() {
            const THREAD: &str = "codeintel-cancel-deadline";
            let timer = timer_with_policy(THREAD, fragile(2));
            let parked = Cancel::new();
            timer
                .register(&parked, Duration::from_secs(3600))
                .expect("register");
            // Every pass from here panics, until the supervisor gives up.
            timer.shared.panics_left.store(100, Ordering::SeqCst);
            let earlier = Cancel::new();
            timer
                .register(&earlier, Duration::from_secs(3599))
                .expect("register wakes the worker into its panics");
            wait_for("the supervisor gives up", || !timer.is_running());
            assert!(
                parked.is_cancelled() && earlier.is_cancelled(),
                "queries registered with a timer that then stopped for good would never be \
                 timed out; they must be tripped, not left running untimed"
            );
            timer
                .register(&Cancel::new(), Duration::from_secs(1))
                .expect_err("a stopped timer refuses new registrations");

            // Replacing the stopped timer clears the stopped record it left.
            let mut slot = Some(Arc::new(timer));
            let fresh = super::super::running_timer(&mut slot, DeadlineTimer::start)
                .expect("replacement timer");
            assert!(fresh.is_running());
            assert!(
                !crate::supervisor::degraded()
                    .iter()
                    .any(|d| d.subsystem == THREAD),
                "the replaced timer's stopped record must not outlive it"
            );
        }

        #[test]
        fn a_worker_the_supervisor_restarts_keeps_firing_into_the_same_state() {
            let timer = timer_with_policy("codeintel-cancel-deadline-restart", fragile(8));
            timer.shared.panics_left.store(1, Ordering::SeqCst);
            timer
                .register(&Cancel::new(), Duration::from_secs(3600))
                .expect("register wakes the worker into its panic");
            wait_for("the one panic is spent", || {
                timer.shared.panics_left.load(Ordering::SeqCst) == 0
            });
            let after = Cancel::new();
            timer
                .register(&after, Duration::from_millis(40))
                .expect("register after the restart");
            wait_for("a deadline set after the restart fires", || {
                after.is_cancelled()
            });
            assert!(timer.is_running());
        }

        #[test]
        fn short_deadlines_registered_behind_a_long_one_all_fire_on_time() {
            let timer = Arc::new(DeadlineTimer::start().expect("start timer"));
            let parked = Cancel::new();
            timer
                .register(&parked, Duration::from_secs(3600))
                .expect("register");
            let slack = coverage_relaxed(Duration::from_millis(750));
            let handles: Vec<_> = (0..16)
                .map(|t| {
                    let timer = Arc::clone(&timer);
                    std::thread::spawn(move || {
                        for round in 0..25u64 {
                            std::thread::sleep(Duration::from_micros((t * 37 + round * 11) % 900));
                            let batch: Vec<_> = [20u64, 40, 80]
                                .into_iter()
                                .map(|ms| {
                                    let cancel = Cancel::new();
                                    let after = Duration::from_millis(ms);
                                    let at = Instant::now();
                                    timer.register(&cancel, after).expect("register");
                                    (cancel, after, at)
                                })
                                .collect();
                            for (cancel, after, at) in batch {
                                while !cancel.is_cancelled() {
                                    assert!(
                                        at.elapsed() < after + slack,
                                        "a {after:?} deadline had not fired after {:?}",
                                        at.elapsed()
                                    );
                                    std::thread::sleep(Duration::from_millis(1));
                                }
                            }
                        }
                    })
                })
                .collect();
            for handle in handles {
                handle.join().expect("registering thread");
            }
            assert!(!parked.is_cancelled());
            assert_eq!(timer.pending(), 1, "only the parked deadline remains");
        }

        #[test]
        fn dropping_the_timer_stops_its_thread() {
            let timer = DeadlineTimer::start().expect("start timer");
            let cancel = Cancel::new();
            timer
                .register(&cancel, Duration::from_secs(3600))
                .expect("register");
            let shared: Weak<Shared> = Arc::downgrade(&timer.shared);
            drop(timer);
            let limit = Instant::now() + coverage_relaxed(Duration::from_secs(5));
            while shared.upgrade().is_some() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                shared.upgrade().is_none(),
                "the worker still holds the timer state after the timer dropped"
            );
        }

        #[test]
        fn a_full_timer_refuses_instead_of_leaving_a_query_untimed() {
            let timer = DeadlineTimer::start().expect("start timer");
            let cancel = Cancel::new();
            {
                let mut state = timer.shared.lock();
                for id in 0..MAX_PENDING as u64 {
                    state.due.insert(
                        (Instant::now() + Duration::from_secs(3600), id),
                        cancel.clone(),
                    );
                }
            }
            let err = timer
                .register(&Cancel::new(), Duration::from_secs(1))
                .expect_err("a full timer must refuse");
            assert!(err.contains("pending"), "{err}");
        }
    }
}

use deadline_timer::{DeadlineTimer, TimerKey};

/// The process-wide timer, started on first use and started again if its
/// thread ever stopped. An error means no deadline can be honoured right now.
fn shared_timer() -> Result<std::sync::Arc<DeadlineTimer>, String> {
    static TIMER: std::sync::Mutex<Option<std::sync::Arc<DeadlineTimer>>> =
        std::sync::Mutex::new(None);
    let mut slot = TIMER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    running_timer(&mut slot, DeadlineTimer::start)
}

/// The timer in `slot` if its thread is alive, else a freshly `start`ed one
/// placed there.
fn running_timer(
    slot: &mut Option<std::sync::Arc<DeadlineTimer>>,
    start: impl FnOnce() -> std::io::Result<DeadlineTimer>,
) -> Result<std::sync::Arc<DeadlineTimer>, String> {
    if let Some(timer) = slot.as_ref().filter(|timer| timer.is_running()) {
        return Ok(std::sync::Arc::clone(timer));
    }
    let timer = std::sync::Arc::new(
        start().map_err(|e| format!("could not start the deadline timer: {e}"))?,
    );
    *slot = Some(std::sync::Arc::clone(&timer));
    crate::supervisor::note_recovered(DEADLINE_SUBSYSTEM);
    // The replaced thread's own "stopped" record would otherwise outlive it.
    crate::supervisor::note_recovered(DEADLINE_THREAD);
    Ok(timer)
}

const DEADLINE_SUBSYSTEM: &str = "codeintel deadline";
/// The timer thread's name, which is also its supervisor record's subsystem.
const DEADLINE_THREAD: &str = "codeintel-cancel-deadline";

/// A registered query: its cancel flag and the deadline entry to withdraw
/// when it finishes.
struct Registered {
    cancel: Cancel,
    deadline: (std::sync::Arc<DeadlineTimer>, TimerKey),
    /// Another live query held this token when this one registered, so a
    /// `finish` by token cannot say which of them it belongs to.
    token_reused: bool,
}

impl Registered {
    /// Take the deadline back when the query is done. A reused token's
    /// deadline is left to expire instead: withdrawing it on the other
    /// query's finish would leave the one still running untimed.
    fn withdraw(&self) {
        if !self.token_reused {
            self.deadline.0.deregister(&self.deadline.1);
        }
    }
}

fn cancel_registry() -> &'static std::sync::Mutex<std::collections::HashMap<String, Registered>> {
    static REGISTRY: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Registered>>,
    > = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Register a cancel flag for `token`, also tripped after [`QUERY_CANCEL_DEADLINE`].
///
/// UI dismiss (file switch, unmount) calls [`cancel_query`] with the same token
/// so the walk stops rather than only having its answer ignored. If the
/// deadline cannot be registered the returned flag is already tripped and the
/// failure is logged: a query is never handed out untimed.
pub fn begin_cancellable_query(token: Option<&str>) -> Cancel {
    begin_cancellable_query_with(token, QUERY_CANCEL_DEADLINE, shared_timer)
}

fn begin_cancellable_query_with(
    token: Option<&str>,
    deadline: std::time::Duration,
    timer: impl FnOnce() -> Result<std::sync::Arc<DeadlineTimer>, String>,
) -> Cancel {
    let cancel = Cancel::new();
    let registration = timer().and_then(|timer| {
        let key = timer.register(&cancel, deadline)?;
        Ok((timer, key))
    });
    let deadline = match registration {
        Ok(deadline) => deadline,
        Err(reason) => {
            log::error!(target: "codeintel", "cancellable query refused, no deadline: {reason}");
            crate::supervisor::note_degraded(DEADLINE_SUBSYSTEM, &reason);
            cancel.cancel();
            return cancel;
        }
    };
    // A query without a token has no handle to finish by, so its entry waits
    // out its deadline; that is a map slot for 30 s, never a thread. Reusing a
    // live token replaces the registry entry; both queries keep their
    // deadlines (see `Registered::withdraw`).
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        let mut map = cancel_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let token_reused = map.contains_key(token);
        map.insert(
            token.to_string(),
            Registered {
                cancel: cancel.clone(),
                deadline,
                token_reused,
            },
        );
    }
    cancel
}

/// Trip a previously registered query cancel token (user dismiss / navigation).
pub fn cancel_query(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let removed = cancel_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(token);
    match removed {
        Some(registered) => {
            registered.cancel.cancel();
            registered.withdraw();
            true
        }
        None => false,
    }
}

/// Drop a finished token so the registry cannot grow with every request, and
/// withdraw its deadline so the timer holds nothing for a completed query.
pub fn finish_cancellable_query(token: Option<&str>) {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return;
    };
    let removed = cancel_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(token);
    if let Some(registered) = removed {
        registered.withdraw();
    }
}

/// An unavailable status, carrying the path we looked at and why we stopped.
fn status_unavailable(db_path: String, reason: String) -> CodeintelStatus {
    CodeintelStatus {
        available: false,
        is_fresh: None,
        freshness_reason: Some(reason.clone()),
        source_freshness: None,
        analyzer_freshness: None,
        pending_count: None,
        db_path,
        generation_id: None,
        total_files: None,
        total_symbols: None,
        total_edges: None,
        reason: Some(reason),
        index_state: None,
        recovery_command: None,
        coverage_gaps: None,
        quarantined_count: None,
    }
}

fn evaluate_zero_copy_status(
    worktree: &Path,
    anchor_root: &Path,
    store: &Store,
    summary: &devmap_store::StoreStatus,
    stacked: Option<&devmap_query::StackedStore>,
) -> (Option<bool>, Option<String>) {
    let (wt_fresh, mut wt_reason) = worktree_overlay::verify_zero_copy_worktree_freshness(
        worktree,
        anchor_root,
        store,
        summary,
    );
    if wt_fresh == Some(false) {
        if let Some(st) = stacked.filter(|st| {
            st.has_delta_changes()
                && worktree_overlay::is_stacked_delta_fully_synced(worktree, store, st)
        }) {
            let ov = st.overlay();
            wt_reason = Some(format!(
                "worktree has synced stacked delta changes ({} modified, {} deleted); base generation awaits full rebuild",
                ov.modified_files.len(),
                ov.tombstoned_files.len(),
            ));
        }
    }
    let non_source_reason = if summary.analyzer_freshness == Some(false) {
        Some("stored extraction payload is obsolete; rebuild with the current analyzer".to_string())
    } else if summary.source_freshness.is_none() {
        summary.degraded_reason.clone()
    } else {
        None
    };
    let combined = match (wt_reason, non_source_reason) {
        (Some(a), Some(b)) if a != b => Some(format!("{a}; {b}")),
        (Some(a), _) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    (wt_fresh, combined)
}

/// Reports the availability and metrics of the repository's code intelligence graph.
pub fn status(repo_path: &str) -> CodeintelStatus {
    status_with(repo_path, false, false)
}

/// [`status`] with optional `no_freshness_walk` and `summary` flags matching the
/// canonical `devmap_status` MCP contract.
///
/// When `no_freshness_walk` is true, skips the whole-tree filesystem freshness
/// walk (`Store::status_without_freshness_walk`) so callers can inspect index
/// counts without paying disk walk latency. When `summary` is true, omits
/// verbose coverage-gap detail from the returned status payload.
pub fn status_with(
    repo_path: &str,
    no_freshness_walk: bool,
    summary_only: bool,
) -> CodeintelStatus {
    // A repository path we refused to resolve has no map path to report. The
    // empty string is what `HealthPanel` already renders as "unknown"; echoing
    // the joined candidate instead would print a relative
    // `.devcouncil/codeintel/devmap.sqlite` for `repo_path: ""` — the exact
    // resolve-against-our-own-cwd behaviour this gate exists to refuse.
    let repo = match resolve_repo(repo_path) {
        Ok(repo) => repo,
        Err(e) => return status_unavailable(String::new(), e.into_message()),
    };
    let default_db_str = map_path(&repo).to_string_lossy().into_owned();

    let opened = match open_store_any(&repo) {
        Ok(s) => s,
        Err(e) => {
            let mut status = status_unavailable(default_db_str, e);
            // Only when the format is the reason reported, not merely also true.
            let mismatch = map_format_mismatch(&repo).filter(|mismatch| {
                let message = mismatch.message();
                status.reason.as_deref() == Some(message.as_str())
            });
            if let Some(mismatch) = mismatch {
                status.index_state = Some("schema_mismatch".to_string());
                status.recovery_command = mismatch.recovery_command().map(str::to_string);
            }
            return status;
        }
    };

    let mut out = match opened {
        OpenedRepoStore::Local(store) => {
            let summary = match if no_freshness_walk {
                store.status_without_freshness_walk(&default_db_str)
            } else {
                store.status(&default_db_str)
            } {
                Ok(summary) => summary,
                Err(e) => {
                    return status_unavailable(default_db_str, format!("Database error: {e}"))
                }
            };
            let Some(gen_id) = summary.latest_generation else {
                return status_unavailable(
                    default_db_str,
                    "No generation indexed in database".into(),
                );
            };

            CodeintelStatus {
                available: true,
                is_fresh: Some(summary.is_fresh()),
                freshness_reason: summary.freshness_reason(),
                source_freshness: summary.source_freshness,
                analyzer_freshness: summary.analyzer_freshness,
                pending_count: Some(summary.pending_count),
                db_path: default_db_str,
                generation_id: Some(gen_id),
                total_files: latest_file_count(&store, gen_id),
                total_symbols: u32::try_from(summary.node_count).ok(),
                total_edges: u32::try_from(summary.edge_count).ok(),
                reason: None,
                index_state: None,
                recovery_command: None,
                coverage_gaps: Some((&summary.coverage_gaps).into()),
                quarantined_count: Some(summary.quarantined_count),
            }
        }
        OpenedRepoStore::Stacked {
            store,
            meta,
            stacked,
        } => {
            let db_str = meta.base_db_path;
            let summary = match if no_freshness_walk {
                store.status_without_freshness_walk(&db_str)
            } else {
                store.status(&db_str)
            } {
                Ok(summary) => summary,
                Err(e) => return status_unavailable(db_str, format!("Database error: {e}")),
            };
            let Some(gen_id) = summary.latest_generation else {
                return status_unavailable(db_str, "No generation indexed in database".into());
            };
            let (wt_fresh, combined_reason) = if no_freshness_walk {
                (
                    None,
                    Some("freshness walk skipped by no_freshness_walk".to_string()),
                )
            } else {
                evaluate_zero_copy_status(
                    &repo,
                    &meta.anchor_repo_root,
                    &store,
                    &summary,
                    Some(stacked.as_ref()),
                )
            };
            let is_fresh = summary.pending_count == 0
                && summary.analyzer_freshness == Some(true)
                && wt_fresh == Some(true)
                && combined_reason.is_none();

            CodeintelStatus {
                available: true,
                is_fresh: Some(is_fresh),
                freshness_reason: combined_reason,
                source_freshness: wt_fresh,
                analyzer_freshness: summary.analyzer_freshness,
                pending_count: Some(summary.pending_count),
                db_path: db_str,
                generation_id: Some(gen_id),
                total_files: latest_file_count(&store, gen_id),
                total_symbols: u32::try_from(summary.node_count).ok(),
                total_edges: u32::try_from(summary.edge_count).ok(),
                reason: None,
                index_state: None,
                recovery_command: None,
                coverage_gaps: Some((&summary.coverage_gaps).into()),
                quarantined_count: Some(summary.quarantined_count),
            }
        }
    };
    if summary_only {
        out.coverage_gaps = None;
    }
    out
}

/// Files in generation `gen_id`, without reading the generation's file rows.
///
/// devmap has no `COUNT(*)` over `generation_files` on its public surface, but
/// it records the number in `build_history` inside the generation's own write
/// transaction — so for the generation that row describes, it *is* that count
/// (measured identical to `latest_file_hashes().len()` on the 65 MB map, at
/// 49 µs against 50 ms). The generation id is checked rather than assumed:
/// history rows are retained 500 deep while generations are pruned to 2, and a
/// database migrated up from before the table existed carries generations with
/// no history row at all. When the newest row describes some other generation,
/// the count is recomputed the slow, certain way rather than attributed to the
/// wrong build.
fn latest_file_count(store: &Store, gen_id: u32) -> Option<u32> {
    if let Ok(history) = store.build_history(1) {
        if let Some(row) = history.first().filter(|row| row.generation_id == gen_id) {
            return u32::try_from(row.files).ok();
        }
    }
    store
        .latest_file_hashes()
        .ok()
        .and_then(|files| u32::try_from(files.len()).ok())
}

/// What the MCP `devmap_*` name queries (`search`, `explore`) ask beyond the
/// app's plain query. `Default` is the plain query, which is what the app
/// commands run.
#[derive(Debug, Clone, Default)]
pub struct NameQueryOptions {
    /// Repository-relative path prefixes the symbols must sit under.
    pub paths: Vec<String>,
    /// Languages, as the index labels them.
    pub languages: Vec<String>,
    /// Symbol kinds, matched ignoring case.
    pub kinds: Vec<String>,
    /// Run the whole-tree freshness check before answering.
    ///
    /// Every query opens its own read-only [`Store`], and the engine stamps an
    /// answer with the verdict that store remembers, which for a store nobody
    /// has run `status` on is "not checked". The check walks the tree, so the
    /// app's interactive commands leave it off; the MCP surface turns it on so
    /// `fresh` is a verified boolean wherever the store can say.
    pub verify_freshness: bool,
    /// `explore` only: carry each definition's source span, callers and
    /// callees, as the standalone `devmap mcp` tool does. The app's panel
    /// reads the identities alone.
    pub neighborhood: bool,
}

impl NameQueryOptions {
    /// The engine's filter, or why it refused the paths, languages or kinds.
    fn filter(&self) -> Result<Option<NameQueryFilter>, String> {
        NameQueryFilter::new(&self.paths, &self.languages, &self.kinds).map_err(|e| e.to_string())
    }
}

struct OpenedCheckedStore {
    repo: PathBuf,
    store: Store,
    anchor_root: Option<PathBuf>,
    stacked: Option<devmap_query::StackedStore>,
    freshness_override: Option<SourceFreshness>,
    unrun: Option<String>,
}

/// Opens the built map and, when `verify` is set, runs the whole-tree check on
/// that store so the engine's answers carry its verdict.
fn open_repo_map_checked(
    repo_path: &str,
    verify: bool,
) -> Result<OpenedCheckedStore, CommandError> {
    let repo = resolve_repo(repo_path)?;
    let opened = open_indexed_store_any(&repo).map_err(CommandError::from)?;
    match opened {
        OpenedRepoStore::Local(store) => {
            let unrun = if verify {
                match store.status(&map_path(&repo).to_string_lossy()) {
                    Err(e) => Some(format!("whole-tree freshness check failed: {e}")),
                    Ok(status)
                        if status.source_freshness.is_none() && status.pending_count == 0 =>
                    {
                        Some(status.degraded_reason.unwrap_or_else(|| {
                            "whole-tree freshness check produced no verdict".to_string()
                        }))
                    }
                    Ok(_) => None,
                }
            } else {
                None
            };
            Ok(OpenedCheckedStore {
                repo,
                store,
                anchor_root: None,
                stacked: None,
                freshness_override: None,
                unrun,
            })
        }
        OpenedRepoStore::Stacked {
            store,
            meta,
            stacked,
        } => {
            let gen_id = store.latest_generation_id().ok().flatten();
            let (freshness_override, unrun) = if verify {
                match store.status(&meta.base_db_path) {
                    Err(e) => (
                        Some(SourceFreshness {
                            fresh: None,
                            generation_id: gen_id,
                            reason: Some(format!("whole-tree freshness check failed: {e}")),
                            verified_age_ms: None,
                        }),
                        None,
                    ),
                    Ok(summary) => {
                        let (wt_fresh, combined_reason) = evaluate_zero_copy_status(
                            &repo,
                            &meta.anchor_repo_root,
                            &store,
                            &summary,
                            Some(stacked.as_ref()),
                        );
                        (
                            Some(SourceFreshness {
                                fresh: wt_fresh,
                                generation_id: summary.latest_generation.or(gen_id),
                                reason: combined_reason,
                                verified_age_ms: None,
                            }),
                            None,
                        )
                    }
                }
            } else {
                (None, None)
            };
            Ok(OpenedCheckedStore {
                repo,
                store,
                anchor_root: Some(meta.anchor_repo_root),
                stacked: Some(*stacked),
                freshness_override,
                unrun,
            })
        }
    }
}

fn apply_checked_freshness(
    freshness: &mut SourceFreshness,
    override_freshness: Option<&SourceFreshness>,
    unrun: Option<&str>,
) {
    if let Some(ov) = override_freshness {
        *freshness = ov.clone();
    } else if let (None, Some(why)) = (freshness.fresh, unrun) {
        freshness.reason = Some(why.to_string());
    }
}

struct WorktreeHitContext {
    repo: PathBuf,
    anchor_root: Option<PathBuf>,
    synced_stacked_files: std::collections::HashSet<PathBuf>,
    live_deltas: Option<std::collections::HashMap<String, worktree_overlay::DeltaKind>>,
    /// Why the live worktree change list is missing or partial.
    degraded: Vec<String>,
}

impl WorktreeHitContext {
    fn load(opened: &OpenedCheckedStore) -> Self {
        let mut degraded = Vec::new();
        let mut synced_stacked_files = std::collections::HashSet::new();
        if let Some(ref st) = opened.stacked {
            for (rel_path, expected_b3) in &st.overlay().modified_files {
                if let Ok(Some(bytes)) = worktree_overlay::read_bounded_file(
                    &opened.repo.join(rel_path),
                    worktree_overlay::MAX_OVERLAY_FILE_BYTES,
                ) {
                    if devmap_query::blake3_hash(&bytes) == *expected_b3 {
                        synced_stacked_files.insert(rel_path.clone());
                    }
                }
            }
        }
        let live_deltas = if opened.anchor_root.is_some() {
            let gen_head = opened.store.latest_generation_head_sha().ok().flatten();
            match worktree_overlay::collect_worktree_deltas(&opened.repo, gen_head.as_deref()) {
                Ok((rows, truncated)) => {
                    if truncated {
                        degraded.push(format!(
                            "live change list capped at {} files; later changes are not reflected",
                            worktree_overlay::MAX_OVERLAY_DIRTY_FILES
                        ));
                    }
                    Some(rows.into_iter().collect())
                }
                Err(e) => {
                    degraded.push(format!(
                        "live worktree changes unavailable: {}",
                        e.message()
                    ));
                    None
                }
            }
        } else {
            None
        };
        Self {
            repo: opened.repo.clone(),
            anchor_root: opened.anchor_root.clone(),
            synced_stacked_files,
            live_deltas,
            degraded,
        }
    }

    /// Records this context's degradations on a response.
    fn annotate<T>(&self, out: &mut CodeintelResponse<T>) {
        if self.degraded.is_empty() {
            return;
        }
        let joined = self.degraded.join("; ");
        out.overlay_note = Some(match out.overlay_note.take() {
            Some(existing) if !existing.is_empty() => format!("{existing}; {joined}"),
            _ => joined,
        });
    }

    fn is_tombstoned(&self, file_path: &str) -> bool {
        self.live_deltas.as_ref().and_then(|m| m.get(file_path))
            == Some(&worktree_overlay::DeltaKind::Deleted)
    }

    fn sanitize_span(
        &self,
        file_path: &str,
        source_span: &mut String,
        source_unavailable_reason: &mut Option<String>,
        source_span_omitted_bytes: &mut Option<u32>,
    ) {
        if self.synced_stacked_files.contains(Path::new(file_path)) {
            return;
        }
        let Some(ref anchor) = self.anchor_root else {
            return;
        };
        let modified_in_wt = self.live_deltas.as_ref().and_then(|m| m.get(file_path))
            == Some(&worktree_overlay::DeltaKind::Modified)
            || {
                let wt_file = self.repo.join(file_path);
                wt_file.is_file() && {
                    let read = |p: &Path| {
                        worktree_overlay::read_bounded_file(
                            p,
                            worktree_overlay::MAX_OVERLAY_FILE_BYTES,
                        )
                        .ok()
                        .flatten()
                    };
                    // A file over the bound cannot be compared, so it is treated as modified.
                    match (read(&wt_file), read(&anchor.join(file_path))) {
                        (Some(a), Some(b)) => a != b,
                        _ => true,
                    }
                }
            };
        if modified_in_wt {
            *source_span = String::new();
            *source_span_omitted_bytes = None;
            *source_unavailable_reason =
                Some("file modified in worktree since indexed generation".to_string());
        }
    }
}

/// Searches symbols using in-process code graph index.
pub fn search(
    repo_path: &str,
    query: &str,
    token_budget: Option<u32>,
) -> CodeintelResponse<CodeintelSymbolHit> {
    search_with(repo_path, query, token_budget, &NameQueryOptions::default())
}

/// [`search`] narrowed by path, language and kind, optionally with a verified
/// freshness verdict. `total` counts only the matches that pass the filter.
pub fn search_with(
    repo_path: &str,
    query: &str,
    token_budget: Option<u32>,
    options: &NameQueryOptions,
) -> CodeintelResponse<CodeintelSymbolHit> {
    if let Err(e) = require_argument("query", query) {
        return CodeintelResponse::unavailable(e);
    }
    let filter = match options.filter() {
        Ok(filter) => filter,
        Err(e) => return CodeintelResponse::unavailable(e),
    };
    let opened = match open_repo_map_checked(repo_path, options.verify_freshness) {
        Ok(opened) => opened,
        Err(e) => return CodeintelResponse::unavailable(e.into_message()),
    };
    let hit_ctx = WorktreeHitContext::load(&opened);
    let engine = StoreQueryEngine::new(&opened.store).with_stacked(opened.stacked.as_ref());
    let req = Request {
        query: query.to_string(),
        token_budget: token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET),
        min_confidence: 0.0,
        max_depth: 10,
    };

    match engine.search_filtered(req, filter.as_ref()) {
        Ok(res) => {
            let mut out = from_engine(res, |hit| {
                let mut source_span = hit.source_span;
                let mut source_unavailable_reason = hit.source_unavailable_reason;
                let mut source_span_omitted_bytes = hit.source_span_omitted_bytes;
                hit_ctx.sanitize_span(
                    &hit.file_path,
                    &mut source_span,
                    &mut source_unavailable_reason,
                    &mut source_span_omitted_bytes,
                );
                CodeintelSymbolHit {
                    symbol_name: hit.symbol_name,
                    file_path: hit.file_path,
                    kind: hit.kind,
                    span_start_line: hit.span.0,
                    span_end_line: hit.span.1,
                    source_span,
                    source_unavailable_reason,
                    source_span_omitted_bytes,
                    score: hit.score,
                }
            });
            let before_len = out.items.len();
            out.items.retain(|h| !hit_ctx.is_tombstoned(&h.file_path));
            let removed = (before_len - out.items.len()) as u32;
            out.total = out.total.saturating_sub(removed);
            out.shown = out.items.len() as u32;
            hit_ctx.annotate(&mut out);
            apply_checked_freshness(
                &mut out.source_freshness,
                opened.freshness_override.as_ref(),
                opened.unrun.as_deref(),
            );
            out
        }
        Err(e) => CodeintelResponse::unavailable(format!("Search failed: {e}")),
    }
}

/// Lists symbols declared in one file from the latest DevMap generation.
///
/// `head_sha` is the commit the caller intends to join against (typically that
/// worktree's `HEAD`). The page reports whether the indexed generation was
/// built at that SHA; a mismatch must not be treated as a verified span join.
///
/// Line ranges are computed from the blob at `generation_head_sha` when the
/// content hash matches, so dirty working-tree bytes never silently rebase
/// stored coordinates onto a different revision.
pub fn symbols_for_file(repo_path: &str, file_path: &str, head_sha: &str) -> CodeintelFileSymbols {
    if let Err(e) = require_argument("file_path", file_path) {
        return CodeintelFileSymbols::unavailable(file_path, head_sha, e);
    }
    if let Err(e) = require_argument("head_sha", head_sha) {
        return CodeintelFileSymbols::unavailable(file_path, head_sha, e);
    }
    if head_sha.chars().any(char::is_whitespace) || head_sha.len() > 128 {
        return CodeintelFileSymbols::unavailable(
            file_path,
            head_sha,
            "head_sha must be whitespace-free and at most 128 characters",
        );
    }
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(e) => return CodeintelFileSymbols::unavailable(file_path, head_sha, e.into_message()),
    };
    let page = match store.latest_symbols_for_file(file_path) {
        Ok(Some(page)) => page,
        Ok(None) => {
            return CodeintelFileSymbols::unavailable(
                file_path,
                head_sha,
                "No generation indexed; the code map has not been built yet",
            );
        }
        Err(e) => {
            return CodeintelFileSymbols::unavailable(
                file_path,
                head_sha,
                format!("Failed to read symbols for file: {e}"),
            );
        }
    };

    if let Some(ref st) = stacked {
        let ov = st.overlay();
        if ov.is_file_tombstoned(Path::new(file_path))
            && !Path::new(repo_path).join(file_path).exists()
        {
            return CodeintelFileSymbols {
                available: true,
                reason: Some("file deleted in stacked worktree delta".to_string()),
                file_path: file_path.to_string(),
                requested_head_sha: head_sha.to_string(),
                generation_id: Some(page.generation),
                generation_head_sha: Some(page.head_sha),
                head_matches: false,
                items: Vec::new(),
                total: 0,
                shown: 0,
                truncated: false,
            };
        }
        if let Some(ext) = ov.added_extractions.get(file_path) {
            let full_path = Path::new(repo_path).join(file_path);
            if let Ok(Some(bytes)) = worktree_overlay::read_bounded_file(
                &full_path,
                worktree_overlay::MAX_OVERLAY_FILE_BYTES,
            ) {
                let hash_ok = ov
                    .modified_files
                    .get(Path::new(file_path))
                    .is_none_or(|expected| devmap_query::blake3_hash(&bytes) == *expected);
                if hash_ok {
                    let text = std::str::from_utf8(&bytes).ok();
                    let non_file: Vec<&devmap_extract::ExtractedSymbol> = ext
                        .symbols
                        .iter()
                        .filter(|s| !matches!(s.kind, devmap_extract::SymbolKind::File))
                        .collect();
                    let total = non_file.len() as u32;
                    let truncated = non_file.len() > MAX_FILE_SYMBOLS;
                    let items: Vec<CodeintelFileSymbol> = non_file
                        .into_iter()
                        .take(MAX_FILE_SYMBOLS)
                        .map(|sym| {
                            let (span_start_line, span_end_line) =
                                text.map(|t| sym.span.line_range(t)).unwrap_or((0, 0));
                            CodeintelFileSymbol {
                                symbol_name: sym.name.clone(),
                                qualified_name: sym.qualified_name.clone(),
                                kind: sym.kind.as_str().to_string(),
                                span_start_line,
                                span_end_line,
                            }
                        })
                        .collect();
                    let shown = items.len() as u32;
                    return CodeintelFileSymbols {
                        available: true,
                        reason: Some(
                            "uncommitted file extracted from stacked delta.sqlite (not in indexed HEAD)"
                                .to_string(),
                        ),
                        file_path: file_path.to_string(),
                        requested_head_sha: head_sha.to_string(),
                        generation_id: Some(page.generation),
                        generation_head_sha: Some(page.head_sha),
                        head_matches: false,
                        items,
                        total,
                        shown,
                        truncated,
                    };
                }
            }
        }
    }

    let head_matches = page.head_sha == head_sha;
    let mut reason = None;
    if !head_matches {
        reason = Some(format!(
            "indexed generation head_sha {} is not the requested {}",
            page.head_sha, head_sha
        ));
    }

    let source = if page.rows.is_empty() {
        Some(String::new())
    } else {
        blob_for_line_spans(repo_path, file_path, &page.head_sha, &page.rows)
    };
    let total = page.rows.len() as u32;
    let truncated = page.rows.len() > MAX_FILE_SYMBOLS;
    let items: Vec<CodeintelFileSymbol> = page
        .rows
        .into_iter()
        .take(MAX_FILE_SYMBOLS)
        .map(|row| {
            let (span_start_line, span_end_line) = match &source {
                Some(text) => {
                    let span = devmap_extract::model::Span {
                        start_byte: row.span_start,
                        end_byte: row.span_end,
                    };
                    span.line_range(text)
                }
                None => (0, 0),
            };
            CodeintelFileSymbol {
                symbol_name: row.name,
                qualified_name: row.qualified_name,
                kind: row.kind,
                span_start_line,
                span_end_line,
            }
        })
        .collect();
    let shown = items.len() as u32;
    if source.is_none() && reason.is_none() {
        reason = Some(format!(
            "could not read blob for {file_path} at {} to convert byte spans to lines",
            page.head_sha
        ));
    }

    CodeintelFileSymbols {
        available: true,
        reason,
        file_path: file_path.to_string(),
        requested_head_sha: head_sha.to_string(),
        generation_id: Some(page.generation),
        generation_head_sha: Some(page.head_sha),
        head_matches,
        items,
        total,
        shown,
        truncated,
    }
}

/// Source bytes for line conversion, verified against the stored content hash.
///
/// Prefers the blob at `generation_head_sha`. Falls back to the working tree
/// when that revision cannot be read but the on-disk bytes still match the
/// indexed hash — the same identity check search uses — so a fixture (or a
/// dirty tree whose file was not rewritten) can still convert spans.
fn blob_for_line_spans(
    repo_path: &str,
    file_path: &str,
    generation_head_sha: &str,
    rows: &[devmap_store::StoredSymbol],
) -> Option<String> {
    let expected = rows.first().map(|row| row.content_hash)?;
    let matching = |commit: Option<&str>| -> Option<String> {
        let blob =
            crate::engine::git_reader::GitReader::get_file_blob_view(repo_path, file_path, commit)
                .ok()?;
        let text = blob.text?;
        if devmap_extract::source_identity(&text) != expected {
            return None;
        }
        Some(text)
    };
    matching(Some(generation_head_sha)).or_else(|| matching(None))
}

/// Computes blast radius / impact for a symbol or file.
pub fn impact(
    repo_path: &str,
    target: &str,
    token_budget: Option<u32>,
) -> CodeintelResponse<CodeintelEdge> {
    impact_at_rung(
        repo_path,
        target,
        token_budget,
        None,
        WalkBounds::default(),
        None,
    )
}

/// Impact narrowed to a named resolution rung.
pub fn impact_at_rung(
    repo_path: &str,
    target: &str,
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    bounds: WalkBounds,
    cancel: Option<Cancel>,
) -> CodeintelResponse<CodeintelEdge> {
    impact_with_access_modes(
        repo_path,
        target,
        token_budget,
        min_rung,
        None,
        bounds,
        cancel,
    )
}

/// [`impact_at_rung`] narrowed by optional `access_modes` (`read`, `write`,
/// `read_write`, `unrecorded`).
pub fn impact_with_access_modes(
    repo_path: &str,
    target: &str,
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    access_modes: Option<&[String]>,
    bounds: WalkBounds,
    cancel: Option<Cancel>,
) -> CodeintelResponse<CodeintelEdge> {
    let parsed_modes = match access_modes {
        Some(raw) => match devmap_query::parse_access_modes(raw) {
            Ok(modes) => Some(modes),
            Err(e) => return CodeintelResponse::unavailable(e),
        },
        None => None,
    };
    at_rung_query(
        AtRungQuery {
            repo_path,
            label: "target",
            query: target,
            token_budget,
            min_rung,
            bounds,
            cancel,
            failure: "Impact computation failed",
        },
        |engine, req, rung| engine.impact_at_rung(req, rung, parsed_modes.as_deref()),
    )
}

/// Finds dependencies for a file.
pub fn dependencies(
    repo_path: &str,
    file_path: &str,
    token_budget: Option<u32>,
) -> CodeintelResponse<CodeintelEdge> {
    dependencies_at_rung(
        repo_path,
        file_path,
        token_budget,
        None,
        WalkBounds::default(),
        None,
    )
}

/// Dependencies narrowed to a named resolution rung.
pub fn dependencies_at_rung(
    repo_path: &str,
    file_path: &str,
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    bounds: WalkBounds,
    cancel: Option<Cancel>,
) -> CodeintelResponse<CodeintelEdge> {
    dependencies_with_access_modes(
        repo_path,
        file_path,
        token_budget,
        min_rung,
        None,
        bounds,
        cancel,
    )
}

/// [`dependencies_at_rung`] narrowed by optional `access_modes` (`read`,
/// `write`, `read_write`, `unrecorded`).
pub fn dependencies_with_access_modes(
    repo_path: &str,
    file_path: &str,
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    access_modes: Option<&[String]>,
    bounds: WalkBounds,
    cancel: Option<Cancel>,
) -> CodeintelResponse<CodeintelEdge> {
    let parsed_modes = match access_modes {
        Some(raw) => match devmap_query::parse_access_modes(raw) {
            Ok(modes) => Some(modes),
            Err(e) => return CodeintelResponse::unavailable(e),
        },
        None => None,
    };
    at_rung_query(
        AtRungQuery {
            repo_path,
            label: "file_path",
            query: file_path,
            token_budget,
            min_rung,
            bounds,
            cancel,
            failure: "Dependencies lookup failed",
        },
        |engine, req, rung| engine.dependencies_at_rung(req, rung, parsed_modes.as_deref()),
    )
}

/// The arguments one rung-narrowed edge query shares: what is asked, of which
/// repository, how it may be cut off, and how a failure is worded.
struct AtRungQuery<'a> {
    repo_path: &'a str,
    /// Argument name quoted when `query` is blank.
    label: &'a str,
    query: &'a str,
    token_budget: Option<u32>,
    min_rung: Option<&'a str>,
    bounds: WalkBounds,
    cancel: Option<Cancel>,
    failure: &'a str,
}

/// Validates, opens the store, and runs one rung-narrowed edge query.
///
/// The single owner of the blank-argument, rung-parse, store-open, cancel and
/// request-shape steps for [`impact_at_rung`] and [`dependencies_at_rung`].
fn at_rung_query<E: std::fmt::Display>(
    q: AtRungQuery<'_>,
    run: impl FnOnce(
        &StoreQueryEngine<'_>,
        Request<String>,
        Option<Rung>,
    ) -> Result<Response<ResolvedEdge>, E>,
) -> CodeintelResponse<CodeintelEdge> {
    if let Err(e) = require_argument(q.label, q.query) {
        return CodeintelResponse::unavailable(e);
    }
    let rung = match parse_min_rung(q.min_rung) {
        Ok(r) => r,
        Err(e) => return CodeintelResponse::unavailable(e),
    };
    let (min_confidence, max_depth) = match q.bounds.resolve() {
        Ok(b) => b,
        Err(e) => return CodeintelResponse::unavailable(e),
    };
    let (store, stacked) = match open_repo_map_with_stacked(q.repo_path) {
        Ok(pair) => pair,
        Err(e) => return CodeintelResponse::unavailable(e.into_message()),
    };
    let mut engine = StoreQueryEngine::new(&store).with_stacked(stacked.as_ref());
    if let Some(cancel) = q.cancel {
        engine = engine.with_cancel(cancel);
    }
    let req = Request {
        query: q.query.to_string(),
        token_budget: q.token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET),
        min_confidence,
        max_depth,
    };

    match run(&engine, req, rung) {
        Ok(res) => from_engine(res, map_edge),
        Err(e) => CodeintelResponse::unavailable(format!("{}: {e}", q.failure)),
    }
}

/// Identifies dead / unreferenced symbols.
pub fn dead_symbols(
    repo_path: &str,
    token_budget: Option<u32>,
) -> CodeintelResponse<CodeintelDeadSymbol> {
    dead_symbols_with_options(repo_path, token_budget, &[], &[], &[], None, None, false)
}

/// [`dead_symbols`] with canonical scope, confidence, and delta filters.
#[allow(clippy::too_many_arguments)]
pub fn dead_symbols_with_options(
    repo_path: &str,
    token_budget: Option<u32>,
    paths: &[String],
    languages: &[String],
    kinds: &[String],
    min_confidence: Option<f32>,
    since: Option<&str>,
    delta: bool,
) -> CodeintelResponse<CodeintelDeadSymbol> {
    let filter = match NameQueryFilter::new(paths, languages, kinds) {
        Ok(filter) => filter,
        Err(e) => return CodeintelResponse::unavailable(e.to_string()),
    };
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(e) => return CodeintelResponse::unavailable(e.into_message()),
    };
    let engine = StoreQueryEngine::new(&store).with_stacked(stacked.as_ref());
    let budget = token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET);
    let opts = devmap_query::DeadQueryOptions {
        filter: filter.as_ref(),
        min_confidence: min_confidence.unwrap_or(0.0),
        since,
        delta,
    };

    match engine.dead_symbols_with_options(budget, &opts) {
        Ok(res) => from_engine(res, |dead| {
            // No `..`, for the reason `from_engine` has none.
            let DeadSymbolReport {
                symbol_name,
                file_path,
                confidence,
                is_exempt,
                exemption_reason,
                evidence,
                test_reachability,
                test_caller_count,
                delta_status: _,
            } = dead;
            CodeintelDeadSymbol {
                symbol_name,
                file_path,
                confidence,
                is_exempt,
                exemption_reason,
                evidence,
                test_reachability,
                test_caller_count,
            }
        }),
        Err(e) => CodeintelResponse::unavailable(format!("Dead symbols analysis failed: {e}")),
    }
}

/// Outgoing trace from `from` (when `devmap_trace` omits optional `to`),
/// narrowed to a named resolution rung.
pub fn trace_from_at_rung(
    repo_path: &str,
    from: &str,
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    bounds: WalkBounds,
    cancel: Option<Cancel>,
) -> CodeintelResponse<CodeintelEdge> {
    at_rung_query(
        AtRungQuery {
            repo_path,
            label: "from",
            query: from,
            token_budget,
            min_rung,
            bounds,
            cancel,
            failure: "Trace computation failed",
        },
        |engine, req, rung| engine.trace_at_rung(req, rung),
    )
}

/// Traces path between two symbols.
pub fn trace_between(
    repo_path: &str,
    from: &str,
    to: &str,
    token_budget: Option<u32>,
) -> CodeintelResponse<CodeintelEdge> {
    trace_between_at_rung(
        repo_path,
        from,
        to,
        token_budget,
        None,
        WalkBounds::default(),
        None,
    )
}

/// Trace narrowed to a named resolution rung.
///
/// The answer is a whole path made only of links at or above `min_rung`, or no
/// path. It is never a wider path with its weak links taken out.
pub fn trace_between_at_rung(
    repo_path: &str,
    from: &str,
    to: &str,
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    bounds: WalkBounds,
    cancel: Option<Cancel>,
) -> CodeintelResponse<CodeintelEdge> {
    if let Err(e) = require_argument("from", from).and_then(|()| require_argument("to", to)) {
        return CodeintelResponse::unavailable(e);
    }
    let rung = match parse_min_rung(min_rung) {
        Ok(r) => r,
        Err(e) => return CodeintelResponse::unavailable(e),
    };
    let (min_confidence, max_depth) = match bounds.resolve() {
        Ok(b) => b,
        Err(e) => return CodeintelResponse::unavailable(e),
    };
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(e) => return CodeintelResponse::unavailable(e.into_message()),
    };
    let mut engine = StoreQueryEngine::new(&store).with_stacked(stacked.as_ref());
    if let Some(cancel) = cancel {
        engine = engine.with_cancel(cancel);
    }
    let req = Request {
        query: (from.to_string(), to.to_string()),
        token_budget: token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET),
        min_confidence,
        max_depth,
    };

    let answer = match rung {
        Some(rung) => trace_whole_path_at_rung(&engine, req, rung),
        None => engine.trace_between(req).map_err(|e| e.to_string()),
    };
    match answer {
        Ok(res) => from_engine(res, map_edge),
        Err(e) => CodeintelResponse::unavailable(format!("Trace between failed: {e}")),
    }
}

/// Finds a path whose every link is at or above `rung`.
///
/// The search over all links runs first, because it tells "nothing connects
/// these" from "only weaker links connect them". The links are searched again at
/// the rung's floor only when that first answer does not settle the question.
fn trace_whole_path_at_rung(
    engine: &StoreQueryEngine<'_>,
    req: Request<(String, String)>,
    rung: Rung,
) -> Result<Response<ResolvedEdge>, String> {
    let narrowed = Request {
        query: req.query.clone(),
        token_budget: req.token_budget,
        // The engine compares confidences in thousandths, as the rungs do, so a
        // floor of 700 survives the trip through `f32`.
        min_confidence: req.min_confidence.max(rung.floor_millis() as f32 / 1000.0),
        max_depth: req.max_depth,
    };
    let same_links = narrowed.min_confidence <= req.min_confidence;
    let mut any = engine.trace_between(req).map_err(|e| e.to_string())?;
    let weaker_path = match any.resolution {
        // The rung leaves out nothing `min_confidence` had not already.
        _ if same_links => {
            if !any.items.is_empty() {
                any.rungs = Some(devmap_query::rung::histogram(&any.items, Some(rung)));
            }
            return Ok(any);
        }
        ResolutionAvailability::Available => {
            let counts = devmap_query::rung::histogram(&any.items, Some(rung));
            // A path over budget comes back without its links, so whether they
            // pass is not known yet.
            if !any.truncated && counts.filtered_out == 0 {
                any.rungs = Some(counts);
                return Ok(any);
            }
            Some(any.total)
        }
        // A walk that hit a limit may finish over fewer links. Any other refusal
        // holds at every rung.
        ResolutionAvailability::Unavailable { .. } => {
            let hit_a_limit = any
                .recovery
                .as_ref()
                .is_some_and(|hint| hint.kind == devmap_query::model::RecoveryKind::PathExhausted);
            if !hit_a_limit {
                return Ok(any);
            }
            None
        }
    };

    let mut res = engine.trace_between(narrowed).map_err(|e| e.to_string())?;
    match &mut res.resolution {
        ResolutionAvailability::Available => {
            if !res.truncated {
                res.rungs = Some(devmap_query::rung::histogram(&res.items, Some(rung)));
            }
        }
        ResolutionAvailability::Unavailable { reason } => {
            reason.push_str(&format!(
                "; only links at min_rung {} or stronger were followed",
                rung.label()
            ));
            reason.push_str(&match weaker_path {
                Some(links) => format!(
                    "; a path of {links} link(s) exists through weaker ones: ask without \
                     min_rung to see it"
                ),
                None => "; whether weaker ones connect the two is unknown, because the search \
                         that included them stopped at its limit"
                    .to_string(),
            });
            // A walk with no strong link to follow visits nothing, so it has no
            // unread calls to report. The wider walk saw them.
            if res.walk_incomplete.is_none() {
                res.walk_incomplete = any.walk_incomplete;
            }
        }
    }
    Ok(res)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelNeighbors {
    pub target: String,
    pub callers: CodeintelResponse<CodeintelEdge>,
    pub callees: CodeintelResponse<CodeintelEdge>,
}

/// Deepest walk the MCP surface advertises for `depth`.
pub const MAX_WALK_DEPTH: usize = 64;

/// Walk depth used when the caller names none (the engine's long-standing cap).
const DEFAULT_WALK_DEPTH: usize = 10;

/// Walk depth the MCP `devmap_*` tools use when the caller names none: what
/// their schema advertises and what the standalone `devmap mcp` server and the
/// CLI walk. The app commands keep [`DEFAULT_WALK_DEPTH`]; the MCP surface
/// resolves its own default before it builds a [`WalkBounds`].
pub const MCP_DEFAULT_WALK_DEPTH: usize = 3;

/// How far and how confidently a graph walk may reach.
///
/// `None` keeps the long-standing defaults (depth 10, confidence 0.0), which is
/// what the app commands pass. A value outside its range (`min_confidence` in
/// `[0, 1]`, `max_depth` in `1..=`[`MAX_WALK_DEPTH`]) is refused rather than
/// clamped, so a caller never reads a wider answer as the narrow one it asked
/// for. The one owner of that range check for every query that walks edges.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WalkBounds {
    pub max_depth: Option<usize>,
    pub min_confidence: Option<f32>,
}

impl WalkBounds {
    /// The `(min_confidence, max_depth)` the engine takes, or why they are invalid.
    fn resolve(self) -> Result<(f32, usize), String> {
        let min_confidence = self.min_confidence.unwrap_or(0.0);
        if !(0.0..=1.0).contains(&min_confidence) {
            return Err(format!(
                "min_confidence must be within [0, 1], got {min_confidence}"
            ));
        }
        let max_depth = self.max_depth.unwrap_or(DEFAULT_WALK_DEPTH);
        if !(1..=MAX_WALK_DEPTH).contains(&max_depth) {
            return Err(format!(
                "depth must be within 1..={MAX_WALK_DEPTH}, got {max_depth}"
            ));
        }
        Ok((min_confidence, max_depth))
    }
}

/// Callers and callees for one or more targets (chunked at [`MAX_NEIGHBOR_TARGETS`]).
///
/// `bounds` limits the walk; see [`WalkBounds`].
pub fn neighbors(
    repo_path: &str,
    targets: &[String],
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    bounds: WalkBounds,
) -> Result<Vec<CodeintelNeighbors>, CommandError> {
    neighbors_with_access_modes(repo_path, targets, token_budget, min_rung, None, bounds)
}

/// [`neighbors`] narrowed by optional `access_modes` (`read`, `write`,
/// `read_write`, `unrecorded`).
pub fn neighbors_with_access_modes(
    repo_path: &str,
    targets: &[String],
    token_budget: Option<u32>,
    min_rung: Option<&str>,
    access_modes: Option<&[String]>,
    bounds: WalkBounds,
) -> Result<Vec<CodeintelNeighbors>, CommandError> {
    if targets.is_empty() {
        return Err("neighbors requires at least one target".into());
    }
    let (min_confidence, max_depth) = bounds.resolve()?;
    let rung = parse_min_rung(min_rung)?;
    let parsed_modes = match access_modes {
        Some(raw) => Some(devmap_query::parse_access_modes(raw).map_err(CommandError::from)?),
        None => None,
    };
    let (store, stacked) = open_repo_map_with_stacked(repo_path)?;
    let engine = StoreQueryEngine::new(&store).with_stacked(stacked.as_ref());
    let budget = token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET);
    let mut out = Vec::new();
    for chunk in targets.chunks(MAX_NEIGHBOR_TARGETS) {
        let report = engine
            .neighbors_at_rung(
                chunk,
                budget,
                min_confidence,
                max_depth,
                rung,
                parsed_modes.as_deref(),
            )
            .map_err(|e| format!("neighbors failed: {e}"))?;
        for entry in report {
            out.push(CodeintelNeighbors {
                target: entry.target,
                callers: from_engine(entry.callers, map_edge),
                callees: from_engine(entry.callees, map_edge),
            });
        }
    }
    Ok(out)
}

/// Wraps [`neighbors`] in the answer envelope every other query carries.
///
/// The bare `Vec` is what the app command and the frontend consume, but it
/// serialises to a JSON array: it cannot satisfy an object `outputSchema` and
/// has nowhere to say "truncated", "walk stopped at depth" or "freshness not
/// checked". Each target's own callers/callees keep their envelopes; this one
/// summarises them — `truncated` and `walk_incomplete` are raised when any
/// facet raised them, `source_freshness` is the weakest of them, and
/// `available` is false (with the first reason) when any facet could not
/// answer, so a refusal never renders as "no callers". A failed walk becomes
/// an unavailable envelope, as it does for every sibling query.
pub fn neighbors_envelope(
    result: Result<Vec<CodeintelNeighbors>, CommandError>,
) -> CodeintelResponse<CodeintelNeighbors> {
    let items = match result {
        Ok(items) => items,
        Err(reason) => return CodeintelResponse::unavailable(reason.into_message()),
    };
    let reason = items
        .iter()
        .flat_map(|entry| [&entry.callers, &entry.callees])
        .find(|facet| !facet.available)
        .map(|facet| {
            facet
                .reason
                .clone()
                .unwrap_or_else(|| "a facet of this answer was unavailable".to_string())
        });
    let truncated = items
        .iter()
        .any(|entry| entry.callers.truncated || entry.callees.truncated);
    let walk_incomplete = fold_qualification_reason(
        items.iter().flat_map(|entry| {
            [&entry.callers, &entry.callees]
                .into_iter()
                .filter_map(|facet| facet.walk_incomplete.clone())
        }),
        QUALIFICATION_MAX_CHARS,
    );
    let source_freshness = items
        .iter()
        .flat_map(|entry| [&entry.callers, &entry.callees])
        .map(|facet| facet.source_freshness.clone())
        .reduce(merge_source_freshness)
        .unwrap_or_else(CodeintelResponse::<CodeintelNeighbors>::unverified_freshness);
    let count = items.len() as u32;
    let mut out = CodeintelResponse::ok(items, count, count, truncated);
    out.available = reason.is_none();
    out.reason = reason;
    out.walk_incomplete = walk_incomplete;
    out.source_freshness = source_freshness;
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelBlastLayer {
    pub depth: usize,
    pub nodes: Vec<String>,
    pub node_count: u32,
    pub nodes_omitted: u32,
    pub lowest_confidence: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelBlastRadius {
    pub seeds: Vec<String>,
    pub unmatched_targets: Vec<String>,
    pub layers: CodeintelResponse<CodeintelBlastLayer>,
    pub total_impacted: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelLayeredImpact {
    pub available: bool,
    pub reason: Option<String>,
    pub edges: CodeintelResponse<CodeintelEdge>,
    pub blast_radius: CodeintelBlastRadius,
}

fn map_blast_radius(radius: devmap_query::BlastRadius) -> CodeintelBlastRadius {
    CodeintelBlastRadius {
        seeds: radius.seeds,
        unmatched_targets: radius.unmatched_targets,
        layers: from_engine(radius.layers, |layer| CodeintelBlastLayer {
            depth: layer.depth,
            nodes: layer.nodes,
            node_count: layer.node_count,
            nodes_omitted: layer.nodes_omitted,
            lowest_confidence: layer.lowest_confidence,
        }),
        total_impacted: radius.total_impacted,
    }
}

/// Layered impact for one target. Do not combine with `min_rung` — the kernel
/// refuses that pairing; the UI must not offer both.
pub fn impact_layered(
    repo_path: &str,
    target: &str,
    token_budget: Option<u32>,
) -> CodeintelLayeredImpact {
    impact_layered_with_cancel(repo_path, target, token_budget, None)
}

/// Layered impact with an optional cooperative cancel token.
pub fn impact_layered_with_cancel(
    repo_path: &str,
    target: &str,
    token_budget: Option<u32>,
    cancel: Option<Cancel>,
) -> CodeintelLayeredImpact {
    if let Err(e) = require_argument("target", target) {
        return CodeintelLayeredImpact {
            available: false,
            reason: Some(e),
            edges: CodeintelResponse::unavailable("target must not be blank"),
            blast_radius: CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: Vec::new(),
                layers: CodeintelResponse::unavailable("no target"),
                total_impacted: 0,
            },
        };
    }
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(e) => {
            return CodeintelLayeredImpact {
                available: false,
                reason: Some(e.message().to_string()),
                edges: CodeintelResponse::unavailable(e.message().to_string()),
                blast_radius: CodeintelBlastRadius {
                    seeds: Vec::new(),
                    unmatched_targets: vec![target.to_string()],
                    layers: CodeintelResponse::unavailable(e.into_message()),
                    total_impacted: 0,
                },
            }
        }
    };
    let mut engine = StoreQueryEngine::new(&store).with_stacked(stacked.as_ref());
    if let Some(cancel) = cancel {
        engine = engine.with_cancel(cancel);
    }
    let req = Request {
        query: target.to_string(),
        token_budget: token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET),
        min_confidence: 0.0,
        max_depth: 10,
    };
    match engine.impact_layered(req) {
        Ok(layered) => {
            let edges = from_engine(layered.edges, map_edge);
            let available = edges.available;
            let reason = edges.reason.clone();
            CodeintelLayeredImpact {
                available,
                reason,
                blast_radius: map_blast_radius(layered.blast_radius),
                edges,
            }
        }
        Err(e) => CodeintelLayeredImpact {
            available: false,
            reason: Some(format!("layered impact failed: {e}")),
            edges: CodeintelResponse::unavailable(format!("layered impact failed: {e}")),
            blast_radius: CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: vec![target.to_string()],
                layers: CodeintelResponse::unavailable(format!("layered impact failed: {e}")),
                total_impacted: 0,
            },
        },
    }
}

/// Compose layered impact over a changed-file set. Each seed is one
/// `impact_layered` call, capped at [`MAX_NEIGHBOR_TARGETS`]. Omitted seeds
/// are unavailable with a distinct fan-out reason — not cancelled, not unmatched.
/// Cancellation is checked between walked targets so a dismissed pane cannot
/// finish the whole set.
pub fn impact_layered_many(
    repo_path: &str,
    targets: &[String],
    token_budget: Option<u32>,
) -> Vec<CodeintelLayeredImpact> {
    impact_layered_many_with_cancel(repo_path, targets, token_budget, None)
}

/// Layered-many with a shared cancel token (checked between walked targets).
pub fn impact_layered_many_with_cancel(
    repo_path: &str,
    targets: &[String],
    token_budget: Option<u32>,
    cancel: Option<Cancel>,
) -> Vec<CodeintelLayeredImpact> {
    targets
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if i >= MAX_NEIGHBOR_TARGETS {
                return omitted_layered_impact(t);
            }
            if let Some(cancel) = cancel.as_ref() {
                if cancel.is_cancelled() {
                    return cancelled_layered_impact(t);
                }
            }
            impact_layered_with_cancel(repo_path, t, token_budget, cancel.clone())
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelAffectedTest {
    pub path: String,
    pub depth: usize,
    pub symbols: Vec<String>,
    pub reached_symbols: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelAffectedTests {
    pub available: bool,
    pub reason: Option<String>,
    pub targets: Vec<String>,
    pub tests: CodeintelResponse<CodeintelAffectedTest>,
    pub blast_radius: CodeintelBlastRadius,
    /// True when the map was stale, an answer incomplete or truncated, or a seed unmatched —
    /// callers must fall back to the full suite and say why.
    pub fail_closed: bool,
    pub fail_closed_reason: Option<String>,
}

/// Affected test **files** for a set of seeds. Chunks at [`MAX_NEIGHBOR_TARGETS`].
pub fn affected_tests(
    repo_path: &str,
    targets: &[String],
    token_budget: Option<u32>,
    bounds: WalkBounds,
) -> CodeintelAffectedTests {
    affected_tests_checked(repo_path, targets, token_budget, bounds, None, None)
}

/// [`affected_tests`] with optional deterministic `BlastBandCursor` pagination.
pub fn affected_tests_with_cursor(
    repo_path: &str,
    targets: &[String],
    token_budget: Option<u32>,
    bounds: WalkBounds,
    cursor: Option<&devmap_query::BlastBandCursor>,
) -> CodeintelAffectedTests {
    affected_tests_checked(repo_path, targets, token_budget, bounds, None, cursor)
}

/// [`affected_tests`] for a change that will be applied on top of `base`.
///
/// The map describes the checkout it was built from. Anything called, added or
/// removed on `base` and not in that checkout is missing from the answer, so the
/// answer counts only while the map's content is the content of `base`;
/// otherwise it fails closed with the reason.
pub(crate) fn affected_tests_on_base(
    repo_path: &str,
    targets: &[String],
    bounds: WalkBounds,
    base: &str,
) -> CodeintelAffectedTests {
    affected_tests_checked(repo_path, targets, None, bounds, Some(base), None)
}

/// Why the map in `store`, already found equal to the checkout at `repo`, does
/// not describe commit `base`; `None` when it does.
///
/// Content decides, not the commit id the map carries: a map built from edited
/// files carries the id of a commit it does not match.
fn map_differs_from_commit(repo: &Path, store: &Store, base: &str, role: &str) -> Option<String> {
    let listed = |args: &[&str]| -> Result<Vec<String>, String> {
        let out = crate::engine::git_cli::git_captured(repo, args)
            .and_then(|out| out.require_complete("git"))
            .map_err(CommandError::into_message)?;
        if !out.success {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(out
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .map(|entry| String::from_utf8_lossy(entry).into_owned())
            .collect())
    };
    let differing = || -> Result<Vec<String>, String> {
        let mut paths = listed(&[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--ignore-submodules=dirty",
            base,
            "--",
        ])?;
        // Files git was told not to compare: a sparse checkout leaves them out,
        // and an "assume unchanged" file can hold anything.
        paths.extend(
            listed(&["ls-files", "-v", "-z"])?
                .iter()
                .filter(|entry| entry.starts_with(|tag: char| tag == 'S' || tag.is_lowercase()))
                .filter_map(|entry| entry.get(2..).map(str::to_string)),
        );
        // An untracked file matters only if the map took it in.
        let indexed: std::collections::BTreeSet<String> = store
            .latest_indexed_file_paths()
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        paths.extend(
            listed(&["ls-files", "--others", "--exclude-standard", "-z"])?
                .into_iter()
                .filter(|path| {
                    if path.ends_with('/') {
                        indexed
                            .range(path.clone()..)
                            .next()
                            .is_some_and(|known| known.starts_with(path.as_str()))
                    } else {
                        indexed.contains(path)
                    }
                }),
        );
        Ok(paths)
    };
    let short = base.get(..10).unwrap_or(base);
    match differing() {
        Ok(paths) => paths.first().map(|first| {
            let more = match paths.len() - 1 {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            format!(
                "the code map is of a checkout that differs from {short}, {role}, in {first}{more}"
            )
        }),
        Err(error) => Some(format!(
            "could not compare the code map with {short}, {role}: {error}"
        )),
    }
}

fn affected_tests_checked(
    repo_path: &str,
    targets: &[String],
    token_budget: Option<u32>,
    bounds: WalkBounds,
    base: Option<&str>,
    cursor: Option<&devmap_query::BlastBandCursor>,
) -> CodeintelAffectedTests {
    if targets.is_empty() {
        return CodeintelAffectedTests {
            available: false,
            reason: Some("affected_tests requires at least one target".into()),
            targets: Vec::new(),
            tests: CodeintelResponse::unavailable("no targets"),
            blast_radius: CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: Vec::new(),
                layers: CodeintelResponse::unavailable("no targets"),
                total_impacted: 0,
            },
            fail_closed: true,
            fail_closed_reason: Some("no seeds provided".into()),
        };
    }
    let (min_confidence, max_depth) = match bounds.resolve() {
        Ok(b) => b,
        Err(e) => return affected_tests_unavailable(targets, e),
    };
    let repo = match resolve_repo(repo_path) {
        Ok(r) => r,
        Err(e) => {
            return CodeintelAffectedTests {
                available: false,
                reason: Some(e.message().to_string()),
                targets: targets.to_vec(),
                tests: CodeintelResponse::unavailable(e.message().to_string()),
                blast_radius: CodeintelBlastRadius {
                    seeds: Vec::new(),
                    unmatched_targets: targets.to_vec(),
                    layers: CodeintelResponse::unavailable(e.message().to_string()),
                    total_impacted: 0,
                },
                fail_closed: true,
                fail_closed_reason: Some(e.into_message()),
            }
        }
    };
    let opened = match open_indexed_store_any(&repo) {
        Ok(s) => s,
        Err(e) => {
            return CodeintelAffectedTests {
                available: false,
                reason: Some(e.clone()),
                targets: targets.to_vec(),
                tests: CodeintelResponse::unavailable(e.clone()),
                blast_radius: CodeintelBlastRadius {
                    seeds: Vec::new(),
                    unmatched_targets: targets.to_vec(),
                    layers: CodeintelResponse::unavailable(e.clone()),
                    total_impacted: 0,
                },
                fail_closed: true,
                fail_closed_reason: Some(e),
            }
        }
    };
    // A map with pending paths or unindexed worktree edits is not a complete
    // picture of this checkout. Querying it and treating the answer as "these
    // are the tests to run" is the exact failure mode fail_closed prevents.
    let budget = token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET);
    // The generation shown to describe `base`, when one was asked for.
    let mut base_generation = None;
    let freshness_failure = match &opened {
        OpenedRepoStore::Local(store) => {
            let db_str = map_path(&repo).to_string_lossy().into_owned();
            match store.status(&db_str) {
                Ok(summary) => {
                    base_generation = summary.latest_generation;
                    summary
                        .freshness_reason()
                        .map(|reason| format!("code map is stale or degraded: {reason}"))
                        .or_else(|| {
                            let base = base?;
                            if !summary.is_fresh() {
                                return Some(
                                    "code map is stale or degraded: it could not be verified against the checkout"
                                        .to_string(),
                                );
                            }
                            map_differs_from_commit(&repo, store, base, LANDING_BASE)
                        })
                        .map(|reason| (true, reason))
                }
                Err(error) => Some((false, format!("code map freshness check failed: {error}"))),
            }
        }
        // One map shared by several lanes plus this lane's own edits: it
        // describes no single commit.
        OpenedRepoStore::Stacked { .. } if base.is_some() => Some((
            true,
            "the code map is shared between worktrees and describes no single commit".to_string(),
        )),
        OpenedRepoStore::Stacked {
            store,
            meta,
            stacked,
        } => match store.status(&meta.base_db_path) {
            Ok(summary) => {
                let (wt_fresh, combined_reason) = evaluate_zero_copy_status(
                    &repo,
                    &meta.anchor_repo_root,
                    store,
                    &summary,
                    Some(stacked.as_ref()),
                );
                if wt_fresh == Some(false)
                    && summary.pending_count == 0
                    && summary.analyzer_freshness == Some(true)
                {
                    let mut candidate = affected_tests_from_store_with_cursor(
                        store,
                        Some(stacked.as_ref()),
                        targets,
                        budget,
                        min_confidence,
                        max_depth,
                        cursor,
                    );
                    let sf = SourceFreshness {
                        fresh: wt_fresh,
                        generation_id: summary.latest_generation,
                        reason: combined_reason.clone(),
                        verified_age_ms: None,
                    };
                    candidate.tests.source_freshness = sf.clone();
                    candidate.blast_radius.layers.source_freshness = sf;
                    if (stacked.has_delta_changes()
                        && worktree_overlay::is_stacked_delta_fully_synced(&repo, store, stacked))
                        || worktree_overlay::verify_zero_copy_affected_tests_disjoint_from_deltas(
                            &repo,
                            &meta.anchor_repo_root,
                            store,
                            &summary,
                            targets,
                            &candidate,
                        )
                    {
                        return candidate;
                    }
                }
                if let Some(reason) = combined_reason {
                    Some((true, format!("code map is stale or degraded: {reason}")))
                } else if wt_fresh != Some(true) || summary.analyzer_freshness != Some(true) {
                    Some((
                        true,
                        "code map is stale or degraded: worktree source freshness could not be verified"
                            .to_string(),
                    ))
                } else {
                    None
                }
            }
            Err(error) => Some((false, format!("code map freshness check failed: {error}"))),
        },
    };
    if let Some((available, reason)) = freshness_failure {
        return CodeintelAffectedTests {
            available,
            reason: Some(reason.clone()),
            targets: targets.to_vec(),
            tests: CodeintelResponse::unavailable(reason.clone()),
            blast_radius: CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: targets.to_vec(),
                layers: CodeintelResponse::unavailable(reason.clone()),
                total_impacted: 0,
            },
            fail_closed: true,
            fail_closed_reason: Some(reason),
        };
    }
    let answer = affected_tests_from_store_with_cursor(
        opened.store(),
        opened.stacked(),
        targets,
        budget,
        min_confidence,
        max_depth,
        cursor,
    );
    // The checkout or the map may have moved while the answer was read.
    if let Some(base) = base {
        let moved = match opened.store().latest_generation_id() {
            Ok(now) if now == base_generation => {
                map_differs_from_commit(&repo, opened.store(), base, LANDING_BASE)
            }
            Ok(_) => Some("the code map was rebuilt while it was being read".to_string()),
            Err(error) => Some(format!("code map freshness check failed: {error}")),
        };
        if let Some(reason) = moved {
            return affected_tests_unavailable(targets, reason);
        }
    }
    answer
}

/// A refused affected-tests query: nothing was selected, so the caller must
/// fall back to the full suite and is told why.
fn affected_tests_unavailable(targets: &[String], reason: String) -> CodeintelAffectedTests {
    CodeintelAffectedTests {
        available: false,
        reason: Some(reason.clone()),
        targets: targets.to_vec(),
        tests: CodeintelResponse::unavailable(reason.clone()),
        blast_radius: CodeintelBlastRadius {
            seeds: Vec::new(),
            unmatched_targets: targets.to_vec(),
            layers: CodeintelResponse::unavailable(reason.clone()),
            total_impacted: 0,
        },
        fail_closed: true,
        fail_closed_reason: Some(reason),
    }
}

/// How `base` is named in a refusal of [`affected_tests_on_base`].
const LANDING_BASE: &str = "the commit being landed on";

/// What a map cannot say about a change that ends at one commit.
pub(crate) struct MapGaps {
    /// The changed files the map does not hold.
    ///
    /// `unmatched_targets` cannot answer this. A file nothing uses is unmatched
    /// although the map knows it, and an unknown `lib.rs` is matched when the map
    /// holds `src/lib.rs`.
    pub(crate) missing: std::collections::HashSet<String>,
    /// How the files the map was built from differ from the commit's.
    pub(crate) differs: Option<String>,
}

/// Compares the latest map with `commit`, which `role` names in the answer, and
/// with the files a change to it touches.
pub(crate) fn map_gaps(
    repo_path: &str,
    paths: &[String],
    commit: &str,
    role: &str,
) -> Result<MapGaps, String> {
    let repo = resolve_repo(repo_path).map_err(CommandError::into_message)?;
    let (store, stacked) = open_indexed_store_any(&repo)?.into_store_and_stacked();
    let mut missing = std::collections::HashSet::new();
    match &stacked {
        Some(stacked) => {
            for path in paths {
                if stacked
                    .latest_file(path)
                    .map_err(|e| e.to_string())?
                    .is_none()
                {
                    missing.insert(path.clone());
                }
            }
        }
        None => {
            let held: std::collections::HashSet<String> = store
                .latest_indexed_file_paths()
                .map_err(|e| e.to_string())?
                .into_iter()
                .collect();
            missing.extend(paths.iter().filter(|path| !held.contains(*path)).cloned());
        }
    }
    Ok(MapGaps {
        missing,
        differs: map_differs_from_commit(&repo, &store, commit, role),
    })
}

#[cfg(test)]
fn affected_tests_from_store(
    store: &Store,
    stacked: Option<&devmap_query::StackedStore>,
    targets: &[String],
    budget: u32,
    min_confidence: f32,
    depth: usize,
) -> CodeintelAffectedTests {
    affected_tests_from_store_with_cursor(
        store,
        stacked,
        targets,
        budget,
        min_confidence,
        depth,
        None,
    )
}

fn affected_tests_from_store_with_cursor(
    store: &Store,
    stacked: Option<&devmap_query::StackedStore>,
    targets: &[String],
    budget: u32,
    min_confidence: f32,
    depth: usize,
    cursor: Option<&devmap_query::BlastBandCursor>,
) -> CodeintelAffectedTests {
    let engine = StoreQueryEngine::new(store).with_stacked(stacked);
    let mut tests = None;
    let mut layers = None;
    let mut unmatched = Vec::new();
    let mut seeds = Vec::new();
    let mut total_impacted = 0u32;
    let chunks = targets.chunks(MAX_NEIGHBOR_TARGETS);
    let chunk_count = u32::try_from(chunks.len()).unwrap_or(u32::MAX).max(1);
    for (index, chunk) in chunks.enumerate() {
        // One caller budget across all batches, including the remainder.
        let chunk_budget =
            budget / chunk_count + u32::from(index < (budget % chunk_count) as usize);
        match engine.affected_tests_with_cursor(chunk, chunk_budget, min_confidence, depth, cursor)
        {
            Ok(report) => {
                unmatched.extend(report.blast_radius.unmatched_targets);
                seeds.extend(report.blast_radius.seeds);
                total_impacted = total_impacted.saturating_add(report.blast_radius.total_impacted);
                append_affected_response(
                    &mut tests,
                    from_engine(report.tests, |t| CodeintelAffectedTest {
                        path: t.path,
                        depth: t.depth,
                        symbols: t.symbols,
                        reached_symbols: t.reached_symbols,
                    }),
                );
                append_affected_response(
                    &mut layers,
                    from_engine(report.blast_radius.layers, |layer| CodeintelBlastLayer {
                        depth: layer.depth,
                        nodes: layer.nodes,
                        node_count: layer.node_count,
                        nodes_omitted: layer.nodes_omitted,
                        lowest_confidence: layer.lowest_confidence,
                    }),
                );
            }
            Err(e) => {
                return CodeintelAffectedTests {
                    available: false,
                    reason: Some(format!("affected_tests failed: {e}")),
                    targets: targets.to_vec(),
                    tests: CodeintelResponse::unavailable(format!("affected_tests failed: {e}")),
                    blast_radius: CodeintelBlastRadius {
                        seeds: Vec::new(),
                        unmatched_targets: targets.to_vec(),
                        layers: CodeintelResponse::unavailable(format!(
                            "affected_tests failed: {e}"
                        )),
                        total_impacted: 0,
                    },
                    fail_closed: true,
                    fail_closed_reason: Some(format!("affected_tests failed: {e}")),
                };
            }
        }
    }
    let mut tests = tests.unwrap_or_else(|| CodeintelResponse::unavailable("no target batches"));
    let mut layers = layers.unwrap_or_else(|| CodeintelResponse::unavailable("no target batches"));
    if chunk_count > 1 {
        // Batches can overlap and observe different generations. Do not claim
        // a unique, coherent union from their independently bounded answers.
        let scope = format!("combined {chunk_count} independently queried target batches; totals count occurrences across batches and may repeat symbols or files");
        append_affected_reason(&mut tests.walk_incomplete, Some(scope.clone()));
        append_affected_reason(&mut layers.walk_incomplete, Some(scope));
    }
    let available = tests.available && layers.available;
    let mut reason = tests.reason.clone();
    append_affected_reason(&mut reason, layers.reason.clone());
    let mut fail_closed_reason = reason.clone();
    append_affected_reason(&mut fail_closed_reason, tests.walk_incomplete.clone());
    append_affected_reason(&mut fail_closed_reason, layers.walk_incomplete.clone());
    if tests.truncated || layers.truncated {
        append_affected_reason(
            &mut fail_closed_reason,
            Some("query budget omitted affected tests or blast-radius layers".into()),
        );
    }
    if !unmatched.is_empty() {
        append_affected_reason(
            &mut fail_closed_reason,
            Some(format!(
                "{} seed(s) matched nothing in the map",
                unmatched.len()
            )),
        );
    }
    if !available && fail_closed_reason.is_none() {
        fail_closed_reason = Some("query unavailable".into());
    }
    CodeintelAffectedTests {
        available,
        reason,
        targets: targets.to_vec(),
        tests,
        blast_radius: CodeintelBlastRadius {
            seeds,
            unmatched_targets: unmatched,
            layers,
            total_impacted,
        },
        fail_closed: fail_closed_reason.is_some(),
        fail_closed_reason,
    }
}

const QUALIFICATION_MAX_CHARS: usize = 720;
const QUERY_CANCELLED_REASON: &str = "query cancelled";
/// Keep in sync with `MAX_PREVIEW_FILES` and TS `CODEINTEL_FANOUT_CAP`.
const FANOUT_OMITTED_REASON: &str = "layered-impact fan-out capped; this seed was not walked";

fn cancelled_layered_impact(target: &str) -> CodeintelLayeredImpact {
    CodeintelLayeredImpact {
        available: false,
        reason: Some(QUERY_CANCELLED_REASON.into()),
        edges: CodeintelResponse::unavailable(QUERY_CANCELLED_REASON),
        blast_radius: CodeintelBlastRadius {
            seeds: vec![target.to_string()],
            unmatched_targets: Vec::new(),
            layers: CodeintelResponse::unavailable(QUERY_CANCELLED_REASON),
            total_impacted: 0,
        },
    }
}

fn omitted_layered_impact(target: &str) -> CodeintelLayeredImpact {
    CodeintelLayeredImpact {
        available: false,
        reason: Some(FANOUT_OMITTED_REASON.into()),
        edges: CodeintelResponse::unavailable(FANOUT_OMITTED_REASON),
        blast_radius: CodeintelBlastRadius {
            seeds: vec![target.to_string()],
            unmatched_targets: Vec::new(),
            layers: CodeintelResponse::unavailable(FANOUT_OMITTED_REASON),
            total_impacted: 0,
        },
    }
}

pub(crate) fn append_affected_reason(target: &mut Option<String>, incoming: Option<String>) {
    *target = fold_qualification_reason(
        [target.take(), incoming].into_iter().flatten(),
        QUALIFICATION_MAX_CHARS,
    );
}

/// Fold walk_incomplete-style qualifications the way the UI composer does:
/// split on kernel joiners, fingerprint by stripping digits, merge numeric
/// slots into a range. Exact-string concat repeats the corpus disclaimer once
/// per seed whose unrecorded-edge count differs. Already-folded text (en-dash
/// ranges, "(N seeds)") is normalized so incremental appends keep merging.
fn fold_qualification_reason(
    parts: impl IntoIterator<Item = String>,
    max_chars: usize,
) -> Option<String> {
    let mut clauses = Vec::new();
    for part in parts {
        for chunk in part.split('·') {
            for clause in chunk.split("; ") {
                let item = clause.trim();
                if !item.is_empty() && item.chars().any(|c| c.is_alphanumeric()) {
                    clauses.push(item.to_string());
                }
            }
        }
    }
    if clauses.is_empty() {
        return None;
    }

    #[derive(Clone)]
    struct Slot {
        min: i64,
        max: i64,
    }
    struct Group {
        first: String,
        count: usize,
        template: String,
        slots: Vec<Slot>,
        mergeable: bool,
        identical: bool,
    }

    fn strip_suffix(clause: &str) -> &str {
        let trimmed = clause.trim();
        if let Some(at) = trimmed.rfind(" (") {
            let rest = &trimmed[at + 2..];
            if rest.ends_with(" seeds)") || rest.ends_with(" similar)") {
                return trimmed[..at].trim_end();
            }
        }
        trimmed
    }

    fn seed_weight(clause: &str) -> usize {
        const JS_SAFE: i64 = 9_007_199_254_740_991;
        let trimmed = clause.trim();
        let Some(at) = trimmed.rfind(" (") else {
            return 1;
        };
        let rest = &trimmed[at + 2..];
        let digits = rest
            .strip_suffix(" seeds)")
            .or_else(|| rest.strip_suffix(" similar)"));
        let Some(digits) = digits else {
            return 1;
        };
        digits
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0 && *n <= JS_SAFE)
            .map(|n| n as usize)
            .unwrap_or(1)
    }

    fn fingerprint(clause: &str) -> String {
        let mut out = String::new();
        let mut chars = strip_suffix(clause).chars().peekable();
        while let Some(c) = chars.next() {
            if c.is_ascii_digit() {
                while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                    chars.next();
                }
                if chars.peek() == Some(&'\u{2013}') {
                    chars.next();
                    while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                        chars.next();
                    }
                }
                out.push('#');
            } else {
                out.push(c);
            }
        }
        out.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
    }

    fn template(clause: &str) -> String {
        let mut out = String::new();
        let mut chars = strip_suffix(clause).chars().peekable();
        while let Some(c) = chars.next() {
            if c.is_ascii_digit() {
                while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                    chars.next();
                }
                if chars.peek() == Some(&'\u{2013}') {
                    chars.next();
                    while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                        chars.next();
                    }
                }
                out.push('\0');
            } else {
                out.push(c);
            }
        }
        out
    }

    fn parse_slots(clause: &str) -> Option<Vec<Slot>> {
        const JS_SAFE: i64 = 9_007_199_254_740_991;
        fn parse_slot(digits: &str) -> Option<i64> {
            let n: i64 = digits.parse().ok()?;
            (-JS_SAFE..=JS_SAFE).contains(&n).then_some(n)
        }
        let mut out = Vec::new();
        let mut current = String::new();
        let mut chars = strip_suffix(clause).chars().peekable();
        while let Some(c) = chars.next() {
            if c.is_ascii_digit() {
                current.push(c);
            } else if c == '\u{2013}' && !current.is_empty() {
                let min = parse_slot(&current)?;
                current.clear();
                while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                    current.push(chars.next().unwrap());
                }
                let max = parse_slot(&current)?;
                current.clear();
                out.push(Slot {
                    min: min.min(max),
                    max: min.max(max),
                });
            } else if !current.is_empty() {
                let n = parse_slot(&current)?;
                current.clear();
                out.push(Slot { min: n, max: n });
                if c.is_ascii_digit() {
                    current.push(c);
                }
            }
        }
        if !current.is_empty() {
            let n = parse_slot(&current)?;
            out.push(Slot { min: n, max: n });
        }
        Some(out)
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for clause in clauses {
        let key = fingerprint(&clause);
        if let Some(&at) = index.get(&key) {
            let group = &mut groups[at];
            if clause == group.first || strip_suffix(&clause) == strip_suffix(&group.first) {
                group.count = group.count.max(seed_weight(&clause));
                continue;
            }
            group.count = group.count.saturating_add(seed_weight(&clause));
            group.identical = false;
            match parse_slots(&clause) {
                Some(slots)
                    if group.mergeable
                        && template(&clause) == group.template
                        && slots.len() == group.slots.len() =>
                {
                    for (i, slot) in slots.iter().enumerate() {
                        group.slots[i].min = group.slots[i].min.min(slot.min);
                        group.slots[i].max = group.slots[i].max.max(slot.max);
                    }
                }
                _ => group.mergeable = false,
            }
        } else {
            let slots = parse_slots(&clause);
            let mergeable = slots.is_some();
            index.insert(key, groups.len());
            groups.push(Group {
                first: clause.clone(),
                count: seed_weight(&clause),
                template: template(&clause),
                slots: slots.unwrap_or_default(),
                mergeable,
                identical: true,
            });
        }
    }

    let merged: Vec<String> = groups
        .into_iter()
        .map(|group| {
            if group.identical {
                let weight = seed_weight(&group.first);
                if group.count > 1 && weight != group.count {
                    return format!("{} ({} seeds)", strip_suffix(&group.first), group.count);
                }
                return group.first;
            }
            let base = strip_suffix(&group.first).to_string();
            if !group.mergeable {
                return if group.count > 1 {
                    format!("{base} ({} similar)", group.count)
                } else {
                    base
                };
            }
            let mut slot = 0;
            let mut out = String::new();
            let mut current = String::new();
            let mut chars = base.chars().peekable();
            while let Some(c) = chars.next() {
                if c.is_ascii_digit() {
                    current.push(c);
                } else if c == '\u{2013}' && !current.is_empty() {
                    while chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                        chars.next();
                    }
                    current.clear();
                    let s = &group.slots[slot];
                    slot += 1;
                    if s.min == s.max {
                        out.push_str(&s.min.to_string());
                    } else {
                        out.push_str(&format!("{}\u{2013}{}", s.min, s.max));
                    }
                } else {
                    if !current.is_empty() {
                        let s = &group.slots[slot];
                        slot += 1;
                        if s.min == s.max {
                            out.push_str(&s.min.to_string());
                        } else {
                            out.push_str(&format!("{}\u{2013}{}", s.min, s.max));
                        }
                        current.clear();
                    }
                    out.push(c);
                }
            }
            if !current.is_empty() {
                let s = &group.slots[slot];
                if s.min == s.max {
                    out.push_str(&s.min.to_string());
                } else {
                    out.push_str(&format!("{}\u{2013}{}", s.min, s.max));
                }
            }
            if group.count > 1 {
                format!("{out} ({} seeds)", group.count)
            } else {
                out
            }
        })
        .collect();

    Some(bound_joined(&merged, max_chars.max(1)))
}

fn bound_joined(parts: &[String], max_chars: usize) -> String {
    let full = parts.join("; ");
    if full.chars().count() <= max_chars {
        return full;
    }
    let mut kept: Vec<&str> = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let omitted = parts.len() - i - 1;
        let suffix = if omitted > 0 {
            format!("; {omitted} more distinct qualification(s) omitted")
        } else {
            String::new()
        };
        let candidate = if kept.is_empty() {
            part.clone()
        } else {
            format!("{}; {part}", kept.join("; "))
        };
        if candidate.chars().count() + suffix.chars().count() <= max_chars {
            kept.push(part);
            continue;
        }
        if kept.is_empty() {
            let room = max_chars.saturating_sub(suffix.chars().count()).max(1);
            return clip_text(&(clip_text(part, room) + &suffix), max_chars);
        }
        return clip_text(
            &format!(
                "{}; {} more distinct qualification(s) omitted",
                kept.join("; "),
                parts.len() - i
            ),
            max_chars,
        );
    }
    clip_text(&kept.join("; "), max_chars)
}

fn clip_text(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".into();
    }
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if i >= max_chars - 1 {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// Both lists in an affected-test answer retain the same envelope semantics.
fn append_affected_response<T>(
    target: &mut Option<CodeintelResponse<T>>,
    incoming: CodeintelResponse<T>,
) {
    let Some(existing) = target else {
        *target = Some(incoming);
        return;
    };
    existing.available &= incoming.available;
    existing.total = existing.total.saturating_add(incoming.total);
    existing.shown = existing.shown.saturating_add(incoming.shown);
    existing.truncated |= incoming.truncated;
    existing.items.extend(incoming.items);
    append_affected_reason(&mut existing.reason, incoming.reason);
    append_affected_reason(&mut existing.walk_incomplete, incoming.walk_incomplete);
    existing.source_freshness =
        merge_source_freshness(existing.source_freshness.clone(), incoming.source_freshness);
    existing.rungs = match (existing.rungs.take(), incoming.rungs) {
        (Some(left), Some(right)) => Some(CodeintelRungHistogram {
            deterministic: left.deterministic.saturating_add(right.deterministic),
            high: left.high.saturating_add(right.high),
            speculative: left.speculative.saturating_add(right.speculative),
            filtered_out: left.filtered_out.saturating_add(right.filtered_out),
        }),
        _ => None,
    };
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelExploreDefinition {
    pub symbol_name: String,
    pub file_path: String,
    pub kind: String,
    pub id: String,
    /// The definition's source and one-hop neighbourhood. Absent from the
    /// app's own `explore`; present when [`NameQueryOptions::neighborhood`]
    /// asked for it.
    #[serde(default, flatten)]
    pub neighborhood: Option<CodeintelExploreNeighborhood>,
}

/// What `devmap explore` returns for a definition beyond its identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelExploreNeighborhood {
    pub span_start_line: u32,
    pub span_end_line: u32,
    /// The symbol's source, empty when it could not be read (see
    /// `source_unavailable_reason`) or was withheld (see `withheld`).
    pub source_span: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_unavailable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_span_omitted_bytes: Option<u32>,
    /// `"secret_path"` when the location is reported and the text is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
    /// Language the generation recorded for the file; absent when it holds no row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub score: f32,
    pub callers: CodeintelResponse<CodeintelEdge>,
    pub callees: CodeintelResponse<CodeintelEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelExplore {
    pub available: bool,
    pub reason: Option<String>,
    pub definitions: CodeintelResponse<CodeintelExploreDefinition>,
    pub blast_radius: CodeintelBlastRadius,
    pub limit: u32,
}

/// Explore a symbol: definitions plus blast radius.
pub fn explore(
    repo_path: &str,
    query: &str,
    token_budget: Option<u32>,
    limit: Option<u32>,
    bounds: WalkBounds,
) -> CodeintelExplore {
    explore_with(
        repo_path,
        query,
        token_budget,
        limit,
        bounds,
        &NameQueryOptions::default(),
    )
}

/// An `explore` that could not run: nothing was examined, and the reason says
/// why. The one shape for every refusal before the engine answers.
fn explore_unavailable(query: &str, reason: String) -> CodeintelExplore {
    CodeintelExplore {
        available: false,
        reason: Some(reason.clone()),
        definitions: CodeintelResponse::unavailable(reason.clone()),
        blast_radius: CodeintelBlastRadius {
            seeds: Vec::new(),
            unmatched_targets: vec![query.to_string()],
            layers: CodeintelResponse::unavailable(reason),
            total_impacted: 0,
        },
        limit: 0,
    }
}

/// [`explore`] narrowed by path, language and kind, optionally carrying each
/// definition's source and callers/callees and a verified freshness verdict.
pub fn explore_with(
    repo_path: &str,
    query: &str,
    token_budget: Option<u32>,
    limit: Option<u32>,
    bounds: WalkBounds,
    options: &NameQueryOptions,
) -> CodeintelExplore {
    explore_with_cursor(repo_path, query, token_budget, limit, bounds, options, None)
}

/// [`explore_with`] with optional deterministic `BlastBandCursor` pagination.
pub fn explore_with_cursor(
    repo_path: &str,
    query: &str,
    token_budget: Option<u32>,
    limit: Option<u32>,
    bounds: WalkBounds,
    options: &NameQueryOptions,
    cursor: Option<&devmap_query::BlastBandCursor>,
) -> CodeintelExplore {
    let filter = match options.filter() {
        Ok(filter) => filter,
        Err(e) => return explore_unavailable(query, e),
    };
    let (min_confidence, max_depth) = match bounds.resolve() {
        Ok(b) => b,
        Err(e) => return explore_unavailable(query, e),
    };
    if let Err(e) = require_argument("query", query) {
        return CodeintelExplore {
            available: false,
            reason: Some(e),
            definitions: CodeintelResponse::unavailable("query must not be blank"),
            blast_radius: CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: Vec::new(),
                layers: CodeintelResponse::unavailable("no query"),
                total_impacted: 0,
            },
            limit: 0,
        };
    }
    let opened = match open_repo_map_checked(repo_path, options.verify_freshness) {
        Ok(opened) => opened,
        Err(e) => return explore_unavailable(query, e.into_message()),
    };
    let hit_ctx = WorktreeHitContext::load(&opened);
    let engine = StoreQueryEngine::new(&opened.store).with_stacked(opened.stacked.as_ref());
    let budget = token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET);
    let limit = limit.unwrap_or(20) as usize;
    match engine.explore_filtered_with_cursor(
        query,
        limit,
        budget,
        min_confidence,
        max_depth,
        filter.as_ref(),
        cursor,
    ) {
        Ok(report) => {
            let unrun = opened.unrun.as_deref();
            let freshness_override = opened.freshness_override.as_ref();
            let neighborhood = options.neighborhood;
            let mut definitions = from_engine(report.definitions, |d| {
                let neighborhood = neighborhood.then(|| {
                    let mut callers = from_engine(d.callers, map_edge);
                    let mut callees = from_engine(d.callees, map_edge);
                    apply_checked_freshness(
                        &mut callers.source_freshness,
                        freshness_override,
                        unrun,
                    );
                    apply_checked_freshness(
                        &mut callees.source_freshness,
                        freshness_override,
                        unrun,
                    );
                    let mut source_span = d.source;
                    let mut source_unavailable_reason = d.source_unavailable_reason;
                    let mut source_span_omitted_bytes = d.source_omitted_bytes;
                    hit_ctx.sanitize_span(
                        &d.file_path,
                        &mut source_span,
                        &mut source_unavailable_reason,
                        &mut source_span_omitted_bytes,
                    );
                    CodeintelExploreNeighborhood {
                        span_start_line: d.span.0,
                        span_end_line: d.span.1,
                        source_span,
                        source_unavailable_reason,
                        source_span_omitted_bytes,
                        withheld: d.withheld,
                        language: d.language,
                        score: d.score,
                        callers,
                        callees,
                    }
                });
                CodeintelExploreDefinition {
                    symbol_name: d.symbol_name,
                    file_path: d.file_path,
                    kind: d.kind,
                    id: d.id,
                    neighborhood,
                }
            });
            let before_len = definitions.items.len();
            definitions
                .items
                .retain(|d| !hit_ctx.is_tombstoned(&d.file_path));
            let removed = (before_len - definitions.items.len()) as u32;
            definitions.shown = definitions.items.len() as u32;
            definitions.total = definitions.total.saturating_sub(removed);
            definitions.scope = report.scope;
            apply_checked_freshness(&mut definitions.source_freshness, freshness_override, unrun);
            let mut blast_radius = map_blast_radius(report.blast_radius);
            apply_checked_freshness(
                &mut blast_radius.layers.source_freshness,
                freshness_override,
                unrun,
            );
            CodeintelExplore {
                available: definitions.available,
                reason: definitions.reason.clone(),
                blast_radius,
                definitions,
                limit: report.limit,
            }
        }
        Err(e) => CodeintelExplore {
            available: false,
            reason: Some(format!("explore failed: {e}")),
            definitions: CodeintelResponse::unavailable(format!("explore failed: {e}")),
            blast_radius: CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: vec![query.to_string()],
                layers: CodeintelResponse::unavailable(format!("explore failed: {e}")),
                total_impacted: 0,
            },
            limit: u32::try_from(limit).unwrap_or(u32::MAX),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelCloneGroup {
    pub size: usize,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelClones {
    pub available: bool,
    pub reason: Option<String>,
    pub groups: CodeintelResponse<CodeintelCloneGroup>,
    pub signed_symbols: usize,
    pub unsigned_symbols: usize,
}

/// Duplicate-code groups with coverage honesty.
///
/// `kind` is `exact`, `structural` or `near`; a group is kept when its smallest
/// member has `min_nodes` syntax nodes and, given `path`, when it holds a
/// symbol from that file or directory. A `path` the index does not hold is
/// refused, never answered with an empty list.
pub fn clones(
    repo_path: &str,
    token_budget: Option<u32>,
    kind: Option<&str>,
    min_nodes: Option<u32>,
    path: Option<&str>,
) -> CodeintelClones {
    clones_with_options(
        repo_path,
        token_budget,
        kind,
        min_nodes,
        path,
        &[],
        false,
        false,
        None,
        None,
        None,
        None,
        false,
    )
}

/// [`clones`] with all canonical `devmap_clones` filter options forwarded to
/// `devmap_query::StoreQueryEngine::clones_with_options`.
#[allow(clippy::too_many_arguments)]
pub fn clones_with_options(
    repo_path: &str,
    token_budget: Option<u32>,
    clone_kind: Option<&str>,
    min_nodes: Option<u32>,
    path: Option<&str>,
    paths: &[String],
    include_tests: bool,
    cross_file_only: bool,
    min_similarity: Option<f32>,
    min_confidence: Option<f32>,
    granularity: Option<&str>,
    since: Option<&str>,
    delta: bool,
) -> CodeintelClones {
    let refused = |reason: String| CodeintelClones {
        available: false,
        reason: Some(reason.clone()),
        groups: CodeintelResponse::unavailable(reason),
        signed_symbols: 0,
        unsigned_symbols: 0,
    };
    let kind = match clone_kind {
        None => None,
        Some(name) => match devmap_query::parse_clone_kind(name) {
            Some(kind) => Some(kind),
            None => {
                return refused(format!(
                    "clone kind must be exact, structural or near, got {name:?}"
                ))
            }
        },
    };
    let granularity = match granularity {
        None => devmap_query::devmap_analyze::CloneGranularity::Symbols,
        Some(name) => match devmap_query::parse_clone_granularity(name) {
            Some(g) => g,
            None => {
                return refused(format!(
                    "granularity must be symbols, blocks or all, got {name:?}"
                ))
            }
        },
    };
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(s) => s,
        Err(e) => return refused(e.into_message()),
    };
    let engine = StoreQueryEngine::new(&store).with_stacked(stacked.as_ref());
    let budget = token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET);
    let opts = devmap_query::CloneQueryOptions {
        kind,
        min_nodes: min_nodes.unwrap_or(0),
        under: path,
        paths,
        include_tests,
        cross_file_only,
        min_similarity: min_similarity
            .unwrap_or(devmap_query::devmap_analyze::DEFAULT_NEAR_MIN_SIMILARITY),
        min_confidence: min_confidence.unwrap_or(0.0),
        granularity,
        since,
        delta,
    };
    match engine.clones_with_options(budget, &opts) {
        Ok(report) => {
            let mut groups = from_engine(report.groups, |g| CodeintelCloneGroup {
                size: g.members.len(),
                members: g
                    .members
                    .into_iter()
                    .map(|m| format!("{}::{}", m.file_path, m.symbol_name))
                    .collect(),
            });
            if report.lsh_incomplete {
                append_affected_reason(
                    &mut groups.walk_incomplete,
                    Some(format!(
                        "{} symbol(s) were too alike to compare pair by pair, so `near` groups \
                         may be missing",
                        report.lsh_candidates_affected
                    )),
                );
            }
            CodeintelClones {
                available: groups.available,
                reason: groups.reason.clone(),
                groups,
                signed_symbols: report.signed_symbols,
                unsigned_symbols: report.unsigned_symbols,
            }
        }
        Err(e) => refused(format!("clones failed: {e}")),
    }
}

/// Speculative edit preview.
///
/// GitPulse links `devmap-query` with `default-features = false` so it never
/// pulls tree-sitter grammars into the desktop binary. Preview needs that
/// parse frontend; reporting unavailable (with a reason naming the CLI /
/// global `devmap mcp`) is honest. An empty breakage list must never mean
/// "the edit is safe" when the check could not run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelPreview {
    pub available: bool,
    pub reason: Option<String>,
    pub file_path: String,
    pub delta_available: bool,
}

pub fn preview(
    repo_path: &str,
    file: &str,
    content: &str,
    _token_budget: Option<u32>,
) -> CodeintelPreview {
    let _ = (repo_path, content);
    CodeintelPreview {
        available: false,
        reason: Some(
            "preview requires the parse frontend; gitpulse-mcp is parser-free. \
             Use `devmap preview` or the global `devmap mcp` server."
                .into(),
        ),
        file_path: file.to_string(),
        delta_available: false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelEvidenceUnit {
    #[serde(flatten)]
    pub hit: CodeintelSymbolHit,
    pub qualified_name: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub called_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contained_in: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelEvidenceFile {
    pub file_path: String,
    pub role: String,
    pub score: f32,
    pub units: Vec<CodeintelEvidenceUnit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelEvidencePack {
    pub available: bool,
    pub reason: Option<String>,
    pub source_freshness: SourceFreshness,
    pub files: Vec<CodeintelEvidenceFile>,
    pub related_tests: CodeintelResponse<CodeintelAffectedTest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage_gap: Option<String>,
    pub shown: u32,
    pub hidden: u32,
    pub total: u32,
    pub truncated: bool,
    pub tokens_used: u32,
    pub resolution: ResolutionAvailability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeReport>,
}

impl CodeintelEvidencePack {
    fn unavailable(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            available: false,
            reason: Some(reason.clone()),
            source_freshness: CodeintelResponse::<()>::unverified_freshness(),
            files: Vec::new(),
            related_tests: CodeintelResponse::unavailable(reason.clone()),
            coverage_gap: None,
            shown: 0,
            hidden: 0,
            total: 0,
            truncated: false,
            tokens_used: 0,
            resolution: ResolutionAvailability::Unavailable { reason },
            walk_incomplete: None,
            scope: None,
        }
    }
}

/// Answers a plain-language behaviour question by grouping ranked hits by file
/// with verbatim source, call relations between hits, and reachable tests.
pub fn ask_evidence_with(
    repo_path: &str,
    query: &str,
    token_budget: Option<u32>,
    min_confidence: Option<f32>,
    paths: &[String],
    languages: &[String],
    verify_freshness: bool,
) -> CodeintelEvidencePack {
    if let Err(e) = require_argument("query", query) {
        return CodeintelEvidencePack::unavailable(e);
    }
    let min_confidence = min_confidence.unwrap_or(devmap_query::ASK_DEFAULT_MIN_CONFIDENCE);
    if !min_confidence.is_finite() || !(0.0..=1.0).contains(&min_confidence) {
        return CodeintelEvidencePack::unavailable(format!(
            "min_confidence must be in [0.0, 1.0]; got {min_confidence}"
        ));
    }
    let scope = match devmap_query::scope::SymbolScope::new(paths, languages) {
        Ok(scope) => scope,
        Err(e) => return CodeintelEvidencePack::unavailable(e.to_string()),
    };
    let opened = match open_repo_map_checked(repo_path, verify_freshness) {
        Ok(opened) => opened,
        Err(e) => return CodeintelEvidencePack::unavailable(e.into_message()),
    };
    let hit_ctx = WorktreeHitContext::load(&opened);
    let engine = StoreQueryEngine::new(&opened.store).with_stacked(opened.stacked.as_ref());
    let budget = token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET);

    match engine.ask_evidence_scoped(query, budget, min_confidence, scope.as_ref()) {
        Ok(pack) => {
            let unrun = opened.unrun.as_deref();
            let freshness_override = opened.freshness_override.as_ref();
            let (available, reason) = match &pack.resolution {
                ResolutionAvailability::Available => (true, None),
                ResolutionAvailability::Unavailable { reason } => (false, Some(reason.clone())),
            };
            let mut source_freshness = pack.source_freshness;
            apply_checked_freshness(&mut source_freshness, freshness_override, unrun);

            let mut related_tests = from_engine(pack.related_tests, |t| CodeintelAffectedTest {
                path: t.path,
                depth: t.depth,
                symbols: t.symbols,
                reached_symbols: t.reached_symbols,
            });
            apply_checked_freshness(
                &mut related_tests.source_freshness,
                freshness_override,
                unrun,
            );

            let mut removed_units = 0u32;
            let files: Vec<CodeintelEvidenceFile> = pack
                .files
                .into_iter()
                .filter_map(|file| {
                    if hit_ctx.is_tombstoned(&file.file_path) {
                        removed_units = removed_units.saturating_add(file.units.len() as u32);
                        return None;
                    }
                    let units: Vec<CodeintelEvidenceUnit> = file
                        .units
                        .into_iter()
                        .map(|unit| {
                            let mut source_span = unit.hit.source_span;
                            let mut source_unavailable_reason = unit.hit.source_unavailable_reason;
                            let mut source_span_omitted_bytes = unit.hit.source_span_omitted_bytes;
                            hit_ctx.sanitize_span(
                                &unit.hit.file_path,
                                &mut source_span,
                                &mut source_unavailable_reason,
                                &mut source_span_omitted_bytes,
                            );
                            CodeintelEvidenceUnit {
                                hit: CodeintelSymbolHit {
                                    symbol_name: unit.hit.symbol_name,
                                    file_path: unit.hit.file_path,
                                    kind: unit.hit.kind,
                                    span_start_line: unit.hit.span.0,
                                    span_end_line: unit.hit.span.1,
                                    source_span,
                                    source_unavailable_reason,
                                    source_span_omitted_bytes,
                                    score: unit.hit.score,
                                },
                                qualified_name: unit.qualified_name,
                                role: unit.role.as_str().to_string(),
                                calls: unit.calls,
                                called_by: unit.called_by,
                                contained_in: unit.contained_in,
                            }
                        })
                        .collect();
                    Some(CodeintelEvidenceFile {
                        file_path: file.file_path,
                        role: file.role.as_str().to_string(),
                        score: file.score,
                        units,
                    })
                })
                .collect();

            let shown = pack.shown.saturating_sub(removed_units);
            let total = pack.total.saturating_sub(removed_units);
            CodeintelEvidencePack {
                available,
                reason,
                source_freshness,
                files,
                related_tests,
                coverage_gap: pack.coverage_gap,
                shown,
                hidden: pack.hidden,
                total,
                truncated: pack.truncated,
                tokens_used: pack.tokens_used,
                resolution: pack.resolution,
                walk_incomplete: pack.walk_incomplete,
                scope: pack.scope,
            }
        }
        Err(e) => CodeintelEvidencePack::unavailable(format!("ask_evidence failed: {e}")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    #[test]
    fn a_reader_refuses_a_store_bound_to_another_worktree() {
        let repo = repo_with_empty_store();
        let other = tempfile::tempdir().unwrap();
        let store = open_fixture_store(repo.path());
        store.bind_repo_root(other.path()).unwrap();
        drop(store);
        let error = open_store(repo.path())
            .err()
            .expect("cross-worktree store was accepted");
        assert!(error.contains("belongs to worktree"), "{error}");
    }

    #[test]
    fn supported_schema_matches_linked_store_constant() {
        assert_eq!(
            SUPPORTED_STORE_SCHEMA, CURRENT_SCHEMA_VERSION,
            "SUPPORTED_STORE_SCHEMA must track the linked devmap_store constant"
        );
        const {
            assert!(
                SUPPORTED_STORE_SCHEMA >= 19,
                "Waylode must read schema 19+ maps"
            );
        }
    }

    /// A repository whose own map carries `stamp` as its format, with no
    /// reader floor saying an older build may still read it.
    fn repo_with_map_stamped(stamp: i32) -> tempfile::TempDir {
        let dir = repo_with_empty_store();
        let conn = rusqlite::Connection::open(map_path(dir.path())).expect("open the map");
        conn.execute_batch("DROP TABLE IF EXISTS reader_compat")
            .expect("drop the reader floor");
        conn.pragma_update(None, "user_version", stamp)
            .expect("stamp the map");
        drop(conn);
        dir
    }

    #[test]
    fn an_older_map_says_so_and_names_the_rebuild() {
        let older = SUPPORTED_STORE_SCHEMA - 1;
        let repo = repo_with_map_stamped(older);
        let status = status(&repo.path().to_string_lossy());
        assert!(!status.available);
        let reason = status.reason.expect("states a reason");
        assert!(
            reason.contains(&format!(
                "older version (format {older}; this one reads {SUPPORTED_STORE_SCHEMA})"
            )),
            "{reason}"
        );
        assert!(reason.contains("Build index"), "{reason}");
        assert_eq!(status.index_state.as_deref(), Some("schema_mismatch"));
        assert_eq!(
            status.recovery_command.as_deref(),
            Some("devmap build --manifest")
        );
    }

    #[test]
    fn a_newer_map_asks_for_an_update_and_offers_no_rebuild() {
        let newer = SUPPORTED_STORE_SCHEMA + 1;
        let repo = repo_with_map_stamped(newer);
        let status = status(&repo.path().to_string_lossy());
        assert!(!status.available);
        let reason = status.reason.expect("states a reason");
        assert!(
            reason.contains(&format!(
                "newer version (format {newer}; this one reads {SUPPORTED_STORE_SCHEMA})"
            )),
            "{reason}"
        );
        assert!(reason.contains("Update devmap or Waylode."), "{reason}");
        assert!(!reason.contains("Rebuild"), "{reason}");
        assert_eq!(status.index_state.as_deref(), Some("schema_mismatch"));
        assert_eq!(status.recovery_command, None);
    }

    #[test]
    fn an_unread_graph_over_an_older_map_is_reported_as_not_checked() {
        let repo = repo_with_map_stamped(SUPPORTED_STORE_SCHEMA - 1);
        let note = semantic_layer_unchecked(repo.path(), false).expect("says why");
        assert!(
            note.starts_with("Symbol-level collisions not checked."),
            "{note}"
        );
        assert_eq!(semantic_layer_unchecked(repo.path(), true), None);
        assert_eq!(semantic_layer_unchecked(git_repo().path(), false), None);
    }

    #[test]
    fn a_newer_map_with_a_reader_floor_above_ours_is_still_newer() {
        let newer = SUPPORTED_STORE_SCHEMA + 1;
        let repo = repo_with_empty_store();
        let db = map_path(repo.path());
        let conn = rusqlite::Connection::open(&db).expect("open the map");
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS reader_compat (
                 singleton INTEGER PRIMARY KEY, min_reader_schema INTEGER NOT NULL);
             INSERT OR REPLACE INTO reader_compat VALUES (1, {newer});
             PRAGMA user_version = {newer};"
        ))
        .expect("stamp the map and its floor");
        drop(conn);
        let refusal = Store::open_read_only(&db).err().expect("refused");
        assert!(
            Store::unsupported_schema_versions(&refusal).is_none(),
            "this is the refusal without the type: {refusal}"
        );

        let status = status(&repo.path().to_string_lossy());
        assert!(!status.available);
        let reason = status.reason.expect("states a reason");
        assert!(reason.contains("Update devmap or Waylode."), "{reason}");
        assert_eq!(status.index_state.as_deref(), Some("schema_mismatch"));
        assert_eq!(status.recovery_command, None);
        let note = semantic_layer_unchecked(repo.path(), false).expect("not checked");
        assert!(note.contains("newer version"), "{note}");
    }

    #[test]
    fn a_damaged_map_leaves_symbols_unchecked_with_its_reason() {
        let repo = git_repo();
        let db = map_path(repo.path());
        std::fs::create_dir_all(db.parent().expect("db parent")).expect("mkdir");
        std::fs::write(&db, b"this is not a sqlite file").expect("write junk");
        let note = semantic_layer_unchecked(repo.path(), false).expect("not checked");
        assert!(note.contains("Failed to open devmap database"), "{note}");

        let empty = repo_with_empty_store();
        let note = semantic_layer_unchecked(empty.path(), false).expect("not checked");
        assert!(note.contains("No generation indexed"), "{note}");
    }

    #[test]
    fn a_damaged_map_is_not_called_another_format() {
        let repo = git_repo();
        let db = map_path(repo.path());
        std::fs::create_dir_all(db.parent().expect("db parent")).expect("mkdir");
        std::fs::write(&db, b"this is not a sqlite file").expect("write junk");
        let status = status(&repo.path().to_string_lossy());
        assert!(!status.available);
        assert_eq!(status.index_state, None);
        assert_eq!(status.recovery_command, None);
    }

    #[test]
    fn devmap_db_path_follows_the_canonical_state_directory_precedence() {
        let repo = tempfile::TempDir::new().expect("tempdir");
        let standalone = repo.path().join(".devmap");
        let legacy = repo.path().join(".devcouncil");

        assert_eq!(
            devmap_db_path(repo.path().to_str().unwrap()),
            standalone.join("codeintel/devmap.sqlite"),
            "a fresh repository uses the standalone layout"
        );

        std::fs::create_dir_all(&legacy).expect("legacy state");
        assert_eq!(
            devmap_db_path(repo.path().to_str().unwrap()),
            legacy.join("codeintel/devmap.sqlite"),
            "a legacy-only repository remains readable"
        );

        std::fs::create_dir_all(&standalone).expect("standalone state");
        assert_eq!(
            devmap_db_path(repo.path().to_str().unwrap()),
            standalone.join("codeintel/devmap.sqlite"),
            "a migrated repository prefers the standalone layout"
        );
    }

    #[test]
    fn devmap_home_override_is_observed_in_an_isolated_process() {
        if let Some(expected) = std::env::var_os("GITPULSE_DEVMAP_HOME_CHILD") {
            assert_eq!(
                devmap_db_path("/ignored/repository"),
                PathBuf::from(expected).join("codeintel/devmap.sqlite")
            );
            return;
        }

        let home = tempfile::TempDir::new().expect("override");
        let (mut command, _harness) = crate::test_support::isolated_libtest_command(
            "codeintel::tests::devmap_home_override_is_observed_in_an_isolated_process",
        );
        let status = command
            .env("DEVMAP_HOME", home.path())
            .env("GITPULSE_DEVMAP_HOME_CHILD", home.path())
            .status_locked()
            .expect("run isolated test process");
        assert!(
            status.success(),
            "isolated DEVMAP_HOME resolver test failed"
        );
    }

    #[test]
    fn codeintel_status_on_nonexistent_repo() {
        let stat = status("/nonexistent/repo/path");
        assert!(!stat.available);
        assert!(stat.reason.is_some());
    }

    #[test]
    fn codeintel_search_on_nonexistent_repo() {
        let res = search("/nonexistent/repo/path", "test", None);
        assert!(!res.available);
        assert!(res.items.is_empty());
    }

    /// A real, empty Git work tree.
    ///
    /// Every entry point now goes through `validate_repo`, so a bare temporary
    /// directory is refused before the map is ever looked for — which is the
    /// point, but it means these fixtures have to be repositories to reach the
    /// behaviour under test. `git init` rather than a hand-made `.git`
    /// directory: the gate is the real one, so the fixture is too.
    ///
    /// Through `git_in`, which pins git's environment: a raw spawn inherited
    /// a neighbour test's scoped `GIT_WORK_TREE` and `git init` refused it
    /// ("not allowed without specifying GIT_DIR"), failing whichever
    /// `affected_tests*` test happened to overlap that neighbour.
    fn git_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().expect("tempdir");
        // `git_in` trusts the repository it initialises.
        crate::test_support::git_in(dir.path(), &["init", "-b", "main"]);
        dir
    }

    /// A repository directory with a devmap database at the canonical path.
    ///
    /// `Store::open` creates the schema, so this yields a real, readable
    /// database that simply has no generation in it yet — the middle state
    /// between "no map" and "a map with answers".
    fn repo_with_empty_store() -> tempfile::TempDir {
        let dir = git_repo();
        drop(open_fixture_store(dir.path()));
        dir
    }

    /// Opens (creating and migrating) the map database for a fixture repository.
    fn open_fixture_store(repo: &Path) -> Store {
        let db = map_path(repo);
        std::fs::create_dir_all(db.parent().expect("db parent")).expect("mkdir codeintel");
        Store::open(&db).expect("store opens and creates its schema")
    }

    /// The three unavailable states must be distinguishable.
    ///
    /// `available: false` is the same boolean for a repository that has no map,
    /// one whose map holds no generation, and one whose database cannot be
    /// read at all — but they call for three different actions (build a map,
    /// wait for indexing, repair a file). Only `reason` separates them, so a
    /// reason that went missing or collapsed to one string would leave the UI
    /// reporting "no code intelligence" for a corrupt database.
    #[test]
    fn the_three_unavailable_states_do_not_read_alike() {
        // A real repository that simply has no map. It must be a real one: a
        // path that does not exist is now refused by the path gate before the
        // map is ever looked for, which is a fourth state ("that is not a
        // repository") and not the one under test here.
        let unmapped = git_repo();
        let missing = status(&unmapped.path().to_string_lossy());
        assert!(!missing.available);
        let missing_reason = missing.reason.expect("missing map states a reason");
        assert!(
            missing_reason.contains("No devmap database"),
            "{missing_reason}"
        );

        let empty = repo_with_empty_store();
        let indexed = status(&empty.path().to_string_lossy());
        assert!(!indexed.available, "an empty store is not available");
        let indexed_reason = indexed.reason.expect("empty store states a reason");
        assert!(
            indexed_reason.contains("No generation indexed"),
            "{indexed_reason}"
        );
        assert_ne!(
            missing_reason, indexed_reason,
            "a repository with no map and one still indexing must not read alike"
        );

        // A file that exists at the database path but is not a database.
        let corrupt = git_repo();
        let db = map_path(corrupt.path());
        std::fs::create_dir_all(db.parent().expect("db parent")).expect("mkdir");
        std::fs::write(&db, b"this is not a sqlite file").expect("write junk");
        let broken = status(&corrupt.path().to_string_lossy());
        assert!(!broken.available, "a corrupt database is not available");
        let broken_reason = broken.reason.expect("corrupt store states a reason");
        assert_ne!(
            broken_reason, indexed_reason,
            "a corrupt database must not read as one that is merely empty"
        );
    }

    /// A store carrying a trigger is refused at open, on every read surface.
    ///
    /// SQL stored in a map's schema runs on the first write by whoever opens
    /// it, and no devmap schema declares a trigger, so `devmap-store` refuses
    /// the file. The refusal has to reach the caller as a reason: an answer
    /// from such a store, or an empty one, would be a check that never ran
    /// reporting like one that found nothing. GitPulse itself never creates a
    /// trigger in a map; the only triggers it owns live in the task board's
    /// own database.
    #[test]
    fn a_map_carrying_a_trigger_is_refused_not_answered() {
        let repo = repo_with_empty_store();
        let root = repo.path().to_string_lossy().to_string();
        rusqlite::Connection::open(map_path(repo.path()))
            .expect("raw connection")
            .execute_batch(
                "CREATE TRIGGER planted AFTER INSERT ON generations BEGIN SELECT 1; END;",
            )
            .expect("plant a trigger");

        let status = status(&root);
        assert!(!status.available, "a trigger-bearing map is not available");
        let reason = status.reason.expect("the refusal states a reason");
        assert!(reason.contains("trigger"), "{reason}");
        let hits = search(&root, "anything", None);
        assert!(!hits.available, "search must not answer from it");
        assert!(hits.reason.unwrap_or_default().contains("trigger"));
    }

    /// Every read surface must refuse rather than answer emptily.
    ///
    /// An empty `items` list with `available: true` would say "this symbol has
    /// no callers" for a repository whose map was never built — the exact
    /// shape of a check that could not run reporting as one that ran and found
    /// nothing. Enumerated over all five surfaces so a newly added one that
    /// forgets the guard is not covered by nothing.
    #[test]
    fn no_read_surface_answers_emptily_when_there_is_no_map() {
        let repo = git_repo();
        let root = repo.path().to_string_lossy().to_string();

        let surfaces: Vec<(&str, bool, Option<String>)> = vec![
            {
                let r = search(&root, "anything", None);
                ("search", r.available, r.reason)
            },
            {
                let r = impact(&root, "anything", None);
                ("impact", r.available, r.reason)
            },
            {
                let r = dependencies(&root, "anything", None);
                ("dependencies", r.available, r.reason)
            },
            {
                let r = dead_symbols(&root, None);
                ("dead_symbols", r.available, r.reason)
            },
            {
                let r = trace_between(&root, "a", "b", None);
                ("trace_between", r.available, r.reason)
            },
            {
                let r = symbols_for_file(&root, "src/caller.rs", "abc");
                ("symbols_for_file", r.available, r.reason)
            },
        ];
        assert_eq!(surfaces.len(), 6, "all read surfaces must be covered");
        for (name, available, reason) in surfaces {
            assert!(!available, "{name} claimed availability with no map");
            let reason = reason.unwrap_or_else(|| panic!("{name} gave no reason"));
            assert!(
                reason.contains("No devmap database"),
                "{name} reason does not name the missing map: {reason}"
            );
        }
    }

    /// The same five surfaces against a database that opens but holds nothing.
    ///
    /// This is the state a repository sits in while its first index builds, and
    /// it must not be reported as a completed search that found no matches.
    #[test]
    fn no_read_surface_answers_emptily_for_a_store_without_a_generation() {
        let repo = repo_with_empty_store();
        let root = repo.path().to_string_lossy().to_string();

        assert!(!status(&root).available);
        let claiming: Vec<&str> = [
            ("search", search(&root, "anything", None).available),
            ("impact", impact(&root, "anything", None).available),
            (
                "dependencies",
                dependencies(&root, "anything", None).available,
            ),
            ("dead_symbols", dead_symbols(&root, None).available),
            (
                "trace_between",
                trace_between(&root, "a", "b", None).available,
            ),
            (
                "symbols_for_file",
                symbols_for_file(&root, "src/caller.rs", "abc").available,
            ),
        ]
        .into_iter()
        .filter_map(|(name, available)| available.then_some(name))
        .collect();
        assert!(
            claiming.is_empty(),
            "these surfaces reported availability for a store with no generation, \
             while status() reports the same repository as unavailable: {claiming:?}"
        );
    }

    /* ── A repository whose map holds one real generation ─────────────────── */

    /// The source of `src/caller.rs`, written to disk so one search hit has a
    /// readable span and the other does not.
    const CALLER_SOURCE: &str = "fn probe_caller() { probe_callee(); }\n";

    /// A repository with a built map: two connected files and one island.
    ///
    /// devmap's writer (`Store::save_generation`) sits behind the `parse`
    /// feature, which GitPulse turns off on purpose — it reads a map DevCouncil
    /// built and never indexes anything itself — so there is no library call
    /// here that can produce a populated generation. The rows go in directly,
    /// through the schema `Store::open` has just created and migrated. That is
    /// also what keeps the fixture honest: a schema change fails at the INSERT
    /// rather than leaving this quietly describing a shape the reader stopped
    /// reading.
    ///
    /// The graph is the smallest one that separates the answers under test:
    ///
    ///   * `src/caller.rs::probe_caller` calls `src/callee.rs::probe_callee`,
    ///     so both files have dependencies and both symbols are reachable.
    ///   * `src/island.rs` is indexed with no edge touching it at all — a file
    ///     that genuinely has no dependencies, as against one that is not in
    ///     the map.
    ///   * only `src/caller.rs` exists on disk, so one search hit can read its
    ///     source span and the other cannot.
    pub(crate) fn repo_with_one_generation() -> tempfile::TempDir {
        let dir = git_repo();
        let root = dir.path().to_string_lossy().into_owned();
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
        std::fs::write(dir.path().join("src/caller.rs"), CALLER_SOURCE).expect("write caller");

        let store = open_fixture_store(dir.path());
        let db = map_path(dir.path());
        drop(store);

        let conn = rusqlite::Connection::open(&db).expect("open fixture db");
        let files = ["src/caller.rs", "src/callee.rs", "src/island.rs"];
        for (id, path) in (1i64..).zip(files) {
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
                .expect("insert path");
        }
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, 'fixture', ?1, ?2)",
            (
                // Only `latest_analysis` reads this column, and nothing on the
                // paths under test does — but a well-formed summary keeps the
                // row readable if something starts to.
                r#"{"total_files":3,"total_symbols":2,"total_edges":1,
                    "dead_symbols":[],"communities":[],"status":"Ok",
                    "unresolved_calls":0}"#,
                &root,
            ),
        )
        .expect("insert generation");

        for id in 1i64..=3 {
            // Since schema v17 `generation_files` is a view over
            // `file_payloads` + `generation_file_rows` — insert the base tables.
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
                // Signed SQLite value emitted by the real devmap writer for
                // CALLER_SOURCE: `devmap_extract::source_identity`, FNV-1a 64
                // with the byte length folded in (extract schema 101). The
                // readable-source assertion below pins the fixture bytes and
                // this identity together.
                (
                    id,
                    if id == 1 {
                        -2_658_498_691_388_418_655i64
                    } else {
                        id
                    },
                ),
            )
            .expect("insert file payload");
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .expect("insert file row");
        }

        // `search` reads nodes through the FTS index, whose rowid encodes the
        // payload_id and the node ord_in_file — see `Store::fts_rowid`.
        for (file_id, name) in [(1i64, "probe_caller"), (2, "probe_callee")] {
            let span_end = if file_id == 1 {
                CALLER_SOURCE.len() as i64
            } else {
                20
            };
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, 0, ?2, ?2, 'Function', 0, ?3, 1)",
                (file_id, name, span_end),
            )
            .expect("insert payload node");
            let fts_rowid = file_id << 24;
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?2, ?3)",
                (fts_rowid, name, files[(file_id - 1) as usize]),
            )
            .expect("insert fts row");
        }

        // Since schema v18 `generation_edges` is a view over `edge_rows`
        // joined to generations by validity range.
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (0, 1, 2, 'probe_caller', 'probe_callee', 'Calls', 0.9, 1, NULL)",
            [],
        )
        .expect("insert edge");
        conn.execute(
            "INSERT INTO build_history
               (generation_id, built_at, head_sha, files, symbols, edges,
                dead_confident, dead_ambiguous, parse_failed, languages_covered,
                build_ms, db_bytes)
             VALUES (1, 0.0, 'fixture', 3, 2, 1, 0, 0, 0, 1, NULL, 0)",
            [],
        )
        .expect("insert build history");
        conn.close().expect("close fixture db");
        dir
    }

    /// Commits `src/` of a `repo_with_one_generation` fixture and stamps that
    /// commit onto the fixture's generation and build-history rows, returning
    /// the commit sha.
    ///
    /// Since devmap@947090b7 a stacked base is only taken from "a built,
    /// committed checkout": `BaseKey::new` refuses a donor generation whose
    /// `head_sha` is not a full git commit id. The plain fixture's placeholder
    /// `'fixture'` is fine for reads, so only tests that publish a stacked base
    /// need this.
    pub(crate) fn commit_and_stamp_head(repo: &Path) -> String {
        let git = |args: &[&str]| -> String {
            // `pin_git` strips every inherited `GIT_*` variable and pins the
            // config, so a neighbour test's scoped `GIT_WORK_TREE` cannot
            // redirect these commands away from the fixture.
            let mut command = std::process::Command::new("git");
            command
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=f@example.invalid",
                ])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(repo);
            crate::test_support::pin_git(&mut command);
            let output = command.output_locked().expect("spawn git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        // The donor must also be "fresh": its latest generation has to match
        // the working tree file for file, so the two indexed paths the fixture
        // leaves off disk exist here, and each payload row carries the hash
        // and payload identity a real build of that file stamps.
        for path in ["src/callee.rs", "src/island.rs"] {
            std::fs::write(repo.join(path), "pub fn placeholder() {}\n").expect("write source");
        }
        git(&["add", "src"]);
        git(&["commit", "-m", "fixture"]);
        let head = git(&["rev-parse", "HEAD"]);
        let scanned = devmap_extract::scan_tree(repo).expect("scan fixture tree");
        let hashes: std::collections::BTreeMap<&str, u64> =
            scanned.file_hashes().into_iter().collect();
        let (grammar, analyzer) = devmap_extract::cache::current_payload_identity("rust");
        let conn = rusqlite::Connection::open(map_path(repo)).expect("open fixture db");
        for (id, path) in (1i64..).zip(["src/caller.rs", "src/callee.rs", "src/island.rs"]) {
            let hash = *hashes.get(path).expect("fixture file scanned");
            conn.execute(
                "UPDATE file_payloads SET content_hash = ?2, grammar_version = ?3,
                    analyzer_version = ?4 WHERE payload_id = ?1",
                (id, hash as i64, &grammar, &analyzer),
            )
            .expect("stamp payload identity");
        }
        conn.execute("UPDATE generations SET head_sha = ?1", [&head])
            .expect("stamp generation head");
        crate::test_support::stamp_current_resolver_epoch(&conn);
        conn.execute("UPDATE build_history SET head_sha = ?1", [&head])
            .expect("stamp build history head");
        conn.close().expect("close fixture db");
        head
    }

    /// ADV: a fixture's git commands must not follow a neighbour test's scoped
    /// `GIT_WORK_TREE` (the hermetic `git_in` contract). `commit_and_stamp_head`
    /// spawns git without `pin_git`, so it reads the neighbour's work tree and
    /// `git add src` stages nothing of the fixture's.
    /// ADV: the `git_repo` fixture must not follow a neighbour test's scoped
    /// `GIT_WORK_TREE` either. With the variable set and no `GIT_DIR`, a raw
    /// `git init` fails outright.
    #[test]
    fn adv_git_repo_fixture_does_not_follow_a_neighbours_work_tree() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        let neighbour = tempfile::tempdir().unwrap();
        let _env = bind_env(&serial).set("GIT_WORK_TREE", neighbour.path());
        let repo = git_repo();
        assert!(
            repo.path().join(".git").is_dir(),
            "the fixture is its own repository"
        );
        assert!(
            !neighbour.path().join(".git").exists(),
            "nothing was initialised in the neighbour's work tree"
        );
    }

    #[test]
    fn adv_commit_and_stamp_head_does_not_follow_a_neighbours_work_tree() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        let neighbour = tempfile::tempdir().unwrap();
        let fixture = repo_with_one_generation();
        let _env = bind_env(&serial).set("GIT_WORK_TREE", neighbour.path());
        let head = commit_and_stamp_head(fixture.path());
        assert_eq!(head.len(), 40, "{head}");
    }

    /// Puts an empty, fully migrated map database at `repo`'s store path.
    ///
    /// Creating the schema is the dominant write of a seeded fixture (about
    /// 2 MiB of pages per database), and the property tests in
    /// `insights::entity_collision` seed one per party per generated case: 484
    /// MiB for a single test, enough to trip the suite's write watchdog. The
    /// schema does not depend on the repository, so it is created once per test
    /// process and each fixture gets a clone of that file (`fs::copy` clones on
    /// APFS, and is a plain copy elsewhere; neither re-runs the migrations).
    fn install_empty_fixture_store(repo: &Path) {
        close_fixture_store(open_empty_fixture_store(repo));
    }

    /// [`install_empty_fixture_store`], left open for more fixture rows and
    /// with the journal off: close it with [`close_fixture_store`].
    ///
    /// The clone is a WAL store, and in WAL every commit writes its pages twice,
    /// once as frames and again at the checkpoint: one transaction of a seeded
    /// file's rows wrote about 620 KiB. The copy has just dirtied every page of
    /// the file, so with the journal off those pages are rewritten in the page
    /// cache before they reach the disk and only pages the rows add are new.
    /// A fixture needs no crash safety.
    fn open_empty_fixture_store(repo: &Path) -> rusqlite::Connection {
        static TEMPLATE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let template = TEMPLATE.get_or_init(|| {
            let dir = crate::test_support::env::hermetic::root().join("devmap-store-template");
            std::fs::create_dir_all(&dir).expect("mkdir store template");
            // Unique per process, so two test binaries never share one file.
            let path = dir.join(format!("{}.sqlite", std::process::id()));
            drop(Store::open(&path).expect("store opens and creates its schema"));
            for sidecar in ["-wal", "-shm"] {
                let mut name = path.clone().into_os_string();
                name.push(sidecar);
                assert!(
                    !Path::new(&name).exists(),
                    "the template must be a single checkpointed file"
                );
            }
            path
        });
        let db = map_path(repo);
        std::fs::create_dir_all(db.parent().expect("db parent")).expect("mkdir codeintel");
        std::fs::copy(template, &db).expect("clone the template store");
        let conn = rusqlite::Connection::open(&db).expect("open the cloned store");
        // No fsync either: a sync cleans the pages, and the next write to one
        // is counted as a fresh block.
        conn.pragma_update(None, "synchronous", "OFF")
            .expect("turn the fixture's syncs off");
        let mode: String = conn
            .query_row("PRAGMA journal_mode = OFF", [], |row| row.get(0))
            .expect("turn the fixture's journal off");
        assert_eq!(mode, "off");
        // `pending_state.epoch` is the store's identity, minted by `randomblob`
        // when the schema is created: a clone must not share its template's, or
        // two fixtures would acknowledge each other's claims. Same minting.
        let changed = conn
            .execute(
                "UPDATE pending_state SET epoch = lower(hex(randomblob(16))) WHERE singleton = 1",
                [],
            )
            .expect("give the clone its own identity");
        assert_eq!(changed, 1, "the template store has one identity row");
        conn
    }

    /// Puts a fixture store back in WAL, the mode the real store keeps, and
    /// closes it.
    fn close_fixture_store(conn: rusqlite::Connection) {
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .expect("put the fixture back in WAL");
        assert_eq!(mode, "wal");
        conn.close().expect("close the cloned store");
    }

    /// Adversarial review of `install_empty_fixture_store` (W5-L3). A store
    /// that one test writes to must not reach the template or a sibling clone.
    #[test]
    fn fixture_store_clones_do_not_share_writes() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        install_empty_fixture_store(a.path());
        install_empty_fixture_store(b.path());
        let (db_a, db_b) = (map_path(a.path()), map_path(b.path()));
        let conn = rusqlite::Connection::open(&db_a).unwrap();
        conn.execute(
            "INSERT INTO paths (id, path) VALUES (1, 'only-in-a.rs')",
            [],
        )
        .unwrap();
        drop(conn);
        let count = |db: &Path| -> i64 {
            rusqlite::Connection::open(db)
                .unwrap()
                .query_row("SELECT COUNT(*) FROM paths", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(count(&db_a), 1);
        assert_eq!(count(&db_b), 0, "a sibling clone saw another test's write");
        let c = tempfile::tempdir().unwrap();
        install_empty_fixture_store(c.path());
        assert_eq!(
            count(&map_path(c.path())),
            0,
            "the template was written through"
        );
        assert_ne!(
            std::fs::metadata(&db_a).unwrap().len(),
            0,
            "the clone is a real file"
        );
    }

    /// Each fixture store should be its own store: `pending_state.epoch` is the
    /// store identity ("a claim from one store must not acknowledge another's
    /// identically named path"), minted by `randomblob` at migration time. A
    /// clone of one template gives every fixture the SAME epoch, so a test
    /// that seeds two parties cannot tell them apart by identity.
    ///
    /// FAILS on the lane (known break, low severity: nothing in GitPulse reads
    /// the epoch of a fixture store today).
    #[test]
    fn fixture_stores_have_distinct_store_identities() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        install_empty_fixture_store(a.path());
        install_empty_fixture_store(b.path());
        let epoch = |repo: &Path| -> String {
            rusqlite::Connection::open(map_path(repo))
                .unwrap()
                .query_row(
                    "SELECT epoch FROM pending_state WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_ne!(
            epoch(a.path()),
            epoch(b.path()),
            "two fixtures share one store epoch"
        );
    }

    /// One indexed symbol for [`seed_file_symbols`]: `(name, qualified_name,
    /// kind, first_line, last_line)`, lines 1-based and inclusive.
    pub(crate) type SeedSymbol<'a> = (&'a str, &'a str, &'a str, u32, u32);

    /// Gives a repository whose HEAD already holds `text` at `file` a one-file
    /// map generation at `head_sha`, with the given symbols.
    ///
    /// GitPulse cannot write generations (the `parse` feature is off), so the
    /// rows go in by SQL exactly as [`repo_with_one_generation`] does. The
    /// content hash is the real `devmap_extract::source_identity` of `text`, which
    /// is what lets `symbols_for_file` convert byte spans to lines. Spans are
    /// derived from the line numbers: they start at the first line's first byte
    /// and end on the last line's last byte before its newline.
    pub(crate) fn seed_file_symbols(
        repo: &Path,
        head_sha: &str,
        file: &str,
        text: &str,
        symbols: &[SeedSymbol<'_>],
    ) {
        let mut line_starts = vec![0usize];
        line_starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        let line_end = |line: u32| {
            line_starts
                .get(line as usize)
                .map_or(text.len(), |next| next - 1)
        };
        let line_start = |line: u32| line_starts[(line - 1) as usize];

        let mut db = open_empty_fixture_store(repo);
        let conn = db.transaction().expect("begin fixture rows");
        conn.execute("INSERT INTO paths (id, path) VALUES (1, ?1)", [file])
            .expect("insert path");
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                head_sha,
                r#"{"total_files":1,"total_symbols":0,"total_edges":0,
                    "dead_symbols":[],"communities":[],"status":"Ok",
                    "unresolved_calls":0}"#,
                repo.to_string_lossy().as_ref(),
            ),
        )
        .expect("insert generation");
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (1, 1, ?1, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
            [devmap_extract::source_identity(text) as i64],
        )
        .expect("insert file payload");
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (1, 1, 1, NULL)",
            [],
        )
        .expect("insert file row");
        for (ordinal, (name, qualified, kind, first, last)) in symbols.iter().enumerate() {
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, 1)",
                (
                    ordinal as i64,
                    name,
                    qualified,
                    kind,
                    line_start(*first) as i64,
                    line_end(*last) as i64,
                ),
            )
            .expect("insert node");
        }
        conn.execute(
            "INSERT INTO build_history
               (generation_id, built_at, head_sha, files, symbols, edges,
                dead_confident, dead_ambiguous, parse_failed, languages_covered,
                build_ms, db_bytes)
             VALUES (1, 0.0, ?1, 1, ?2, 0, 0, 0, 0, 1, NULL, 0)",
            (head_sha, symbols.len() as i64),
        )
        .expect("insert build history");
        conn.commit().expect("commit fixture rows");
        close_fixture_store(db);
    }

    /// Depth and confidence reach the affected-tests walk: the test file is two
    /// hops from `probe_island` over a 0.9 and a 0.3 edge.
    #[test]
    fn affected_tests_walk_honours_depth_and_min_confidence() {
        let repo = repo_with_one_generation();
        let conn = rusqlite::Connection::open(map_path(repo.path())).unwrap();
        conn.execute(
            "UPDATE paths SET path = 'tests/probe_test.rs' WHERE id = 1",
            [],
        )
        .unwrap();
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (1, 2, 3, 'probe_callee', 'probe_island', 'Calls', 0.3, 1, NULL)",
            [],
        )
        .unwrap();
        drop(conn);
        let store = Store::open_read_only(map_path(repo.path())).unwrap();
        let targets = vec!["probe_island".to_owned()];
        let found = |min_confidence: f32, depth: usize| {
            affected_tests_from_store(&store, None, &targets, 2000, min_confidence, depth)
                .tests
                .items
                .len()
        };
        assert_eq!(found(0.0, 1), 0, "one hop does not reach the test file");
        assert_eq!(found(0.0, 2), 1, "two hops do");
        assert_eq!(found(0.5, 2), 0, "the 0.3 edge is below min_confidence");
    }

    /* ── Finding 1: a refusal must not render as an answer ────────────────── */

    #[test]
    fn affected_test_aggregation_keeps_budget_omissions_and_refusals() {
        let repo = repo_with_one_generation();
        let conn = rusqlite::Connection::open(map_path(repo.path())).unwrap();
        conn.execute(
            "UPDATE paths SET path = 'tests/probe_test.rs' WHERE id = 1",
            [],
        )
        .unwrap();
        drop(conn);
        let store = Store::open_read_only(map_path(repo.path())).unwrap();
        let targets = vec!["probe_callee".to_owned()];
        let raw = StoreQueryEngine::new(&store)
            .affected_tests(&targets, 0, 0.0, 10)
            .unwrap();
        assert!(raw.tests.truncated);
        assert_eq!(raw.tests.total, 1);
        assert!(raw.blast_radius.layers.truncated);
        let report = affected_tests_from_store(&store, None, &targets, 0, 0.0, 10);
        assert_eq!(report.tests.total, 1);
        assert_eq!(report.tests.shown, 0);
        assert!(report.tests.truncated);
        assert_eq!(
            report.blast_radius.layers.total,
            raw.blast_radius.layers.total
        );
        assert!(report.blast_radius.layers.truncated);
        assert!(report.fail_closed);
        assert!(report.fail_closed_reason.is_some());

        let empty = Store::open_in_memory().unwrap();
        let refused = affected_tests_from_store(&empty, None, &targets, 2000, 0.0, 10);
        assert!(!refused.tests.available);
        assert!(!refused.blast_radius.layers.available);
        assert!(refused.fail_closed);
    }

    #[test]
    fn zero_depth_affected_results_keep_the_limit_and_fail_closed() {
        let repo = repo_with_one_generation();
        let conn = rusqlite::Connection::open(map_path(repo.path())).unwrap();
        conn.execute(
            "UPDATE paths SET path = 'tests/probe_test.rs' WHERE id = 1",
            [],
        )
        .unwrap();
        drop(conn);
        let store = Store::open_read_only(map_path(repo.path())).unwrap();
        let report =
            affected_tests_from_store(&store, None, &["probe_callee".into()], 2000, 0.0, 0);
        assert!(report.tests.available);
        assert!(report.tests.items.is_empty());
        assert!(report.blast_radius.layers.items.is_empty());
        assert!(report
            .tests
            .walk_incomplete
            .as_deref()
            .unwrap()
            .contains("depth 0"));
        assert!(report.fail_closed);
        assert!(report
            .fail_closed_reason
            .as_deref()
            .unwrap()
            .contains("depth 0"));
    }

    #[test]
    fn affected_test_batches_share_budget_and_disclose_overlap() {
        let repo = repo_with_one_generation();
        let conn = rusqlite::Connection::open(map_path(repo.path())).unwrap();
        conn.execute(
            "UPDATE paths SET path = 'tests/probe_test.rs' WHERE id = 1",
            [],
        )
        .unwrap();
        drop(conn);
        let store = Store::open_read_only(map_path(repo.path())).unwrap();
        let targets = vec!["probe_callee".to_owned(); MAX_NEIGHBOR_TARGETS + 1];
        let report = affected_tests_from_store(&store, None, &targets, 100, 0.0, 10);
        let engine = StoreQueryEngine::new(&store);
        let mut expected_shown = 0;
        let mut tokens = 0;
        for chunk in targets.chunks(MAX_NEIGHBOR_TARGETS) {
            let part = engine.affected_tests(chunk, 50, 0.0, 10).unwrap();
            tokens += part.tests.tokens_used + part.blast_radius.layers.tokens_used;
            expected_shown += part.tests.shown;
        }
        assert!(tokens <= 100);
        assert_eq!(report.tests.shown, expected_shown);
        assert_eq!(report.tests.total, 2);
        assert!(report
            .tests
            .walk_incomplete
            .as_deref()
            .unwrap()
            .contains("count occurrences"));
        assert!(report.blast_radius.layers.walk_incomplete.is_some());
        assert!(report.fail_closed);
    }

    #[test]
    fn affected_response_merge_keeps_independent_failure_metadata() {
        let mut first = CodeintelResponse::ok(vec![1], 2, 1, true);
        first.walk_incomplete = Some("parse loss".into());
        first.source_freshness = SourceFreshness::verified(true, 1);
        let mut second = CodeintelResponse::unavailable("index unavailable");
        second.walk_incomplete = Some("depth capped".into());
        second.source_freshness = SourceFreshness::verified(false, 1);
        let mut combined = Some(first);
        append_affected_response(&mut combined, second);
        let result = combined.unwrap();
        assert!(!result.available);
        assert_eq!(result.reason.as_deref(), Some("index unavailable"));
        assert_eq!(result.total, 2);
        assert_eq!(result.shown, 1);
        assert!(result.truncated);
        assert_eq!(result.source_freshness.fresh, Some(false));
        let reason = result.walk_incomplete.unwrap();
        assert!(reason.contains("parse loss") && reason.contains("depth capped"));
    }

    #[test]
    fn qualification_fold_collapses_numeric_walk_variants() {
        let coverage = "28637 of 69195 unresolved attribution site(s) have no indexed target after excluding 40548 known builtin, runtime-global, and external-import site(s); these repository-wide counts are not specific to this target, so this answer may omit callers or dependencies";
        let mut folded = None;
        for i in 0..25u32 {
            let unrecorded = 700 + i * 500;
            append_affected_reason(
                &mut folded,
                Some(format!(
                    "the walk did not complete: stopped at depth 10, {unrecorded} traversed edges unrecorded; the result is a lower bound, not the full blast radius; {coverage}"
                )),
            );
        }
        let text = folded.expect("folded");
        assert!(
            text.len() < 1200,
            "folded walk_incomplete stayed huge: {} chars",
            text.len()
        );
        assert_eq!(text.matches("repository-wide counts").count(), 1);
        assert_eq!(text.matches("the walk did not complete").count(), 1);
        assert!(text.contains("25 seeds"), "{text}");
        assert!(text.contains('\u{2013}'), "{text}");
    }

    #[test]
    fn qualification_fold_keeps_merging_a_prior_summary() {
        let coverage = "these repository-wide counts are not specific to this target";
        let mut folded = None;
        for i in 0..10u32 {
            append_affected_reason(
                &mut folded,
                Some(format!(
                    "the walk did not complete: stopped at depth 10, {} traversed edges unrecorded; {coverage}",
                    100 + i
                )),
            );
        }
        append_affected_reason(
            &mut folded,
            Some(format!(
                "the walk did not complete: stopped at depth 10, 5000 traversed edges unrecorded; {coverage}"
            )),
        );
        let text = folded.expect("folded");
        assert!(text.contains("11 seeds"), "{text}");
        assert!(text.contains("5000") || text.contains('\u{2013}'), "{text}");
        assert_eq!(text.matches("repository-wide counts").count(), 1);
    }

    #[test]
    fn qualification_fold_does_not_suffix_identical_copies() {
        let mut folded = None;
        for _ in 0..179 {
            append_affected_reason(
                &mut folded,
                Some("repository-wide counts are not specific to this target".into()),
            );
        }
        let text = folded.expect("folded");
        assert_eq!(
            text,
            "repository-wide counts are not specific to this target"
        );
        assert!(!text.contains("seeds"));
    }

    #[test]
    fn qualification_fold_counts_similar_suffix_weight() {
        let mut folded = None;
        append_affected_reason(
            &mut folded,
            Some("overflow 9007199254740993 traversed".into()),
        );
        append_affected_reason(
            &mut folded,
            Some("overflow 9007199254740994 traversed".into()),
        );
        append_affected_reason(
            &mut folded,
            Some("overflow 9007199254740995 traversed".into()),
        );
        let text = folded.expect("folded");
        assert!(text.contains("3 similar"), "{text}");
        assert!(!text.contains('\u{2013}'), "{text}");
    }

    #[test]
    fn qualification_fold_never_exceeds_a_budget_smaller_than_the_omit_suffix() {
        let parts = (0..20u8)
            .map(|i| format!("unique{}", (b'A' + i) as char))
            .collect::<Vec<_>>();
        let text = fold_qualification_reason(parts, 25).expect("folded");
        assert!(
            text.chars().count() <= 25,
            "fold exceeded budget: {} chars ({text:?})",
            text.chars().count()
        );
    }

    #[test]
    fn qualification_fold_keeps_prior_seed_weight() {
        let text = fold_qualification_reason(
            ["depth capped".into(), "depth capped (10 seeds)".into()],
            720,
        )
        .expect("folded");
        assert!(text.contains("10 seeds"), "{text}");
        assert_eq!(text.matches("depth capped").count(), 1, "{text}");
    }

    #[test]
    fn qualification_fold_does_not_double_a_summary() {
        let coverage = "these repository-wide counts are not specific to this target";
        let mut folded = None;
        for i in 0..8u32 {
            append_affected_reason(
                &mut folded,
                Some(format!(
                    "the walk did not complete: stopped at depth 10, {} traversed edges unrecorded; {coverage}",
                    80 + i
                )),
            );
        }
        let first = folded.clone().expect("folded");
        assert!(first.contains("8 seeds"), "{first}");
        append_affected_reason(&mut folded, Some(first.clone()));
        let twice = folded.expect("twice");
        assert_eq!(twice, first);
        assert!(twice.contains("8 seeds"), "{twice}");
        assert!(!twice.contains("16 seeds"), "{twice}");
    }

    #[test]
    fn clip_text_cuts_on_a_unicode_scalar_boundary() {
        let text = clip_text(&format!("😀{}", "x".repeat(20)), 3);
        assert!(text.chars().count() <= 3);
        assert!(text.starts_with('😀'), "{text}");
        assert!(text.ends_with('…'), "{text}");
    }

    #[test]
    fn layered_many_caps_fanout_and_reports_omitted_seeds() {
        let targets: Vec<String> = (0..MAX_NEIGHBOR_TARGETS + 4)
            .map(|i| format!("f{i}.ts"))
            .collect();
        let out = impact_layered_many("/tmp/not-a-repo", &targets, Some(50));
        assert_eq!(out.len(), targets.len());
        let omitted = out
            .iter()
            .filter(|item| item.reason.as_deref() == Some(FANOUT_OMITTED_REASON))
            .count();
        assert_eq!(
            omitted,
            4,
            "{:?}",
            out.iter().map(|i| &i.reason).collect::<Vec<_>>()
        );
        for item in &out[MAX_NEIGHBOR_TARGETS..] {
            assert_eq!(item.reason.as_deref(), Some(FANOUT_OMITTED_REASON));
            assert!(
                item.blast_radius.unmatched_targets.is_empty(),
                "{:?}",
                item.blast_radius.unmatched_targets
            );
        }
    }

    #[test]
    fn cancelled_layered_many_does_not_mark_seeds_unmatched() {
        let cancel = Cancel::new();
        cancel.cancel();
        let out = impact_layered_many_with_cancel(
            "/tmp/not-a-repo",
            &["a.ts".into(), "b.ts".into()],
            Some(50),
            Some(cancel),
        );
        assert_eq!(out.len(), 2);
        for item in &out {
            assert!(!item.available);
            assert_eq!(item.reason.as_deref(), Some(QUERY_CANCELLED_REASON));
            assert!(
                item.blast_radius.unmatched_targets.is_empty(),
                "{:?}",
                item.blast_radius.unmatched_targets
            );
            assert_eq!(item.blast_radius.seeds.len(), 1);
        }
    }

    #[test]
    fn from_engine_folds_concatenated_walk_incomplete() {
        let store = Store::open_in_memory().unwrap();
        let coverage = "28637 of 69195 unresolved attribution site(s) have no indexed target after excluding 40548 known builtin, runtime-global, and external-import site(s); these repository-wide counts are not specific to this target, so this answer may omit callers or dependencies";
        let blob = (0..25u32)
            .map(|i| {
                let unrecorded = 700 + i * 500;
                format!(
                    "the walk did not complete: stopped at depth 10, {unrecorded} traversed edges unrecorded; the result is a lower bound, not the full blast radius; {coverage}"
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let mut response = StoreQueryEngine::new(&store)
            .impact(Request {
                query: "missing".into(),
                token_budget: 2000,
                min_confidence: 0.0,
                max_depth: 3,
            })
            .unwrap();
        response.walk_incomplete = Some(blob);
        let mapped = from_engine(response, |edge| edge.source_symbol);
        let text = mapped.walk_incomplete.expect("folded");
        assert!(
            text.len() < 1200,
            "from_engine left walk_incomplete huge: {} chars",
            text.len()
        );
        assert_eq!(text.matches("repository-wide counts").count(), 1);
        assert!(text.contains("25 seeds"), "{text}");
    }

    #[test]
    fn unavailable_answers_preserve_coverage_and_resolution_metadata() {
        let store = Store::open_in_memory().unwrap();
        let mut response = StoreQueryEngine::new(&store)
            .impact(Request {
                query: "missing".into(),
                token_budget: 2000,
                min_confidence: 0.0,
                max_depth: 3,
            })
            .unwrap();
        response.walk_incomplete = Some("repository-wide attribution coverage is unknown".into());
        response.source_freshness = SourceFreshness::verified(false, 1);
        response.rungs = Some(RungHistogram {
            deterministic: 2,
            high: 1,
            speculative: 3,
            filtered_out: 4,
        });
        let mapped = from_engine(response, |edge| edge.source_symbol);
        assert!(!mapped.available);
        assert_eq!(mapped.source_freshness.fresh, Some(false));
        assert_eq!(
            mapped.walk_incomplete.as_deref(),
            Some("repository-wide attribution coverage is unknown")
        );
        assert_eq!(mapped.rungs.unwrap().filtered_out, 4);
    }

    /// `..` in `from_engine` dropped everything here, so a short dead list or a
    /// caller list read as whole.
    #[test]
    fn an_engine_answer_keeps_what_it_excluded_and_could_not_resolve() {
        let sent = serde_json::json!({
            "source_freshness": { "fresh": true, "generation_id": 1 },
            "items": ["a"],
            "shown": 1,
            "hidden": 0,
            "total": 1,
            "truncated": false,
            "tokens_used": 8,
            "resolution": "Available",
            "note": "a file and a symbol share this name",
            "dead_clusters": [{
                "cluster_id": 7,
                "members": ["src/a.rs::a", "src/a.rs::b"],
                "size": 2,
                "confidence": 0.5,
                "reason": "reached by nothing outside the component"
            }],
            "dead_clusters_truncated": 3,
            "dead_clusters_incomplete": "partial",
            "excluded": {
                "not_examined": 10,
                "exempt": 2,
                "languages": [{
                    "language": "rust",
                    "not_examined": 10,
                    "exempt": 2,
                    "by_reason": { "exported": 10, "entrypoint": 2 }
                }]
            },
            "unresolved_namesakes": {
                "generation_id": 1,
                "names": ["a"],
                "sites": [{
                    "source_file": "src/c.rs",
                    "source_symbol": "c",
                    "callee_name": "a",
                    "classification": "uninferred_receiver"
                }],
                "truncated": false
            }
        });
        let response: Response<String> =
            serde_json::from_value(sent.clone()).expect("an engine answer");
        let kept = serde_json::to_value(from_engine(response, |item| item)).expect("serializes");
        for field in [
            "note",
            "dead_clusters",
            "dead_clusters_truncated",
            "dead_clusters_incomplete",
            "excluded",
            "unresolved_namesakes",
        ] {
            assert_eq!(kept[field], sent[field], "{field} was dropped or changed");
        }

        let plain = serde_json::to_value(CodeintelResponse::ok(vec!["a"], 1, 1, false)).unwrap();
        for field in [
            "note",
            "dead_clusters",
            "dead_clusters_truncated",
            "excluded",
        ] {
            assert!(plain.get(field).is_none(), "{field} is sent when unset");
        }
    }

    /// The defect this whole module's honesty rests on.
    ///
    /// `dependencies` answers `Unavailable { reason }` for a path the map does
    /// not contain, and an ordinary empty `Available` response for a file that
    /// is indexed and genuinely depends on nothing. Both used to leave here as
    /// `available: true, reason: null, total: 0, items: []` — byte for byte
    /// identical — because every call site funnelled the engine's response
    /// through `CodeintelResponse::ok`, which hardcodes availability. This
    /// repository's own instructions tell an agent to check its blast radius
    /// before editing and to trust the result, so a typo'd or newly added
    /// symbol read as "nothing depends on this, safe to change".
    #[test]
    fn an_unresolvable_target_and_a_target_with_genuinely_no_edges_do_not_read_alike() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let island = dependencies(&root, "src/island.rs", None);
        let absent = dependencies(&root, "src/not/in/the/map.rs", None);

        assert!(
            island.available,
            "an indexed file with no edges is a completed lookup: {:?}",
            island.reason
        );
        assert_eq!(island.reason, None);
        assert_eq!(island.total, 0);
        assert!(island.items.is_empty());

        assert!(
            !absent.available,
            "a file the map does not contain must not report as a clean empty result"
        );
        let reason = absent.reason.clone().expect("a refusal states its reason");
        assert!(
            reason.contains("src/not/in/the/map.rs") && reason.contains("not indexed"),
            "the engine's own reason did not survive the boundary: {reason}"
        );
        assert_ne!(
            (island.available, island.reason),
            (absent.available, absent.reason),
            "a lookup that could not run is indistinguishable from one that ran and found nothing"
        );
    }

    /// Each engine refusal, on each surface that can produce one.
    ///
    /// The engine has four distinct ways to say "I could not answer that" and
    /// they arrive on three different surfaces. Enumerated rather than sampled,
    /// so a surface whose mapping regresses to `CodeintelResponse::ok` is not
    /// covered by nothing — and each reason is required to name what was asked,
    /// which is what proves the engine's own words came through rather than a
    /// generic refusal invented here.
    #[test]
    fn every_engine_refusal_reaches_the_caller_with_the_engine_s_own_reason() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let cases: Vec<(&str, bool, Option<String>, &str)> = vec![
            {
                let r = impact(&root, "no_such_symbol_12345", None);
                ("impact", r.available, r.reason, "no_such_symbol_12345")
            },
            {
                let r = dependencies(&root, "src/nowhere.rs", None);
                ("dependencies", r.available, r.reason, "src/nowhere.rs")
            },
            {
                let r = trace_between(&root, "probe_caller", "no_such_symbol_12345", None);
                (
                    "trace_between",
                    r.available,
                    r.reason,
                    "no_such_symbol_12345",
                )
            },
        ];
        for (surface, available, reason, needle) in cases {
            assert!(
                !available,
                "{surface} reported an unresolvable target as an answer"
            );
            let reason = reason.unwrap_or_else(|| panic!("{surface} refused without a reason"));
            assert!(
                reason.contains(needle),
                "{surface} refusal does not name what was asked: {reason}"
            );
        }
    }

    /// A resolvable target still answers, so the guard did not simply refuse
    /// everything.
    ///
    /// A fix that turned every response into `available: false` would satisfy
    /// the tests above and destroy the module. These are the same three
    /// surfaces on inputs the map can resolve.
    #[test]
    fn a_resolvable_target_still_answers_after_refusals_are_carried_through() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let blast = impact(&root, "probe_callee", None);
        assert!(blast.available, "impact refused: {:?}", blast.reason);
        assert_eq!(blast.total, 1, "the one caller in the fixture");
        assert_eq!(blast.items[0].source_symbol, "probe_caller");

        let deps = dependencies(&root, "src/caller.rs", None);
        assert!(deps.available, "dependencies refused: {:?}", deps.reason);
        assert_eq!(deps.total, 1);

        let path = trace_between(&root, "probe_caller", "probe_callee", None);
        assert!(path.available, "trace refused: {:?}", path.reason);
        assert_eq!(path.total, 1);
    }

    /// A blank query is a caller mistake, not a search that found nothing.
    ///
    /// The engine short-circuits a whitespace-only query to an empty
    /// *Available* response, which renders as "no symbol matches that" for a
    /// caller who asked nothing at all — the same collapse as an unresolvable
    /// target, arriving through a different door.
    #[test]
    fn a_blank_query_argument_is_refused_rather_than_answered_as_no_matches() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let blank = search(&root, "   ", None);
        assert!(
            !blank.available,
            "a blank query reported as a completed search"
        );
        assert!(blank
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("query")));

        let real = search(&root, "probe", None);
        assert!(real.available, "search refused: {:?}", real.reason);
        assert_eq!(real.total, 2, "both fixture symbols match the prefix");

        // The other three argument-taking surfaces, so a blank argument is not
        // reported as a fact about the repository on any of them.
        for (surface, available) in [
            ("impact", impact(&root, "  ", None).available),
            ("dependencies", dependencies(&root, "", None).available),
            (
                "trace_from",
                trace_between(&root, "", "probe_callee", None).available,
            ),
            (
                "trace_to",
                trace_between(&root, "probe_caller", " ", None).available,
            ),
        ] {
            assert!(!available, "{surface} answered a blank argument");
        }
    }

    /// A hit whose source could not be read must say so.
    ///
    /// `SymbolHit::source_unavailable_reason` is computed by the engine for
    /// exactly the case where the map names a file the working tree no longer
    /// has, and this module dropped it — so a hit whose source could not be
    /// read rendered as one whose source is genuinely empty. The fixture writes
    /// only one of its two files to disk, so both cases appear in a single
    /// response.
    #[test]
    fn a_hit_whose_source_could_not_be_read_says_so_instead_of_showing_a_blank_span() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let hits = search(&root, "probe", None);
        assert!(hits.available, "search refused: {:?}", hits.reason);

        let readable = hits
            .items
            .iter()
            .find(|hit| hit.file_path == "src/caller.rs")
            .expect("the file that exists on disk");
        assert_eq!(readable.source_unavailable_reason, None);
        assert_eq!(readable.source_span, CALLER_SOURCE);

        let missing = hits
            .items
            .iter()
            .find(|hit| hit.file_path == "src/callee.rs")
            .expect("the file that does not exist on disk");
        assert!(missing.source_span.is_empty());
        let reason = missing
            .source_unavailable_reason
            .as_deref()
            .expect("an unreadable source states why");
        assert!(
            reason.contains("src/callee.rs"),
            "the reason does not name the file it is about: {reason}"
        );
    }

    /// Symbols-in-file is the span read collision and entity-diff both need.
    /// Search already carries spans on hits, but nothing listed every symbol
    /// in one file — and nothing said when the generation was not the SHA
    /// the caller asked for.
    #[test]
    fn symbols_for_file_lists_spans_and_reports_a_head_sha_mismatch() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let matched = symbols_for_file(&root, "src/caller.rs", "fixture");
        assert!(matched.available, "{:?}", matched.reason);
        assert!(matched.head_matches, "fixture is the generation head_sha");
        assert_eq!(matched.generation_head_sha.as_deref(), Some("fixture"));
        assert_eq!(matched.items.len(), 1);
        assert_eq!(matched.items[0].symbol_name, "probe_caller");
        assert_eq!(matched.items[0].span_start_line, 1);
        assert!(
            matched.items[0].span_end_line >= 1,
            "expected a real line span, got {:?}",
            matched.items[0]
        );

        let mismatched = symbols_for_file(&root, "src/caller.rs", "deadbeefdeadbeef");
        assert!(mismatched.available, "mismatch is still a completed read");
        assert!(
            !mismatched.head_matches,
            "a different SHA must not claim head_matches"
        );
        let reason = mismatched.reason.expect("mismatch states why");
        assert!(
            reason.contains("deadbeefdeadbeef") && reason.contains("fixture"),
            "reason must name both SHAs: {reason}"
        );
        // Spans remain usable for display, but callers must check head_matches
        // before joining them to a working-tree diff.
        assert_eq!(mismatched.items.len(), 1);
    }

    #[test]
    fn symbols_for_file_blank_arguments_are_refused() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();
        assert!(!symbols_for_file(&root, "  ", "fixture").available);
        assert!(!symbols_for_file(&root, "src/caller.rs", "").available);
    }

    #[test]
    fn edited_source_is_withheld_without_losing_the_stored_hit() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();
        std::fs::write(repo.path().join("src/caller.rs"), "fn renamed() {}\n").unwrap();
        let hits = search(&root, "probe_caller", None);
        assert!(hits.available, "{:?}", hits.reason);
        let hit = hits
            .items
            .first()
            .expect("the indexed symbol remains visible");
        assert_eq!(hit.symbol_name, "probe_caller");
        assert!(hit.source_span.is_empty());
        assert!(hit
            .source_unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("changed")));
    }

    #[test]
    fn staleness_audit_query_envelopes_preserve_unknown_freshness() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_str().unwrap();
        let responses = [
            serde_json::to_value(search(root, "probe", None)).unwrap(),
            serde_json::to_value(dependencies(root, "src/caller.rs", None)).unwrap(),
            serde_json::to_value(impact(root, "probe_callee", None)).unwrap(),
            serde_json::to_value(trace_between(root, "probe_caller", "probe_callee", None))
                .unwrap(),
            serde_json::to_value(search(root, "missing", None)).unwrap(),
            serde_json::to_value(search(root, " ", None)).unwrap(),
        ];
        for response in responses {
            let freshness = response
                .get("source_freshness")
                .expect("query envelopes must carry source_freshness");
            assert!(
                freshness.is_object(),
                "source_freshness must be a structured object: {response}"
            );
            assert_eq!(
                freshness.get("fresh"),
                Some(&serde_json::Value::Null),
                "query availability does not verify source freshness: {response}"
            );
            assert!(
                freshness.get("reason").and_then(|v| v.as_str()).is_some(),
                "unverified freshness must carry a reason: {response}"
            );
        }
    }

    #[test]
    fn staleness_audit_adapter_preserves_each_engine_freshness_verdict() {
        let repo = repo_with_one_generation();
        let store = open_repo_map(repo.path().to_str().unwrap()).unwrap();
        let engine = StoreQueryEngine::new(&store);
        for verdict in [
            SourceFreshness::unverified("not checked"),
            SourceFreshness::verified(false, 1),
            SourceFreshness::verified(true, 1),
        ] {
            let mut response = engine
                .search(Request {
                    query: "probe_caller".into(),
                    token_budget: 2000,
                    min_confidence: 0.0,
                    max_depth: 1,
                })
                .unwrap();
            response.source_freshness = verdict.clone();
            let mapped = from_engine(response, |hit| hit.symbol_name);
            assert_eq!(mapped.source_freshness, verdict);
            assert_eq!(mapped.items, vec!["probe_caller"]);
        }
        let missing = git_repo();
        let unavailable = status(missing.path().to_str().unwrap());
        assert!(!unavailable.available);
        assert_eq!(unavailable.is_fresh, None);
        assert_eq!(unavailable.pending_count, None);
        assert!(unavailable.freshness_reason.is_some());
    }

    #[test]
    fn staleness_audit_budgeted_source_reports_omitted_bytes() {
        let repo = repo_with_one_generation();
        let response = serde_json::to_value(search(
            repo.path().to_str().unwrap(),
            "probe_caller",
            Some(80),
        ))
        .unwrap();
        assert_eq!(response["shown"], 1);
        let hit = &response["items"][0];
        assert_eq!(hit["source_unavailable_reason"], serde_json::Value::Null);
        assert_eq!(
            hit["source_span"].as_str().unwrap().len()
                + hit["source_span_omitted_bytes"]
                    .as_u64()
                    .expect("budget omission must be preserved") as usize,
            CALLER_SOURCE.len()
        );
    }

    pub(crate) fn freshness_audit_matching_source_fixture() -> tempfile::TempDir {
        let repo = repo_with_one_generation();
        let conn = rusqlite::Connection::open(map_path(repo.path())).unwrap();
        conn.execute("DELETE FROM file_rows WHERE file_id <> 1", [])
            .unwrap();
        repo
    }

    /// Restamps every payload with the identity this build computes, and every
    /// generation with its resolver epoch, so the fixture describes a store the
    /// current analyzer and resolver wrote.
    pub(crate) fn stamp_current_payload_identity(repo: &std::path::Path) {
        let (grammar, analyzer) = devmap_extract::cache::current_payload_identity("rust");
        let conn = rusqlite::Connection::open(map_path(repo)).unwrap();
        conn.execute(
            "UPDATE file_payloads SET grammar_version = ?1, analyzer_version = ?2",
            (&grammar, &analyzer),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);
    }

    #[test]
    fn freshness_audit_matching_bytes_do_not_certify_an_obsolete_analyzer() {
        // The fixture's payloads carry `v1` stamps no analyzer ever wrote.
        // Matching source bytes must not carry them to `is_fresh`.
        let repo = freshness_audit_matching_source_fixture();
        let response = status(repo.path().to_str().unwrap());
        assert_eq!(response.source_freshness, Some(true), "{response:?}");
        assert_eq!(response.analyzer_freshness, Some(false));
        assert_eq!(response.is_fresh, Some(false));
        assert!(response
            .freshness_reason
            .unwrap()
            .contains("stored extraction payload is obsolete"));
    }

    /// GitPulse links devmap without the parsing frontend. Until the vendored
    /// store could compute a payload identity in that configuration, no store
    /// was ever fresh here: analyzer freshness was always unverified, so
    /// `is_fresh` could not be true even for a store the current analyzer
    /// had just written.
    #[test]
    fn freshness_audit_a_current_analyzer_identity_is_certified_without_grammars() {
        let repo = freshness_audit_matching_source_fixture();
        stamp_current_payload_identity(repo.path());
        let response = status(repo.path().to_str().unwrap());
        assert_eq!(response.source_freshness, Some(true), "{response:?}");
        assert_eq!(response.analyzer_freshness, Some(true), "{response:?}");
        assert_eq!(response.is_fresh, Some(true), "{response:?}");
    }

    #[test]
    fn freshness_audit_pending_and_absent_generation_are_unverified() {
        let repo = freshness_audit_matching_source_fixture();
        let store = Store::open(map_path(repo.path())).unwrap();
        store
            .enqueue_pending_paths(&["src/caller.rs".to_string()])
            .unwrap();
        let response = status(repo.path().to_str().unwrap());
        assert_eq!(response.source_freshness, None);
        assert_eq!(response.analyzer_freshness, None);
        assert_eq!(response.is_fresh, Some(false));
        assert!(response.freshness_reason.unwrap().contains("pending"));
        let empty = status(git_repo().path().to_str().unwrap());
        assert_eq!(empty.source_freshness, None);
        assert_eq!(empty.analyzer_freshness, None);
        assert!(!empty.available);
    }

    #[test]
    fn freshness_audit_repeated_edits_additions_and_deletions_never_look_current() {
        let repo = freshness_audit_matching_source_fixture();
        let root = repo.path().to_str().unwrap();
        let path = repo.path().join("src/caller.rs");
        for iteration in 0..100 {
            std::fs::write(&path, format!("fn changed_{iteration}() {{}}\n")).unwrap();
            assert_eq!(status(root).source_freshness, Some(false));
            std::fs::write(&path, CALLER_SOURCE).unwrap();
            assert_eq!(status(root).source_freshness, Some(true));
            let new_path = repo.path().join("src/additional.rs");
            std::fs::write(&new_path, "fn added() {}\n").unwrap();
            assert_eq!(status(root).source_freshness, Some(false));
            std::fs::remove_file(new_path).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(status(root).source_freshness, Some(false));
            std::fs::write(&path, CALLER_SOURCE).unwrap();
            let current = status(root);
            assert_eq!(current.source_freshness, Some(true));
            assert_eq!(current.analyzer_freshness, Some(false));
            assert_eq!(current.is_fresh, Some(false));
        }
    }

    #[test]
    fn freshness_audit_parser_uncertainty_cannot_hide_missing_source_files() {
        let repo = repo_with_one_generation();
        let response = status(repo.path().to_str().unwrap());
        assert_eq!(response.is_fresh, Some(false));
        assert!(response.freshness_reason.as_deref().is_some_and(|reason| reason.contains("source tree differs")),
            "the fixture has missing source files, but parser uncertainty hid the source check: {response:?}");
    }

    #[test]
    fn staleness_audit_status_preserves_the_stores_degraded_reason() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_str().unwrap();
        let response = serde_json::to_value(status(root)).unwrap();
        assert_eq!(response["available"], true, "stale navigation stays usable");
        assert_eq!(response.get("is_fresh"), Some(&serde_json::json!(false)));
        assert!(
            response["freshness_reason"]
                .as_str()
                .is_some_and(|s| s.contains("analyzer")),
            "fixture analyzer identity cannot be certified by the embedded reader: {response}"
        );
        assert_eq!(response.get("pending_count"), Some(&serde_json::json!(0)));
    }

    #[test]
    fn staleness_audit_failed_status_cannot_authorize_test_selection() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_str().unwrap();
        let conn = rusqlite::Connection::open(map_path(repo.path())).unwrap();
        conn.execute(
            "INSERT INTO generation_coverage_gaps (generation_id, gap, path, reason)
            VALUES (1, 'parse_failed', 'src/caller.rs', X'FF')",
            [],
        )
        .unwrap();
        drop(conn);
        let store = open_repo_map(root).unwrap();
        let error = store
            .status("")
            .expect_err("corrupt status evidence must fail");
        assert!(error.to_string().contains("Invalid column type"), "{error}");
        let selected = affected_tests(
            root,
            &["probe_callee".to_string()],
            None,
            WalkBounds::default(),
        );
        assert!(
            selected.fail_closed,
            "status read failed but selection was authorized: {selected:?}"
        );
        assert!(
            !selected.tests.available,
            "unverified test selection must be unavailable"
        );
        assert!(
            selected
                .fail_closed_reason
                .as_deref()
                .is_some_and(|s| s.contains("Invalid column type")),
            "the actual status failure must be preserved: {selected:?}"
        );
    }

    /* ── Finding 2: the repository path is an argument, not a fact ────────── */

    /// No entry point may answer about a repository it did not validate.
    ///
    /// `repo_path` is documented as an absolute path to a git repository, and
    /// nothing checked. `""` joined to the map path yields a *relative* path,
    /// which the filesystem resolves against the server process's own working
    /// directory — so an empty argument read whatever repository the process
    /// happened to be started in, and `"../elsewhere"` reached out of the one
    /// the caller named. Both are cross-repository reads driven purely by an
    /// argument.
    ///
    /// The map is built inside a directory that is deliberately *not* a git
    /// repository: before this gate every surface answered from it, so a
    /// refusal here cannot be produced by the map simply being absent.
    #[test]
    fn no_entry_point_answers_from_a_repository_path_it_did_not_validate() {
        let not_a_repo = tempfile::TempDir::new().expect("tempdir");
        drop(open_fixture_store(not_a_repo.path()));
        let unvalidated = not_a_repo.path().to_string_lossy().to_string();

        for (label, root, expected) in [
            ("empty", "", "Invalid repository path"),
            ("relative", "some/relative/repo", "must be absolute"),
            ("parent-relative", "../sibling", "must be absolute"),
            ("not a git repository", &unvalidated, "Not a Git repository"),
        ] {
            let stat = status(root);
            assert!(!stat.available, "status answered for {label} repo_path");
            let reason = stat.reason.unwrap_or_else(|| panic!("{label}: no reason"));
            assert!(
                reason.contains(expected),
                "{label}: refusal blames the wrong thing: {reason}"
            );
            assert!(
                !reason.contains("devmap.sqlite"),
                "{label}: refused for a missing map rather than for the path: {reason}"
            );
            assert!(
                stat.db_path.is_empty(),
                "{label}: reported a map path built from a path we refused: {}",
                stat.db_path
            );

            // Each surface is reduced to `(name, available, reason)` at the
            // call site rather than collected first: `search` and
            // `dead_symbols` answer over symbols while `impact`,
            // `dependencies` and `trace_between` answer over edges, so the
            // responses have no common type until the generic is dropped.
            let probes: Vec<(&str, bool, Option<String>)> = vec![
                {
                    let r = search(root, "probe", None);
                    ("search", r.available, r.reason)
                },
                {
                    let r = impact(root, "probe_callee", None);
                    ("impact", r.available, r.reason)
                },
                {
                    let r = dependencies(root, "src/caller.rs", None);
                    ("dependencies", r.available, r.reason)
                },
                {
                    let r = dead_symbols(root, None);
                    ("dead_symbols", r.available, r.reason)
                },
                {
                    let r = trace_between(root, "probe_caller", "probe_callee", None);
                    ("trace_between", r.available, r.reason)
                },
                {
                    let r = symbols_for_file(root, "src/caller.rs", "abc");
                    ("symbols_for_file", r.available, r.reason)
                },
            ];
            let refused: Vec<&str> = probes
                .into_iter()
                .filter_map(|(name, available, reason)| {
                    let refused = !available && reason.is_some_and(|r| r.contains(expected));
                    (!refused).then_some(name)
                })
                .collect();
            assert!(
                refused.is_empty(),
                "{label}: these surfaces did not refuse the path: {refused:?}"
            );
        }
    }

    /* ── Finding 3: counting without materializing what is counted ────────── */

    /// The fast counts must equal the rows they stand in for.
    ///
    /// `status` used to call `latest_file_hashes()` and `latest_edges(0.0)` and
    /// throw both result sets away through `.len()`, materializing the whole
    /// edge table — every edge as four owned strings — to learn one integer, on
    /// a call that runs on every `gitpulse_status` and every `gitpulse_insights`.
    /// The replacement counts in SQL, so the contract is that it counts the same
    /// thing: asserted against the row-returning queries themselves rather than
    /// against numbers written down here.
    #[test]
    fn status_counts_agree_with_the_rows_they_stand_in_for() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let stat = status(&root);
        assert!(stat.available, "status refused: {:?}", stat.reason);
        assert_eq!(stat.generation_id, Some(1));

        let store = Store::open(map_path(repo.path())).expect("open fixture store");
        let files = store.latest_file_hashes().expect("file hashes").len() as u32;
        let edges = store.latest_edges(0.0).expect("edges").len() as u32;
        assert_eq!(stat.total_files, Some(files), "file count drifted");
        assert_eq!(stat.total_edges, Some(edges), "edge count drifted");
        assert_eq!(
            stat.total_symbols,
            Some(2),
            "total_symbols was hardcoded None, so the hook renderer's \
             'N symbols across M files' always said zero"
        );
    }

    /// A generation can match the tree and still not hold every file. `status`
    /// read these counts from the store and dropped them.
    #[test]
    fn status_counts_the_files_the_index_could_not_read() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();

        let clean = status(&root);
        let none = clean.coverage_gaps.expect("a read generation has counts");
        assert_eq!(none, CodeintelCoverageGaps::from(&CoverageGaps::default()));
        assert_eq!(clean.quarantined_count, Some(0));

        let conn = rusqlite::Connection::open(map_path(repo.path())).expect("open fixture db");
        // More rows than the store lists by path, so a count of the listing
        // would come out short.
        let failed = devmap_store::COVERAGE_GAP_SAMPLE + 1;
        for n in 0..failed {
            conn.execute(
                "INSERT INTO generation_coverage_gaps (generation_id, gap, path, reason)
                 VALUES (1, 'parse_failed', ?1, 'syntax')",
                [format!("src/broken_{n}.rs")],
            )
            .expect("insert parse failure");
        }
        for gap in [
            devmap_store::GAP_OVER_LIMIT,
            devmap_store::GAP_DISCOVERY_REFUSED,
        ] {
            conn.execute(
                "INSERT INTO generation_coverage_gaps (generation_id, gap, path, reason)
                 VALUES (1, ?1, 'src/other.rs', 'why')",
                [gap],
            )
            .expect("insert gap");
        }
        conn.execute(
            "INSERT INTO pending_paths (path, queued_at, attempts) VALUES ('src/stuck.rs', 0.0, ?1)",
            [i64::from(devmap_store::MAX_PENDING_ATTEMPTS)],
        )
        .expect("insert quarantined path");
        conn.close().expect("close fixture db");

        let stat = status(&root);
        assert_eq!(
            stat.coverage_gaps,
            Some(CodeintelCoverageGaps {
                parse_failed: failed,
                over_limit: 1,
                discovery_refused: 1,
                ..none
            })
        );
        assert_eq!(stat.quarantined_count, Some(1));

        let unread = status("/no/such/repo");
        assert_eq!(unread.coverage_gaps, None, "nothing read is not no gaps");
        assert_eq!(unread.quarantined_count, None);
    }

    /// The file count falls back rather than attributing another build's number.
    ///
    /// `build_history` is where devmap records how many files a generation held,
    /// written inside that generation's own transaction — but history rows are
    /// retained 500 deep while generations are pruned to 2, and a database
    /// migrated up from before the table existed carries generations with no
    /// history row at all. Taking the newest row unconditionally would report
    /// some other build's file count as this one's.
    #[test]
    fn a_generation_whose_history_row_is_missing_still_counts_its_own_files() {
        let repo = repo_with_one_generation();
        let root = repo.path().to_string_lossy().to_string();
        let expected = status(&root).total_files;

        let conn = rusqlite::Connection::open(map_path(repo.path())).expect("open fixture db");
        conn.execute("DELETE FROM build_history", [])
            .expect("drop history");
        // A row describing a generation that is not the latest: taken at face
        // value it would report 9,999 files for a three-file generation.
        conn.execute(
            "INSERT INTO build_history
               (generation_id, built_at, head_sha, files, symbols, edges,
                dead_confident, dead_ambiguous, parse_failed, languages_covered,
                build_ms, db_bytes)
             VALUES (2, 1.0, 'other', 9999, 9999, 9999, 0, 0, 0, 1, NULL, 0)",
            [],
        )
        .expect("insert foreign history row");
        conn.close().expect("close fixture db");

        assert_eq!(
            status(&root).total_files,
            expected,
            "a history row for another generation was reported as this one's file count"
        );
    }

    /// Pending paths make the map stale: affected_tests must fail closed
    /// rather than hand CI a partial test list wearing a complete badge.
    ///
    /// Uses a minimal generation row only — the richer `repo_with_one_generation`
    /// fixture inserts into `generation_files`, which is a view on current
    /// schemas and is out of scope to rewrite here.
    #[test]
    fn affected_tests_fail_closed_when_the_map_has_pending_paths() {
        let dir = git_repo();
        let root = dir.path().to_string_lossy().to_string();
        let store = open_fixture_store(dir.path());
        let db = map_path(dir.path());
        drop(store);

        let conn = rusqlite::Connection::open(&db).expect("open fixture db");
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, 'fixture', '{}', ?1)",
            [&root],
        )
        .expect("insert generation");
        conn.close().expect("close");

        let store = Store::open(&db).expect("reopen store");
        store
            .enqueue_pending_paths(&["src/new_file.rs".into()])
            .expect("enqueue pending");
        drop(store);

        let report = affected_tests(
            &root,
            &["src/caller.rs".into()],
            None,
            WalkBounds::default(),
        );
        assert!(
            report.fail_closed,
            "a stale map must not produce a trusted affected-tests list"
        );
        let reason = report
            .fail_closed_reason
            .expect("stale map states why it failed closed");
        assert!(
            reason.contains("stale") && reason.contains("pending"),
            "reason must name staleness, got {reason}"
        );
        assert!(
            report.tests.items.is_empty(),
            "must not return test paths from a stale map"
        );
    }

    /// Threads in this process, from the kernel's own count.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn process_thread_count() -> usize {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: an all-zero `proc_taskinfo` is a valid value (plain integers).
            let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
            // SAFETY: `info` is live and `size` is its exact size; the call
            // writes at most `size` bytes into it.
            let written = unsafe {
                libc::proc_pidinfo(
                    libc::getpid(),
                    libc::PROC_PIDTASKINFO,
                    0,
                    (&mut info as *mut libc::proc_taskinfo).cast(),
                    size,
                )
            };
            assert_eq!(written, size, "proc_pidinfo did not fill proc_taskinfo");
            info.pti_threadnum as usize
        }
        #[cfg(target_os = "linux")]
        {
            std::fs::read_dir("/proc/self/task")
                .expect("read /proc/self/task")
                .count()
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_thousand_instantly_finished_queries_leave_no_threads_behind() {
        // Warm the shared timer so its one long-lived thread is in the baseline.
        drop(begin_cancellable_query(None));
        let baseline = process_thread_count();
        for i in 0..1000 {
            let token = format!("thread-count-{i}");
            let cancel = begin_cancellable_query(Some(&token));
            assert!(!cancel.is_cancelled());
            finish_cancellable_query(Some(&token));
        }
        let after = process_thread_count();
        // Other tests start and stop threads concurrently, so allow a constant
        // of slack; a thread per query would add ~1000.
        assert!(
            after <= baseline + 50,
            "thread count grew from {baseline} to {after} after 1000 fast queries"
        );
    }

    fn local_timer() -> std::sync::Arc<DeadlineTimer> {
        std::sync::Arc::new(DeadlineTimer::start().expect("start timer"))
    }

    fn begin_on(
        timer: &std::sync::Arc<DeadlineTimer>,
        token: Option<&str>,
        deadline: std::time::Duration,
    ) -> Cancel {
        begin_cancellable_query_with(token, deadline, || Ok(std::sync::Arc::clone(timer)))
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let limit = std::time::Instant::now()
            + crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5));
        while !done() {
            assert!(std::time::Instant::now() < limit, "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    const SHORT: std::time::Duration = std::time::Duration::from_millis(60);
    const LONG: std::time::Duration = std::time::Duration::from_secs(3600);

    #[test]
    fn a_query_still_running_at_the_deadline_sees_cancel_tripped() {
        let timer = local_timer();
        let cancel = begin_on(&timer, None, SHORT);
        wait_until("deadline trips the flag", || cancel.is_cancelled());
        assert_eq!(timer.pending(), 0, "a fired deadline must leave the heap");
    }

    #[test]
    fn a_failed_registration_is_logged_and_returns_a_tripped_cancel() {
        // Warm the shared timer so a concurrent test cannot restart it (and
        // clear the degraded record) between the failure and the assertion.
        shared_timer().expect("shared timer");
        let cancel = begin_cancellable_query_with(Some("refused-token"), LONG, || {
            Err("simulated thread exhaustion".to_string())
        });
        assert!(
            cancel.is_cancelled(),
            "a query whose deadline could not be registered must not run untimed"
        );
        assert!(
            !cancel_query("refused-token"),
            "a refused query must not be left registered"
        );
        assert!(
            crate::supervisor::degraded()
                .iter()
                .any(|d| d.subsystem == DEADLINE_SUBSYSTEM),
            "the refusal must be recorded as a degraded subsystem"
        );
    }

    #[test]
    fn an_unrepresentable_deadline_fails_closed() {
        let timer = local_timer();
        let cancel = begin_on(&timer, None, std::time::Duration::MAX);
        assert!(cancel.is_cancelled());
        assert_eq!(timer.pending(), 0);
    }

    #[test]
    fn deadlines_fire_in_deadline_order_not_registration_order() {
        let timer = local_timer();
        let long_a = begin_on(&timer, None, LONG);
        let mid = begin_on(&timer, None, std::time::Duration::from_millis(200));
        let short = begin_on(&timer, None, SHORT);
        let long_b = begin_on(&timer, None, LONG);
        wait_until("short deadline", || short.is_cancelled());
        wait_until("mid deadline", || mid.is_cancelled());
        assert!(!long_a.is_cancelled() && !long_b.is_cancelled());
        assert_eq!(timer.pending(), 2, "only the two long deadlines remain");
    }

    #[test]
    fn an_earlier_registration_wakes_a_timer_waiting_on_a_later_one() {
        let timer = local_timer();
        let long = begin_on(&timer, None, LONG);
        // The worker is now parked on the one-hour deadline; a short one
        // registered afterwards must still fire on time.
        std::thread::sleep(std::time::Duration::from_millis(30));
        let short = begin_on(&timer, None, SHORT);
        wait_until("short deadline behind a long one", || short.is_cancelled());
        assert!(!long.is_cancelled());
    }

    #[test]
    fn concurrent_registrations_all_fire_and_all_withdraw_cleanly() {
        let timer = local_timer();
        let threads = 8;
        let per_thread = 200;
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let timer = std::sync::Arc::clone(&timer);
                std::thread::spawn(move || {
                    let mut kept = Vec::new();
                    for i in 0..per_thread {
                        if i % 2 == 0 {
                            kept.push(begin_on(&timer, None, SHORT));
                        } else {
                            let token = format!("concurrent-{t}-{i}");
                            let cancel = begin_on(&timer, Some(&token), LONG);
                            finish_cancellable_query(Some(&token));
                            assert!(!cancel.is_cancelled());
                        }
                    }
                    kept
                })
            })
            .collect();
        let kept: Vec<Cancel> = handles
            .into_iter()
            .flat_map(|h| h.join().expect("registering thread"))
            .collect();
        assert_eq!(kept.len(), threads * per_thread / 2);
        wait_until("every short deadline fires", || {
            kept.iter().all(Cancel::is_cancelled)
        });
        assert_eq!(timer.pending(), 0, "withdrawn and fired entries are gone");
    }

    #[test]
    fn finishing_a_query_withdraws_its_deadline() {
        let timer = local_timer();
        let _cancel = begin_on(&timer, Some("finish-withdraws"), LONG);
        assert_eq!(timer.pending(), 1);
        finish_cancellable_query(Some("finish-withdraws"));
        assert_eq!(timer.pending(), 0);
    }

    #[test]
    fn dismissing_a_query_trips_it_and_withdraws_its_deadline() {
        let timer = local_timer();
        let cancel = begin_on(&timer, Some("dismiss-withdraws"), LONG);
        assert!(cancel_query("dismiss-withdraws"));
        assert!(cancel.is_cancelled());
        assert_eq!(timer.pending(), 0);
    }

    #[test]
    fn finishing_after_the_deadline_already_fired_is_harmless() {
        let timer = local_timer();
        let cancel = begin_on(&timer, Some("fired-then-finished"), SHORT);
        wait_until("deadline fires", || cancel.is_cancelled());
        finish_cancellable_query(Some("fired-then-finished"));
        finish_cancellable_query(Some("fired-then-finished"));
        assert!(!cancel_query("fired-then-finished"));
        assert_eq!(timer.pending(), 0);
    }

    #[test]
    fn a_reused_token_keeps_the_earlier_querys_deadline() {
        let timer = local_timer();
        let first = begin_on(&timer, Some("reused-token"), SHORT);
        let second = begin_on(&timer, Some("reused-token"), LONG);
        // The registry now names the second query; the first still has its
        // deadline and must not run untimed.
        wait_until("first query's deadline", || first.is_cancelled());
        assert!(!second.is_cancelled());
        finish_cancellable_query(Some("reused-token"));
        // The second's entry is not withdrawn: the token no longer says which
        // of the two queries finished. It expires on its own deadline.
        assert_eq!(timer.pending(), 1, "the second's deadline stays in force");
    }

    #[test]
    fn finishing_an_earlier_query_does_not_untime_a_later_one_on_the_same_token() {
        let timer = local_timer();
        let _first = begin_on(&timer, Some("shared-token"), LONG);
        let second = begin_on(&timer, Some("shared-token"), SHORT);
        // The first query finishes while the second is still running.
        finish_cancellable_query(Some("shared-token"));
        wait_until("the second query keeps its deadline", || {
            second.is_cancelled()
        });
    }

    #[test]
    fn vendored_devmap_store_csr_format_is_wired_and_compatible() {
        let csr_path = devmap_csr_path("/tmp/example-repo");
        assert!(csr_path.to_string_lossy().ends_with("devmap.sqlite.csr"));

        let edges = std::sync::Arc::new(vec![
            devmap_store::StoredEdge {
                source_file: "src/a.rs".to_string(),
                target_file: "src/b.rs".to_string(),
                source_symbol: "caller".to_string(),
                target_symbol: "callee".to_string(),
                edge_kind: "Calls".to_string(),
                confidence: 1.0,
                resolution: Some("SameFile".to_string()),
            },
            devmap_store::StoredEdge {
                source_file: "src/b.rs".to_string(),
                target_file: "src/c.rs".to_string(),
                source_symbol: "callee".to_string(),
                target_symbol: "leaf".to_string(),
                edge_kind: "Calls".to_string(),
                confidence: 0.9,
                resolution: Some("ImportScoped".to_string()),
            },
        ]);
        let index = devmap_store::GenerationEdges::build(edges, None).expect("build edge index");
        let reader = index.to_csr_reader().expect("materialize CSR reader");
        assert_eq!(reader.node_count(), 3);
        assert_eq!(reader.edge_count(), 2);

        let caller_rank = index.symbol_rank("caller").expect("caller rank");
        let leaf_rank = index.symbol_rank("leaf").expect("leaf rank");
        let reach = reader.bfs_reachability(caller_rank, 2);
        assert!(reach.contains(&leaf_rank));
    }

    /// Two-commit trusted anchor repo + stacked worktree with `delta.sqlite`
    /// additions (`src/delta_caller.rs`, `tests/delta_test.rs`) and optional
    /// tombstones, shared by `blast` and `suspects` stacked-overlay tests.
    pub(crate) fn stacked_regress_fixture() -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        String,
        String,
        crate::devmap::cli::TestBinaryBinding,
    ) {
        let devmap = crate::test_support::bind_real_devmap();
        let sandbox = tempfile::tempdir().expect("sandbox");
        let anchor = sandbox.path().join("anchor");
        std::fs::create_dir_all(anchor.join("src")).unwrap();
        std::fs::create_dir_all(anchor.join("tests")).unwrap();
        let lib_v1 = "pub fn target_fn(x: i32) -> i32 {\n    x + 1\n}\n";
        let lib_v2 = "pub fn target_fn(x: i32) -> i32 {\n    x + 42\n}\n";
        let base_caller_src =
            "use crate::lib::target_fn;\npub fn base_caller() -> i32 {\n    target_fn(1)\n}\n";
        let base_test_src = "use crate::base_caller::base_caller;\n#[test]\nfn base_smoke() {\n    assert_eq!(base_caller(), 2);\n}\n";

        std::fs::write(anchor.join("src/lib.rs"), lib_v1).unwrap();
        std::fs::write(anchor.join("src/base_caller.rs"), base_caller_src).unwrap();
        std::fs::write(anchor.join("tests/base_test.rs"), base_test_src).unwrap();

        let git = |cwd: &Path, args: &[&str]| -> String {
            let mut command = std::process::Command::new("git");
            command
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=f@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(cwd);
            crate::test_support::pin_git(&mut command);
            let output = command.output_locked().expect("spawn git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };

        git(&anchor, &["init", "-q", "-b", "main"]);
        git(&anchor, &["add", "."]);
        git(&anchor, &["commit", "-q", "-m", "initial"]);
        let c1 = git(&anchor, &["rev-parse", "HEAD"]);

        std::fs::write(anchor.join("src/lib.rs"), lib_v2).unwrap();
        git(&anchor, &["add", "src/lib.rs"]);
        git(&anchor, &["commit", "-q", "-m", "change target_fn"]);
        let c2 = git(&anchor, &["rev-parse", "HEAD"]);
        crate::test_support::trust_repo(&anchor);

        let canon_anchor = anchor.canonicalize().unwrap();
        let store = open_fixture_store(&anchor);
        store.bind_repo_root(&canon_anchor).unwrap();
        drop(store);

        let conn = rusqlite::Connection::open(map_path(&anchor)).unwrap();
        let files: [(&str, &str, &str, &str); 3] = [
            ("src/lib.rs", "target_fn", "src/lib.rs::target_fn", lib_v2),
            (
                "src/base_caller.rs",
                "base_caller",
                "src/base_caller.rs::base_caller",
                base_caller_src,
            ),
            (
                "tests/base_test.rs",
                "base_smoke",
                "tests/base_test.rs::base_smoke",
                base_test_src,
            ),
        ];
        for (id, (path, _, _, _)) in (1i64..).zip(files) {
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
                .unwrap();
        }
        let analysis = r#"{"total_files":3,"total_symbols":3,"total_edges":2,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#;
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (&c2, analysis, canon_anchor.to_string_lossy().as_ref()),
        )
        .unwrap();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        crate::test_support::stamp_current_resolver_epoch(&conn);
        for (id, (path, sym, qname, src)) in (1i64..).zip(files) {
            let content_hash = devmap_extract::source_identity(src) as i64;
            let span_end = src.len() as i64;
            let engine_json =
                serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
                    grammar: "rust".to_string(),
                    grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
                })
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": path,
                "language": "rust",
                "content_hash": content_hash as u64,
                "parse_outcome": "Clean",
                "symbols": [{
                    "name": sym,
                    "qualified_name": qname,
                    "kind": "Function",
                    "span": { "start_byte": 0, "end_byte": span_end as usize },
                    "is_exported": true
                }],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
                (
                    id,
                    content_hash,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
                (id, sym, qname, span_end),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
                (id << 24, sym, qname, path),
            )
            .unwrap();
        }
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (0, 2, 1, 'src/base_caller.rs::base_caller', 'src/lib.rs::target_fn', 'Calls', 0.95, 1, NULL),
                    (1, 3, 2, 'tests/base_test.rs::base_smoke', 'src/base_caller.rs::base_caller', 'Calls', 0.95, 1, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO build_history
               (generation_id, built_at, head_sha, files, symbols, edges,
                dead_confident, dead_ambiguous, parse_failed, languages_covered,
                build_ms, db_bytes)
             VALUES (1, 0.0, ?1, 3, 3, 2, 0, 0, 0, 1, NULL, 0)",
            [&c2],
        )
        .unwrap();
        drop(conn);

        let _csr = open_repo_csr_graph(canon_anchor.to_str().unwrap()).unwrap();

        let lane = sandbox.path().join("lane");
        git(
            &anchor,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                lane.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&lane);
        provision_worktree_devmap_stacked(&canon_anchor, &lane).unwrap();

        std::fs::write(
            lane.join("src/delta_caller.rs"),
            "use crate::lib::target_fn;\npub fn delta_symptom() -> i32 {\n    target_fn(7)\n}\n",
        )
        .unwrap();
        std::fs::write(
            lane.join("tests/delta_test.rs"),
            "use crate::lib::target_fn;\n#[test]\nfn test_delta_target() {\n    assert_eq!(target_fn(1), 43);\n}\n",
        )
        .unwrap();
        sync_worktree_overlay(lane.to_str().unwrap()).unwrap();

        (sandbox, anchor, lane, c1, c2, devmap)
    }
}
