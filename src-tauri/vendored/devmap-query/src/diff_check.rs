//! Range-level breaking-change check over a single `devmap-store` session.
//!
//! Evaluates every changed eligible source file in `<since>..<head>` inside one
//! store session (avoiding per-file process startup and any 16-file fan-out cap),
//! classifying `Removed`, `SignatureChanged`, and `Changed` symbols that have
//! confident callers (`broken_callers`), plus API route `shape_mismatches` and
//! `missing_in_handler` fields.
//!
//! Fails closed on degraded states: any changed eligible source file exceeding
//! [`devmap_extract::MAX_SOURCE_BYTES`], failing to parse, unreadable, or
//! missing from the index records a structured [`DiffCheckDegraded`] diagnostic
//! and sets `complete = false`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use devmap_extract::languages::{liveness_unit_for_language, LivenessUnit};
#[cfg(feature = "parse")]
use devmap_extract::model::{ExtractedSymbol, ParseOutcome};
use devmap_extract::subprocess::{git, run_bounded, Bounds, Captured};
use devmap_store::Store;
use serde::{Deserialize, Serialize};

use crate::api_routes::{route_map, shape_check_over, ScanBudget};
use crate::cancel::Cancel;
use crate::engine::{
    graph_core_for_stacked_cancellable, graph_core_for_store_cancellable,
    PREVIEW_CALLER_MIN_CONFIDENCE,
};
use crate::honesty::{HonestyCategory, HonestyCaveat};
#[cfg(feature = "parse")]
use crate::model::PreviewChange;
use crate::model::{CompletenessReport, CompositeCompleteness, PreviewCaller, SourceFreshness};
use crate::stacked::StackedStore;

/// Kind of breaking change reported by [`diff_check_store`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffCheckFindingKind {
    BreakingSymbolRemoved,
    BreakingSignatureChanged,
    ApiShapeMismatch,
}

impl DiffCheckFindingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BreakingSymbolRemoved => "breaking_symbol_removed",
            Self::BreakingSignatureChanged => "breaking_signature_changed",
            Self::ApiShapeMismatch => "api_shape_mismatch",
        }
    }
}

/// One breaking-change finding in `<since>..<head>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffCheckFinding {
    pub kind: DiffCheckFindingKind,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verb: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken_callers: Vec<PreviewCaller>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_in_handler: Vec<String>,
}

/// Structured degraded diagnostic; non-empty means `complete == false` and callers
/// must fail closed rather than treating the pull request as clean.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffCheckDegraded {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub reason: String,
}

/// Options controlling [`diff_check_store`].
#[derive(Clone)]
pub struct DiffCheckOptions {
    /// Post-image commit/revision. When `None`, defaults to the store's indexed
    /// `head_sha` (or `HEAD` if unavailable).
    pub head: Option<String>,
    /// Minimum caller edge confidence for `broken_callers`.
    pub min_confidence: f32,
    /// File count cap for route consumer scanning.
    pub max_route_files: usize,
    /// Per-file byte cap for route consumer scanning.
    pub max_route_file_bytes: u64,
    /// Cooperative cancellation token checked before each file and during route scans.
    pub cancel: Cancel,
}

impl Default for DiffCheckOptions {
    fn default() -> Self {
        Self {
            head: None,
            min_confidence: PREVIEW_CALLER_MIN_CONFIDENCE,
            max_route_files: 5_000,
            max_route_file_bytes: 1 << 20,
            cancel: Cancel::new(),
        }
    }
}

/// Canonical JSON report for `devmap diff-check --since <base> --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffCheckReport {
    #[serde(default)]
    pub index_state: crate::model::IndexState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<crate::model::RecoveryAction>,
    #[serde(flatten)]
    pub completeness: CompositeCompleteness,
    pub change: String,
    pub base_sha: String,
    pub head_sha: String,
    pub complete: bool,
    pub cancelled: bool,
    pub files_total: usize,
    pub files_checked: usize,
    pub files_skipped_non_source: usize,
    pub findings: Vec<DiffCheckFinding>,
    pub degraded: Vec<DiffCheckDegraded>,
}

impl CompletenessReport for DiffCheckReport {
    fn completeness(&self) -> &CompositeCompleteness {
        &self.completeness
    }

    fn completeness_mut(&mut self) -> &mut CompositeCompleteness {
        &mut self.completeness
    }
}

fn diff_check_completeness(
    degraded: &[DiffCheckDegraded],
    source_freshness: SourceFreshness,
) -> CompositeCompleteness {
    let mut completeness = CompositeCompleteness {
        truncated: false,
        source_freshness,
        ..CompositeCompleteness::default()
    };
    for deg in degraded {
        let category = match deg.code.as_str() {
            "parse_failed" | "parse_partial" | "parse_fallback" | "parse_unavailable" => {
                HonestyCategory::ParseFailure
            }
            _ => HonestyCategory::CoverageGap,
        };
        let message = match &deg.path {
            Some(path) => format!("[{}] ({path}): {}", deg.code, deg.reason),
            None => format!("[{}]: {}", deg.code, deg.reason),
        };
        completeness.push_caveat(HonestyCaveat::coverage_gap(category, None, message));
    }
    completeness
}

impl DiffCheckReport {
    /// Construct an unbuilt report when no persisted generation exists in the store.
    pub fn unbuilt(since: &str, recovery: crate::model::RecoveryAction) -> Self {
        let degraded = vec![DiffCheckDegraded {
            code: "unbuilt".to_string(),
            path: None,
            reason: "no persisted generation is available; run `devmap build --manifest` first"
                .to_string(),
        }];
        let completeness = diff_check_completeness(&degraded, SourceFreshness::default());
        Self {
            index_state: crate::model::IndexState::Unbuilt,
            recovery_action: Some(recovery),
            completeness,
            change: format!("{since}..HEAD"),
            base_sha: String::new(),
            head_sha: String::new(),
            complete: false,
            cancelled: false,
            files_total: 0,
            files_checked: 0,
            files_skipped_non_source: 0,
            findings: Vec::new(),
            degraded,
        }
    }
}

/// Eligibility rule for diff-check source files (matches Waylode's
/// `preview_path_eligible`: indexable source, non-fixture, non-data).
pub fn is_diff_check_eligible(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    if norm.trim().is_empty() {
        return false;
    }
    if !devmap_extract::is_indexable_source(&norm) {
        return false;
    }
    if devmap_extract::wiring::is_fixture_path(&norm) {
        return false;
    }
    let lang = devmap_extract::detect_language(Path::new(&norm));
    !matches!(liveness_unit_for_language(lang), LivenessUnit::Data)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed { old_path: String },
}

#[derive(Debug, Clone)]
struct ChangedEntry {
    path: String,
    kind: FileChangeKind,
}

fn validate_rev(rev: &str, label: &str) -> Result<String> {
    let trimmed = rev.trim();
    if trimmed.is_empty() {
        anyhow::bail!("{label} revision cannot be empty");
    }
    if trimmed.starts_with('-') {
        anyhow::bail!("{label} revision {trimmed:?} must not start with '-'");
    }
    if trimmed.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        anyhow::bail!("{label} revision contains control characters");
    }
    Ok(trimmed.to_string())
}

/// Bounds for the git calls a range check makes. A rev-parse or a name-status
/// listing that does not answer in this time, or answers with more than this
/// many bytes, is an error rather than a partial change set.
const GIT_BOUNDS: Bounds = Bounds {
    deadline: Duration::from_secs(60),
    stdout_cap: 32 * 1024 * 1024,
    stderr_cap: 64 * 1024,
};

/// Run git in `root` through the kernel's bounded runner. A spawn failure, a
/// missed deadline or a capped stdout is an `Err`; a non-zero exit is returned
/// for the caller to judge, as `run_bounded` does.
fn run_git(root: &Path, args: &[&str], bounds: Bounds) -> Result<Captured> {
    let mut command = git(root, args.iter().copied())
        .map_err(|e| anyhow::anyhow!("git {args:?} in {}: {e}", root.display()))?;
    let out = run_bounded(&mut command, bounds)
        .map_err(|e| anyhow::anyhow!("git {args:?} in {}: {e}", root.display()))?;
    if out.stdout_truncated {
        anyhow::bail!(
            "git {args:?} in {} produced more than {} bytes; the answer would be incomplete",
            root.display(),
            bounds.stdout_cap
        );
    }
    Ok(out)
}

fn git_rev_parse(root: &Path, rev: &str) -> Result<String> {
    let rev = validate_rev(rev, "git")?;
    let spec = format!("{rev}^{{commit}}");
    let out = run_git(
        root,
        &["rev-parse", "--verify", "--quiet", &spec],
        GIT_BOUNDS,
    )?;
    if !out.status.success() {
        anyhow::bail!(
            "git rev-parse {rev} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_changed_files(root: &Path, base_sha: &str, head_sha: &str) -> Result<Vec<ChangedEntry>> {
    let range = format!("{base_sha}..{head_sha}");
    let out = run_git(
        root,
        &[
            "diff",
            "--name-status",
            "--find-renames",
            "-z",
            &range,
            "--",
        ],
        GIT_BOUNDS,
    )?;
    if !out.status.success() {
        anyhow::bail!(
            "git diff {range} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let tokens: Vec<&[u8]> = out
        .stdout
        .split(|&b| b == 0)
        .filter(|tok| !tok.is_empty())
        .collect();
    let mut entries = Vec::new();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let status = String::from_utf8_lossy(tokens[idx]);
        idx += 1;
        let code = status.as_bytes().first().copied().unwrap_or(b'M');
        match code {
            b'R' | b'C' => {
                if idx + 1 >= tokens.len() {
                    break;
                }
                let old_path = String::from_utf8_lossy(tokens[idx]).into_owned();
                let new_path = String::from_utf8_lossy(tokens[idx + 1]).into_owned();
                idx += 2;
                let kind = if code == b'R' {
                    FileChangeKind::Renamed { old_path }
                } else {
                    FileChangeKind::Added
                };
                entries.push(ChangedEntry {
                    path: new_path,
                    kind,
                });
            }
            b'A' => {
                if idx >= tokens.len() {
                    break;
                }
                let path = String::from_utf8_lossy(tokens[idx]).into_owned();
                idx += 1;
                entries.push(ChangedEntry {
                    path,
                    kind: FileChangeKind::Added,
                });
            }
            b'D' => {
                if idx >= tokens.len() {
                    break;
                }
                let path = String::from_utf8_lossy(tokens[idx]).into_owned();
                idx += 1;
                entries.push(ChangedEntry {
                    path,
                    kind: FileChangeKind::Deleted,
                });
            }
            _ => {
                if idx >= tokens.len() {
                    break;
                }
                let path = String::from_utf8_lossy(tokens[idx]).into_owned();
                idx += 1;
                entries.push(ChangedEntry {
                    path,
                    kind: FileChangeKind::Modified,
                });
            }
        }
    }
    Ok(entries)
}

enum BlobRead {
    Content(String),
    TooLarge { bytes: u64 },
    Unreadable(String),
}

fn git_read_blob(root: &Path, rev: &str, rel_path: &str) -> BlobRead {
    let spec = format!("{rev}:{rel_path}");
    let size_out = run_git(root, &["cat-file", "-s", &spec], GIT_BOUNDS);
    match size_out {
        Ok(out) if out.status.success() => {
            if let Ok(bytes) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>() {
                if bytes > devmap_extract::MAX_SOURCE_BYTES {
                    return BlobRead::TooLarge { bytes };
                }
            }
        }
        Ok(out) => {
            return BlobRead::Unreadable(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Err(err) => return BlobRead::Unreadable(err.to_string()),
    }

    // One byte past the source ceiling is enough to know the blob is too
    // large; a cut there sets `stdout_truncated`, which is read as too large,
    // never as content.
    let blob_bounds = Bounds {
        stdout_cap: usize::try_from(devmap_extract::MAX_SOURCE_BYTES)
            .unwrap_or(usize::MAX)
            .saturating_add(1),
        ..GIT_BOUNDS
    };
    let mut command = match git(root, ["cat-file", "-p", spec.as_str()]) {
        Ok(command) => command,
        Err(err) => return BlobRead::Unreadable(err.to_string()),
    };
    let out = run_bounded(&mut command, blob_bounds);
    match out {
        Ok(out) if out.status.success() => {
            if out.stdout_truncated || out.stdout.len() as u64 > devmap_extract::MAX_SOURCE_BYTES {
                return BlobRead::TooLarge {
                    bytes: out.stdout.len() as u64,
                };
            }
            match String::from_utf8(out.stdout) {
                Ok(text) => BlobRead::Content(text),
                Err(_) => BlobRead::Unreadable("blob is not valid UTF-8".to_string()),
            }
        }
        Ok(out) => BlobRead::Unreadable(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(err) => BlobRead::Unreadable(err.to_string()),
    }
}

#[derive(Clone, Copy)]
enum DiffCheckSource<'a> {
    Plain(&'a Store),
    Stacked(&'a StackedStore),
}

impl<'a> DiffCheckSource<'a> {
    fn indexed_head(self, root: &Path) -> Result<Option<String>> {
        match self {
            Self::Plain(store) => Ok(store.latest_generation_head_sha()?),
            Self::Stacked(_) => Ok(git_rev_parse(root, "HEAD").ok()),
        }
    }

    fn has_extraction_for_path(self, rel_path: &str) -> Result<bool> {
        match self {
            Self::Plain(store) => Ok(store.latest_extraction_for_path(rel_path)?.is_some()),
            Self::Stacked(stacked) => Ok(stacked.latest_extraction_for_path(rel_path)?.is_some()),
        }
    }

    #[cfg(feature = "parse")]
    fn callers_page(
        self,
        targets: &[String],
        exclude_file: &str,
        min_confidence: f32,
        cancel: &Cancel,
    ) -> Result<Option<devmap_store::CallersPage>> {
        match self {
            Self::Plain(store) => Ok(store.callers_page(targets, exclude_file, min_confidence)?),
            Self::Stacked(stacked) => {
                stacked.callers_page(targets, exclude_file, min_confidence, cancel)
            }
        }
    }

    fn graph_core(self, cancel: &Cancel) -> Result<serde_json::Value> {
        match self {
            Self::Plain(store) => graph_core_for_store_cancellable(store, cancel),
            Self::Stacked(stacked) => graph_core_for_stacked_cancellable(stacked, cancel),
        }
    }

    #[cfg(feature = "parse")]
    #[allow(clippy::too_many_arguments)]
    fn collect_removed_symbol_callers(
        self,
        generation: Option<u32>,
        removed_without_edges: &[(&ExtractedSymbol, String)],
        path: &str,
        old_path: &str,
        exclude_file: &str,
        min_confidence: f32,
        callers_by_target: &mut BTreeMap<String, Vec<PreviewCaller>>,
    ) -> Result<()> {
        if removed_without_edges.is_empty() {
            return Ok(());
        }
        match self {
            Self::Plain(store) => {
                if let Some(gen_id) = generation {
                    let bare_names: Vec<String> = removed_without_edges
                        .iter()
                        .map(|(_, name)| name.clone())
                        .collect();
                    if let Some(unresolved_map) =
                        store.unresolved_sites_naming(gen_id, &bare_names, 32)?
                    {
                        for (sym, bare_name) in removed_without_edges {
                            if let Some((sites, _truncated)) = unresolved_map.get(bare_name) {
                                for site in sites {
                                    if site.source_file == path || site.source_file == old_path {
                                        continue;
                                    }
                                    if site.classification == "builtin"
                                        || site.classification == "external"
                                    {
                                        continue;
                                    }
                                    callers_by_target
                                        .entry(sym.qualified_name.clone())
                                        .or_default()
                                        .push(PreviewCaller {
                                            target_symbol: sym.qualified_name.clone(),
                                            caller_file: site.source_file.clone(),
                                            caller_symbol: site.source_symbol.clone(),
                                            confidence: min_confidence,
                                        });
                                }
                            }
                        }
                    }
                }
            }
            Self::Stacked(stacked) => {
                let overlay = stacked.overlay();
                let is_unmodified_base = |file: &str| -> bool {
                    let p = Path::new(file);
                    !overlay.is_file_tombstoned(p)
                        && !overlay.modified_files.contains_key(p)
                        && !overlay.added_extractions.contains_key(file)
                };
                let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
                let mut push_unique = |caller: PreviewCaller| {
                    let key = (
                        caller.target_symbol.clone(),
                        caller.caller_file.clone(),
                        caller.caller_symbol.clone(),
                    );
                    if seen.insert(key) {
                        callers_by_target
                            .entry(caller.target_symbol.clone())
                            .or_default()
                            .push(caller);
                    }
                };

                // 1. Unmodified base files that had resolved edges to the removed
                //    symbol in the base snapshot still call it at HEAD.
                let removed_qnames: Vec<String> = removed_without_edges
                    .iter()
                    .map(|(sym, _)| sym.qualified_name.clone())
                    .collect();
                if let Some(base_page) = stacked.base_store().callers_page(
                    &removed_qnames,
                    exclude_file,
                    min_confidence,
                )? {
                    for edge in base_page.callers {
                        if edge.source_file == path || edge.source_file == old_path {
                            continue;
                        }
                        if !is_unmodified_base(&edge.source_file) {
                            continue;
                        }
                        push_unique(PreviewCaller {
                            target_symbol: edge.target_symbol,
                            caller_file: edge.source_file,
                            caller_symbol: edge.source_symbol,
                            confidence: min_confidence,
                        });
                    }
                }

                // 2. Unmodified base files with unresolved calls matching the bare name.
                let bare_names: Vec<String> = removed_without_edges
                    .iter()
                    .map(|(_, name)| name.clone())
                    .collect();
                if let Some(gen_id) = generation {
                    if let Some(unresolved_map) =
                        stacked
                            .base_store()
                            .unresolved_sites_naming(gen_id, &bare_names, 32)?
                    {
                        for (sym, bare_name) in removed_without_edges {
                            if let Some((sites, _truncated)) = unresolved_map.get(bare_name) {
                                for site in sites {
                                    if site.source_file == path || site.source_file == old_path {
                                        continue;
                                    }
                                    if !is_unmodified_base(&site.source_file) {
                                        continue;
                                    }
                                    if site.classification == "builtin"
                                        || site.classification == "external"
                                    {
                                        continue;
                                    }
                                    push_unique(PreviewCaller {
                                        target_symbol: sym.qualified_name.clone(),
                                        caller_file: site.source_file.clone(),
                                        caller_symbol: site.source_symbol.clone(),
                                        confidence: min_confidence,
                                    });
                                }
                            }
                        }
                    }
                }

                // 3. Modified/added files in the delta overlay that still call the
                //    removed symbol by bare name.
                for (delta_path, ext) in &overlay.added_extractions {
                    if delta_path == path || delta_path == old_path {
                        continue;
                    }
                    if overlay.is_file_tombstoned(Path::new(delta_path)) {
                        continue;
                    }
                    for call in &ext.calls {
                        for (sym, bare_name) in removed_without_edges {
                            if call.callee_name == *bare_name {
                                push_unique(PreviewCaller {
                                    target_symbol: sym.qualified_name.clone(),
                                    caller_file: delta_path.clone(),
                                    caller_symbol: call
                                        .caller_symbol
                                        .clone()
                                        .unwrap_or_else(|| delta_path.clone()),
                                    confidence: min_confidence,
                                });
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Evaluate all changed eligible source files in `<since>..<head>` inside a single
/// [`Store`] session and report breaking symbol removals, signature changes with
/// confident callers, and API route shape mismatches.
pub fn diff_check_store(
    store: &Store,
    root: &Path,
    since: &str,
    options: &DiffCheckOptions,
) -> Result<DiffCheckReport> {
    diff_check_source(DiffCheckSource::Plain(store), root, since, options)
}

/// Evaluate all changed eligible source files in `<since>..<head>` over a
/// [`StackedStore`] worktree (immutable base snapshot + per-worktree delta store),
/// matching [`diff_check_store`] semantics on standalone stores.
pub fn diff_check_stacked(
    stacked: &StackedStore,
    root: &Path,
    since: &str,
    options: &DiffCheckOptions,
) -> Result<DiffCheckReport> {
    diff_check_source(DiffCheckSource::Stacked(stacked), root, since, options)
}

fn diff_check_source(
    source: DiffCheckSource<'_>,
    root: &Path,
    since: &str,
    options: &DiffCheckOptions,
) -> Result<DiffCheckReport> {
    let (has_generation, freshness) = match source {
        DiffCheckSource::Plain(store) => (
            store.latest_generation_id()?.is_some(),
            crate::model::SourceFreshness::from_store(store.query_source_freshness()),
        ),
        DiffCheckSource::Stacked(stacked) => (
            stacked.base_store().latest_generation_id()?.is_some(),
            stacked.delta_source_freshness(),
        ),
    };
    if !has_generation {
        let mut report =
            DiffCheckReport::unbuilt(since, crate::model::RecoveryAction::for_repo_root(root));
        report.completeness.source_freshness = freshness;
        return Ok(report);
    }
    let (index_state, recovery_action) = if freshness.fresh == Some(false) {
        (
            crate::model::IndexState::Stale,
            Some(crate::model::RecoveryAction::for_repo_root(root)),
        )
    } else {
        (crate::model::IndexState::Ready, None)
    };
    let base_sha = git_rev_parse(root, since)?;
    let indexed_head = source.indexed_head(root)?;
    let head_rev = match options.head.as_deref() {
        Some(h) => h.to_string(),
        None => indexed_head
            .clone()
            .filter(|s| !s.is_empty() && s != "unavailable")
            .unwrap_or_else(|| "HEAD".to_string()),
    };
    let head_sha = git_rev_parse(root, &head_rev)?;
    let change = format!("{base_sha}..{head_sha}");

    let mut degraded: Vec<DiffCheckDegraded> = Vec::new();
    let mut findings: Vec<DiffCheckFinding> = Vec::new();

    let entries = match git_changed_files(root, &base_sha, &head_sha) {
        Ok(entries) => entries,
        Err(err) => {
            degraded.push(DiffCheckDegraded {
                code: "git_diff_failed".to_string(),
                path: None,
                reason: err.to_string(),
            });
            let completeness = diff_check_completeness(&degraded, freshness);
            return Ok(DiffCheckReport {
                index_state,
                recovery_action,
                completeness,
                change,
                base_sha,
                head_sha,
                complete: false,
                cancelled: false,
                files_total: 0,
                files_checked: 0,
                files_skipped_non_source: 0,
                findings,
                degraded,
            });
        }
    };

    let files_total = entries.len();
    let mut files_checked = 0usize;
    let mut files_skipped_non_source = 0usize;
    let mut cancelled = false;
    let store_at_base = indexed_head.as_deref() == Some(base_sha.as_str());
    let store_at_head = indexed_head.as_deref() == Some(head_sha.as_str());

    // Keep track of changed paths to scope route shape findings cleanly when needed.
    let mut changed_eligible_paths: BTreeSet<String> = BTreeSet::new();

    for entry in &entries {
        if options.cancel.is_cancelled() {
            cancelled = true;
            degraded.push(DiffCheckDegraded {
                code: "cancelled".to_string(),
                path: None,
                reason: "diff-check cancelled before all changed files were analyzed".to_string(),
            });
            break;
        }

        let old_path = match &entry.kind {
            FileChangeKind::Renamed { old_path } => old_path.as_str(),
            _ => entry.path.as_str(),
        };
        let eligible = is_diff_check_eligible(&entry.path) || is_diff_check_eligible(old_path);
        if !eligible {
            files_skipped_non_source += 1;
            continue;
        }
        changed_eligible_paths.insert(entry.path.clone());
        files_checked += 1;

        // Check index coverage against the single store session.
        // - If store is built at HEAD: added/modified/renamed files must be indexed;
        //   deleted files legitimately no longer exist at HEAD.
        // - If store is built at base: modified/deleted/renamed files must be indexed;
        //   newly added files legitimately did not exist at base.
        // - Otherwise (store head unknown/different): require the path (or old_path) to be indexed.
        let index_check_path = match (&entry.kind, store_at_base, store_at_head) {
            (FileChangeKind::Deleted, false, true) => None,
            (FileChangeKind::Added, true, false) => None,
            (FileChangeKind::Deleted, _, _) => Some(old_path),
            (FileChangeKind::Renamed { old_path }, true, false) => Some(old_path.as_str()),
            _ => Some(entry.path.as_str()),
        };
        if let Some(check_path) = index_check_path {
            if !source.has_extraction_for_path(check_path)? {
                degraded.push(DiffCheckDegraded {
                    code: "file_not_indexed".to_string(),
                    path: Some(check_path.to_string()),
                    reason: format!(
                        "changed source file `{check_path}` is missing from the DevMap index"
                    ),
                });
                continue;
            }
        }

        // Read base source (empty for Added).
        let base_source = match &entry.kind {
            FileChangeKind::Added => String::new(),
            _ => match git_read_blob(root, &base_sha, old_path) {
                BlobRead::Content(src) => src,
                BlobRead::TooLarge { bytes } => {
                    degraded.push(DiffCheckDegraded {
                        code: "file_too_large".to_string(),
                        path: Some(old_path.to_string()),
                        reason: format!(
                            "base version of `{old_path}` is {bytes} bytes, exceeding MAX_SOURCE_BYTES ({})",
                            devmap_extract::MAX_SOURCE_BYTES
                        ),
                    });
                    continue;
                }
                BlobRead::Unreadable(reason) => {
                    degraded.push(DiffCheckDegraded {
                        code: "unreadable_source".to_string(),
                        path: Some(old_path.to_string()),
                        reason: format!("could not read base version of `{old_path}`: {reason}"),
                    });
                    continue;
                }
            },
        };

        // Read head source (empty for Deleted).
        let head_source = match &entry.kind {
            FileChangeKind::Deleted => String::new(),
            _ => match git_read_blob(root, &head_sha, &entry.path) {
                BlobRead::Content(src) => src,
                BlobRead::TooLarge { bytes } => {
                    degraded.push(DiffCheckDegraded {
                        code: "file_too_large".to_string(),
                        path: Some(entry.path.clone()),
                        reason: format!(
                            "head version of `{}` is {bytes} bytes, exceeding MAX_SOURCE_BYTES ({})",
                            entry.path,
                            devmap_extract::MAX_SOURCE_BYTES
                        ),
                    });
                    continue;
                }
                BlobRead::Unreadable(reason) => {
                    degraded.push(DiffCheckDegraded {
                        code: "unreadable_source".to_string(),
                        path: Some(entry.path.clone()),
                        reason: format!(
                            "could not read head version of `{}`: {reason}",
                            entry.path
                        ),
                    });
                    continue;
                }
            },
        };

        #[cfg(feature = "parse")]
        {
            analyze_file_with_parser(
                source,
                &entry.path,
                old_path,
                &entry.kind,
                &base_source,
                &head_source,
                store_at_base,
                options.min_confidence,
                &options.cancel,
                &mut findings,
                &mut degraded,
            )?;
        }

        #[cfg(not(feature = "parse"))]
        {
            let _ = (&base_source, &head_source, store_at_base);
            degraded.push(DiffCheckDegraded {
                code: "parse_unavailable".to_string(),
                path: Some(entry.path.clone()),
                reason: "devmap-query was compiled without the `parse` feature".to_string(),
            });
        }
    }

    // Route shape-check pass over the same store session (if not cancelled).
    // A range that changed no eligible source file cannot have caused a route
    // mismatch, so it reports none rather than every pre-existing one.
    if !cancelled && !changed_eligible_paths.is_empty() {
        let degraded_before = degraded.len();
        run_route_shape_checks(
            source,
            root,
            &changed_eligible_paths,
            options,
            &mut findings,
            &mut degraded,
        )?;
        // The route phase records whatever it left out as a degraded row. One
        // left incomplete while the caller had cancelled was cancelled, as the
        // changed-file loop reports; one that finished is not made incomplete
        // by a late cancel.
        if degraded.len() > degraded_before && options.cancel.is_cancelled() {
            cancelled = true;
        }
    }

    findings.sort_by(|a, b| {
        (a.kind, &a.path, &a.qualified_name, &a.route).cmp(&(
            b.kind,
            &b.path,
            &b.qualified_name,
            &b.route,
        ))
    });
    degraded.sort_by(|a, b| (&a.code, &a.path, &a.reason).cmp(&(&b.code, &b.path, &b.reason)));

    let complete = degraded.is_empty() && !cancelled;
    let completeness = diff_check_completeness(&degraded, freshness);
    Ok(DiffCheckReport {
        index_state,
        recovery_action,
        completeness,
        change,
        base_sha,
        head_sha,
        complete,
        cancelled,
        files_total,
        files_checked,
        files_skipped_non_source,
        findings,
        degraded,
    })
}

#[cfg(feature = "parse")]
#[allow(clippy::too_many_arguments)]
fn analyze_file_with_parser(
    source: DiffCheckSource<'_>,
    path: &str,
    old_path: &str,
    kind: &FileChangeKind,
    base_source: &str,
    head_source: &str,
    store_at_base: bool,
    min_confidence: f32,
    cancel: &Cancel,
    findings: &mut Vec<DiffCheckFinding>,
    degraded: &mut Vec<DiffCheckDegraded>,
) -> Result<()> {
    let old_symbols: Vec<ExtractedSymbol> = if matches!(kind, FileChangeKind::Added) {
        Vec::new()
    } else {
        let old_ext = devmap_extract::extract_file(old_path, base_source);
        match &old_ext.parse_outcome {
            ParseOutcome::Failed { reason } | ParseOutcome::Skipped { reason } => {
                degraded.push(DiffCheckDegraded {
                    code: "parse_failed".to_string(),
                    path: Some(old_path.to_string()),
                    reason: format!(
                        "base version of `{old_path}` failed to parse cleanly: {reason}"
                    ),
                });
                return Ok(());
            }
            ParseOutcome::Partial { .. } => {
                degraded.push(DiffCheckDegraded {
                    code: "parse_failed".to_string(),
                    path: Some(old_path.to_string()),
                    reason: format!("base version of `{old_path}` parsed with syntax errors"),
                });
                return Ok(());
            }
            _ => {}
        }
        old_ext.symbols
    };

    let new_symbols: Vec<ExtractedSymbol> = if matches!(kind, FileChangeKind::Deleted) {
        Vec::new()
    } else {
        let new_ext = devmap_extract::extract_file(path, head_source);
        match &new_ext.parse_outcome {
            ParseOutcome::Failed { reason } | ParseOutcome::Skipped { reason } => {
                degraded.push(DiffCheckDegraded {
                    code: "parse_failed".to_string(),
                    path: Some(path.to_string()),
                    reason: format!("head version of `{path}` failed to parse cleanly: {reason}"),
                });
                return Ok(());
            }
            ParseOutcome::Partial { .. } => {
                degraded.push(DiffCheckDegraded {
                    code: "parse_failed".to_string(),
                    path: Some(path.to_string()),
                    reason: format!("head version of `{path}` parsed with syntax errors"),
                });
                return Ok(());
            }
            _ => {}
        }
        new_ext.symbols
    };

    let mut old_by_name: BTreeMap<&str, &ExtractedSymbol> = BTreeMap::new();
    for sym in &old_symbols {
        old_by_name.insert(sym.qualified_name.as_str(), sym);
    }
    let mut new_by_name: BTreeMap<&str, &ExtractedSymbol> = BTreeMap::new();
    for sym in &new_symbols {
        new_by_name.insert(sym.qualified_name.as_str(), sym);
    }

    // Same classification rules as StoreQueryEngine::preview (engine.rs:L3994-L4089).
    let mut at_risk: Vec<(&ExtractedSymbol, PreviewChange)> = Vec::new();

    for (qualified, now) in &new_by_name {
        if let Some(was) = old_by_name.get(qualified) {
            let declaration_moved = match (was.declaration_hash, now.declaration_hash) {
                (Some(a), Some(b)) => Some(a != b),
                _ => None,
            };
            let change = match declaration_moved {
                Some(true) => Some(PreviewChange::SignatureChanged),
                Some(false) | None => match (was.body_signature, now.body_signature) {
                    (Some(a), Some(b)) if a.exact != b.exact => {
                        if declaration_moved.is_none() {
                            Some(PreviewChange::Changed)
                        } else {
                            None
                        }
                    }
                    _ => None,
                },
            };
            if let Some(change) = change {
                at_risk.push((*now, change));
            }
        }
    }

    for (qualified, was) in &old_by_name {
        if !new_by_name.contains_key(qualified) {
            at_risk.push((*was, PreviewChange::Removed));
        }
    }

    if at_risk.is_empty() {
        return Ok(());
    }

    let at_risk_names: Vec<String> = at_risk
        .iter()
        .map(|(sym, _)| sym.qualified_name.clone())
        .collect();
    let exclude_file = if store_at_base { old_path } else { path };
    let page = source.callers_page(&at_risk_names, exclude_file, min_confidence, cancel)?;
    let (generation, caller_edges) = match page {
        Some(page) => (Some(page.generation), page.callers),
        None => (None, Vec::new()),
    };

    let mut callers_by_target: BTreeMap<String, Vec<PreviewCaller>> = BTreeMap::new();
    for edge in caller_edges {
        callers_by_target
            .entry(edge.target_symbol.clone())
            .or_default()
            .push(PreviewCaller {
                target_symbol: edge.target_symbol,
                caller_file: edge.source_file,
                caller_symbol: edge.source_symbol,
                confidence: edge.confidence,
            });
    }

    // When the store was indexed at HEAD (after removal), resolved edges to a
    // removed symbol no longer exist in `generation_edges`; dangling calls from
    // other files land in `generation_unresolved` (or in the base snapshot /
    // delta extractions for stacked stores). Query them in one batch.
    let removed_without_edges: Vec<(&ExtractedSymbol, String)> = if !store_at_base {
        at_risk
            .iter()
            .filter(|(sym, ch)| {
                *ch == PreviewChange::Removed
                    && !callers_by_target.contains_key(&sym.qualified_name)
                    && !sym.name.is_empty()
            })
            .map(|(sym, _)| (*sym, sym.name.clone()))
            .collect()
    } else {
        Vec::new()
    };

    if !removed_without_edges.is_empty() {
        source.collect_removed_symbol_callers(
            generation,
            &removed_without_edges,
            path,
            old_path,
            exclude_file,
            min_confidence,
            &mut callers_by_target,
        )?;
    }

    for (sym, change) in at_risk {
        let Some(broken_callers) = callers_by_target.remove(&sym.qualified_name) else {
            continue;
        };
        if broken_callers.is_empty() {
            continue;
        }
        let finding_kind = match change {
            PreviewChange::Removed => DiffCheckFindingKind::BreakingSymbolRemoved,
            PreviewChange::SignatureChanged | PreviewChange::Changed => {
                DiffCheckFindingKind::BreakingSignatureChanged
            }
            _ => continue,
        };
        let source_for_line = if change == PreviewChange::Removed {
            base_source
        } else {
            head_source
        };
        let start_line = sym.span.line_range(source_for_line).0;
        findings.push(DiffCheckFinding {
            kind: finding_kind,
            path: path.to_string(),
            line: Some(start_line),
            symbol: Some(sym.name.clone()),
            qualified_name: Some(sym.qualified_name.clone()),
            route: None,
            verb: None,
            broken_callers,
            missing_in_handler: Vec::new(),
        });
    }

    Ok(())
}

fn run_route_shape_checks(
    source: DiffCheckSource<'_>,
    root: &Path,
    changed_paths: &BTreeSet<String>,
    options: &DiffCheckOptions,
    findings: &mut Vec<DiffCheckFinding>,
    degraded: &mut Vec<DiffCheckDegraded>,
) -> Result<()> {
    let graph = match source.graph_core(&options.cancel) {
        Ok(graph) => graph,
        Err(err) => {
            if options.cancel.is_cancelled() {
                degraded.push(DiffCheckDegraded {
                    code: "cancelled".to_string(),
                    path: None,
                    reason: "route shape check cancelled".to_string(),
                });
                return Ok(());
            }
            degraded.push(DiffCheckDegraded {
                code: "route_graph_unavailable".to_string(),
                path: None,
                reason: format!("could not load code graph for route shape check: {err}"),
            });
            return Ok(());
        }
    };

    let budget = ScanBudget {
        max_files: options.max_route_files,
        max_file_bytes: options.max_route_file_bytes,
        cancel: options.cancel.clone(),
        ..ScanBudget::default()
    };
    let mapped = route_map(root, &graph, &budget);
    let routes_count = mapped["routes"].as_array().map(Vec::len).unwrap_or(0);
    if routes_count == 0 {
        return Ok(());
    }

    let checked = shape_check_over(&mapped, None);
    let scan_complete = checked["scan"]["complete"].as_bool().unwrap_or(false);
    if !scan_complete {
        degraded.push(DiffCheckDegraded {
            code: "route_scan_incomplete".to_string(),
            path: None,
            reason: "route shape check scan did not complete within budget or encountered unreadable files".to_string(),
        });
    }

    // Build route_id -> handler file paths map from `mapped["routes"]`.
    let mut route_files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for route in mapped["routes"].as_array().into_iter().flatten() {
        let Some(route_id) = route["id"].as_str() else {
            continue;
        };
        let mut files = Vec::new();
        for handler in route["handlers"].as_array().into_iter().flatten() {
            if let Some(p) = handler["file"]
                .as_str()
                .or_else(|| handler["path"].as_str())
            {
                files.push(p.to_string());
            }
        }
        for consumer in route["consumers"].as_array().into_iter().flatten() {
            if let Some(p) = consumer["path"].as_str() {
                files.push(p.to_string());
            }
        }
        // The declaring file: a registration change can rebind the route to
        // another handler without touching the handler or the client.
        if let Some(p) = route["file"].as_str() {
            files.push(p.to_string());
        }
        route_files.insert(route_id.to_string(), files);
    }

    for mismatch in checked["mismatches"].as_array().into_iter().flatten() {
        let route_id = mismatch["route_id"].as_str().unwrap_or_default();
        let route_path = mismatch["route"].as_str().unwrap_or_default();
        let verb = mismatch["verb"].as_str().unwrap_or("ANY");
        let missing: Vec<String> = mismatch["missing_in_handler"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        if missing.is_empty() {
            continue;
        }
        let files = route_files.get(route_id);
        // Only a route whose declaration, handler or consumer the range
        // changed is attributable to it.
        let touches_diff = files.is_some_and(|fs| fs.iter().any(|p| changed_paths.contains(p)));
        if !touches_diff {
            continue;
        }
        let finding_path = files
            .and_then(|fs| {
                fs.iter()
                    .find(|p| changed_paths.contains(*p))
                    .or(fs.first())
            })
            .cloned()
            .unwrap_or_default();
        findings.push(DiffCheckFinding {
            kind: DiffCheckFindingKind::ApiShapeMismatch,
            path: finding_path,
            line: None,
            symbol: None,
            qualified_name: None,
            route: Some(route_path.to_string()),
            verb: Some(verb.to_string()),
            broken_callers: Vec::new(),
            missing_in_handler: missing,
        });
    }

    Ok(())
}

#[cfg(test)]
#[cfg(feature = "parse")]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    fn run_git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo() -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!(
            "devmap_diff_check_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        run_git(&dir, &["init", "-b", "main"]);
        run_git(&dir, &["config", "user.name", "Test"]);
        run_git(&dir, &["config", "user.email", "test@example.com"]);
        (dir.clone(), dir.to_string_lossy().into_owned())
    }

    fn build_store(repo: &Path, files: &[(&str, &str)], head_sha: &str) -> Store {
        let db = repo.join(".devmap-test.sqlite");
        let _ = fs::remove_file(&db);
        let store = Store::open(&db).expect("open store");
        let extractions: Vec<_> = files
            .iter()
            .map(|(p, src)| devmap_extract::extract_file(p, src))
            .collect();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).expect("resolve");
        let analysis = devmap_analyze::analyze(&extractions, &resolved);
        store
            .save_generation_with_metadata(
                &extractions,
                &resolved,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    repo_root: Some(repo.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                head_sha,
            )
            .expect("write generation");
        store
    }

    #[test]
    fn diff_check_analyzes_50_file_range_and_detects_breaking_changes() {
        let (repo, _) = init_repo();
        let mut base_files: Vec<(String, String)> = Vec::new();
        for i in 0..48 {
            let path = format!("src/mod_{i:02}.py");
            let content = format!("def helper_{i:02}(x):\n    return x + {i}\n");
            fs::create_dir_all(repo.join("src")).unwrap();
            fs::write(repo.join(&path), &content).unwrap();
            base_files.push((path, content));
        }
        let lib_base = "def keep_sig(a):\n    return a + 1\n\ndef drop_me(x):\n    return x * 2\n";
        let caller_base = "from lib import keep_sig, drop_me\n\ndef run():\n    return keep_sig(1) + drop_me(2)\n";
        fs::write(repo.join("lib.py"), lib_base).unwrap();
        fs::write(repo.join("caller.py"), caller_base).unwrap();
        base_files.push(("lib.py".into(), lib_base.into()));
        base_files.push(("caller.py".into(), caller_base.into()));

        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "base"]);
        let base_sha = run_git(&repo, &["rev-parse", "HEAD"]);

        // Modify all 48 helper files (body-only change, non-breaking) + break lib.py + touch caller.py comment.
        let mut head_files: Vec<(String, String)> = Vec::new();
        for i in 0..48 {
            let path = format!("src/mod_{i:02}.py");
            let content = format!("def helper_{i:02}(x):\n    return x + {i} + 1\n");
            fs::write(repo.join(&path), &content).unwrap();
            head_files.push((path, content));
        }
        let lib_head = "def keep_sig(a, b):\n    return a + b\n";
        let caller_head = "# touched\nfrom lib import keep_sig, drop_me\n\ndef run():\n    return keep_sig(1) + drop_me(2)\n";
        fs::write(repo.join("lib.py"), lib_head).unwrap();
        fs::write(repo.join("caller.py"), caller_head).unwrap();
        head_files.push(("lib.py".into(), lib_head.into()));
        head_files.push(("caller.py".into(), caller_head.into()));

        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "head"]);
        let head_sha = run_git(&repo, &["rev-parse", "HEAD"]);

        let refs: Vec<(&str, &str)> = head_files
            .iter()
            .map(|(p, c)| (p.as_str(), c.as_str()))
            .collect();
        let store = build_store(&repo, &refs, &head_sha);

        let report =
            diff_check_store(&store, &repo, &base_sha, &DiffCheckOptions::default()).unwrap();
        assert!(report.complete, "degraded: {:?}", report.degraded);
        assert_eq!(report.files_checked, 50);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == DiffCheckFindingKind::BreakingSignatureChanged
                    && f.symbol.as_deref() == Some("keep_sig")),
            "expected BreakingSignatureChanged for keep_sig, got {:?}; callers={:?}",
            report.findings,
            store
                .callers_page(&["lib.py::keep_sig".to_string()], "lib.py", 0.0)
                .unwrap()
        );
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == DiffCheckFindingKind::BreakingSymbolRemoved
                    && f.symbol.as_deref() == Some("drop_me")),
            "expected BreakingSymbolRemoved for drop_me, got {:?}",
            report.findings
        );

        let _ = fs::remove_dir_all(&repo);
    }

    const ROUTE_HANDLERS: &str = "export function meFull() {\n  return { name: 'x', nickname: 'y' };\n}\n\nexport function meShort() {\n  return { name: 'x' };\n}\n";
    const ROUTE_CLIENT: &str =
        "const res = await fetch('/api/me');\nconst data = await res.json();\nshow(data.nickname);\n";

    fn route_server(handler: &str) -> String {
        format!(
            "import express from 'express';\nimport {{ meFull, meShort }} from './handlers';\nconst app = express();\napp.get('/api/me', {handler});\n"
        )
    }

    fn write_and_commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
        for (path, content) in files {
            let full = repo.join(path);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, content).unwrap();
        }
        run_git(repo, &["add", "."]);
        run_git(repo, &["commit", "-m", message]);
        run_git(repo, &["rev-parse", "HEAD"])
    }

    fn api_shape_findings(report: &DiffCheckReport) -> Vec<&DiffCheckFinding> {
        report
            .findings
            .iter()
            .filter(|f| f.kind == DiffCheckFindingKind::ApiShapeMismatch)
            .collect()
    }

    /// Cancellation the route phase observes (here, while it loads the graph,
    /// after every changed file was analysed) leaves the report incomplete and
    /// must say it was cancelled, as the changed-file loop does.
    #[test]
    fn cancellation_in_the_route_phase_marks_the_report_cancelled() {
        let (repo, _) = init_repo();
        let base_sha = write_and_commit(
            &repo,
            &[
                ("server.ts", &route_server("meFull")),
                ("handlers.ts", ROUTE_HANDLERS),
                ("web/app.ts", ROUTE_CLIENT),
            ],
            "base",
        );
        let server_head = route_server("meShort");
        let head_sha = write_and_commit(&repo, &[("server.ts", &server_head)], "rebind");
        let store = build_store(
            &repo,
            &[
                ("server.ts", &server_head),
                ("handlers.ts", ROUTE_HANDLERS),
                ("web/app.ts", ROUTE_CLIENT),
            ],
            &head_sha,
        );

        // The changed-file loop reads the flag without `check`, so the first
        // `check` is the route phase's graph load: trip the flag there.
        let flag = Cancel::new();
        let trip = flag.clone();
        let options = DiffCheckOptions {
            cancel: flag.with_check_probe(move || trip.cancel()),
            ..DiffCheckOptions::default()
        };
        let report = diff_check_store(&store, &repo, &base_sha, &options).unwrap();
        assert_eq!(report.files_checked, report.files_total, "{report:?}");
        assert!(!report.complete, "{report:?}");
        assert!(report.cancelled, "{report:?}");
        assert!(
            report.degraded.iter().any(|d| d.code == "cancelled"),
            "{report:?}"
        );
        assert!(api_shape_findings(&report).is_empty(), "{report:?}");

        let _ = fs::remove_dir_all(&repo);
    }

    /// A range that changes only prose cannot have caused a route mismatch
    /// that already existed at its base.
    #[test]
    fn a_docs_only_range_reports_no_pre_existing_route_mismatch() {
        let (repo, _) = init_repo();
        let server = route_server("meShort");
        let base_sha = write_and_commit(
            &repo,
            &[
                ("server.ts", &server),
                ("handlers.ts", ROUTE_HANDLERS),
                ("web/app.ts", ROUTE_CLIENT),
                ("README.md", "# fixture\n"),
            ],
            "base",
        );
        let head_sha = write_and_commit(&repo, &[("README.md", "# fixture, edited\n")], "docs");
        let store = build_store(
            &repo,
            &[
                ("server.ts", &server),
                ("handlers.ts", ROUTE_HANDLERS),
                ("web/app.ts", ROUTE_CLIENT),
            ],
            &head_sha,
        );

        let report =
            diff_check_store(&store, &repo, &base_sha, &DiffCheckOptions::default()).unwrap();
        assert_eq!(report.files_checked, 0);
        assert!(
            api_shape_findings(&report).is_empty(),
            "a README-only range must not report route mismatches: {:?}",
            report.findings
        );

        let _ = fs::remove_dir_all(&repo);
    }

    /// Rebinding a route to another handler in its registration file is a
    /// change to that route even when the handler and client are untouched.
    #[test]
    fn a_registration_only_change_reports_the_route_mismatch_it_introduced() {
        let (repo, _) = init_repo();
        let base_sha = write_and_commit(
            &repo,
            &[
                ("server.ts", &route_server("meFull")),
                ("handlers.ts", ROUTE_HANDLERS),
                ("web/app.ts", ROUTE_CLIENT),
            ],
            "base",
        );
        let server_head = route_server("meShort");
        let head_sha = write_and_commit(&repo, &[("server.ts", &server_head)], "rebind");
        let store = build_store(
            &repo,
            &[
                ("server.ts", &server_head),
                ("handlers.ts", ROUTE_HANDLERS),
                ("web/app.ts", ROUTE_CLIENT),
            ],
            &head_sha,
        );

        let report =
            diff_check_store(&store, &repo, &base_sha, &DiffCheckOptions::default()).unwrap();
        let shape = api_shape_findings(&report);
        assert_eq!(shape.len(), 1, "findings: {:?}", report.findings);
        assert_eq!(shape[0].path, "server.ts");
        assert_eq!(shape[0].missing_in_handler, vec!["nickname".to_string()]);
        assert!(report.complete, "degraded: {:?}", report.degraded);
        let clean_json = serde_json::to_value(&report).unwrap();
        assert_eq!(clean_json["truncated"], serde_json::json!(false));
        assert!(clean_json["source_freshness"].is_object());
        assert!(
            clean_json.get("walk_incomplete").is_none(),
            "clean diff_check must omit walk_incomplete: {clean_json}"
        );
        assert!(
            clean_json.get("honesty").is_none(),
            "clean diff_check must omit honesty: {clean_json}"
        );

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn diff_check_degrades_on_file_too_large_and_missing_index() {
        let (repo, _) = init_repo();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/a.py"), "def ok():\n    return 1\n").unwrap();
        fs::write(repo.join("src/big.py"), "def small():\n    return 1\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "base"]);
        let base_sha = run_git(&repo, &["rev-parse", "HEAD"]);

        let oversized = "#".repeat((devmap_extract::MAX_SOURCE_BYTES as usize) + 64);
        fs::write(repo.join("src/a.py"), "def ok():\n    return 2\n").unwrap();
        fs::write(repo.join("src/big.py"), &oversized).unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "head"]);
        let head_sha = run_git(&repo, &["rev-parse", "HEAD"]);

        // Index only src/big.py (leaving src/a.py missing from index) to test both degraded codes.
        let store = build_store(
            &repo,
            &[("src/big.py", "def small():\n    return 1\n")],
            &head_sha,
        );

        let report =
            diff_check_store(&store, &repo, &base_sha, &DiffCheckOptions::default()).unwrap();
        assert!(!report.complete);
        assert!(
            report.degraded.iter().any(|d| d.code == "file_too_large"),
            "expected file_too_large, got {:?}",
            report.degraded
        );
        assert!(
            report.degraded.iter().any(|d| d.code == "file_not_indexed"),
            "expected file_not_indexed, got {:?}",
            report.degraded
        );
        let degraded_json = serde_json::to_value(&report).unwrap();
        assert_eq!(degraded_json["truncated"], serde_json::json!(false));
        assert!(degraded_json["source_freshness"].is_object());
        assert!(
            degraded_json["walk_incomplete"]
                .as_str()
                .is_some_and(|s| s.contains("file_too_large") && s.contains("file_not_indexed")),
            "degraded diff_check must roll up into walk_incomplete: {degraded_json}"
        );
        assert_eq!(
            degraded_json["honesty"]["caveats"].as_array().map(Vec::len),
            Some(2),
            "degraded diff_check must roll up into honesty.caveats: {degraded_json}"
        );

        let _ = fs::remove_dir_all(&repo);
    }
}
