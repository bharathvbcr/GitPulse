// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! "These lines changed — what depends on them?" — `dc_regress::blast` wired
//! into `codeintel`.
//!
//! Mirrors [`super::suspects`] in the forward direction: instead of walking
//! outbound from a symptom to commits, [`blast_report`] walks inbound from a
//! revision window (`since..indexed_head`) or explicit file/line target (`at`)
//! to impacted symbols, files, modules, affected tests, recent owners, and
//! unattributed ranges (preserving lower-bound honesty whenever lines fall
//! outside indexed symbols or a walk stops at a cap).

use dc_regress::change::{
    parse_location, ChangeSet, ChangeStatus, ChangedRange, FileChange, PartialCoverage,
    WHOLE_FILE_END_LINE,
};
use dc_regress::{BlastReport, Budget, TestSignal, UnattributedReason, Unavailable};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use super::{open_repo_map_with_stacked, resolve_repo, CodeintelResponse};

/// Deepest inbound walk this surface permits (matches `contracts/devmap.mcp.schema.json`).
pub const MAX_BLAST_DEPTH: u32 = 64;

/// Default inbound traversal depth for the bounded `waylode_change_context` impact probe.
pub const CHANGE_CONTEXT_IMPACT_DEPTH: u32 = 3;

/// Maximum impacted symbols, affected tests, or unattributed ranges returned
/// inside `waylode_change_context` so the context envelope stays compact.
pub const CHANGE_CONTEXT_IMPACT_MAX_ITEMS: usize = 25;

/// Maximum dirty files fed into the `waylode_change_context` impact probe before
/// marking partial coverage.
pub const CHANGE_CONTEXT_IMPACT_MAX_FILES: usize = 32;

/// Strict wall-clock budget for the fail-open `waylode_change_context` impact probe.
pub const CHANGE_CONTEXT_IMPACT_BUDGET: Duration = Duration::from_millis(500);

/// One symbol the change landed inside.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastSeed {
    pub qualified_name: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub changed_lines: u32,
    pub deletion_only: bool,
}

/// Changed lines that landed outside any indexed symbol (or could not be placed).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastUnattributed {
    pub path: String,
    pub start_line: u32,
    /// `None` means through the end of the file (`WHOLE_FILE_END_LINE`).
    pub end_line: Option<u32>,
    /// `outside_every_symbol`, `file_not_indexed`, `no_post_image_lines`,
    /// `file_renamed`, `basis_mismatch`, `beyond_end_of_file`, or `content_unavailable`.
    pub reason_kind: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nearest_symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_away: Option<u32>,
}

/// One symbol reached by the inbound walk from the seeds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodeintelBlastImpactedSymbol {
    pub qualified_name: String,
    pub file_path: String,
    pub distance: u32,
    pub confidence: f32,
}

/// One file reached by the blast walk (or touched directly by the change).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastFile {
    pub path: String,
    pub symbols: u32,
    pub nearest_distance: u32,
    pub changed: bool,
}

/// Directory-level roll-up of impacted files and test coverage signal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastModule {
    pub path: String,
    pub files: u32,
    pub symbols: u32,
    pub nearest_distance: u32,
    pub changed: bool,
    /// `changed`, `stale`, `none`, `na`, or `unavailable`.
    pub test_signal: String,
}

/// Test file reachable from the changed seeds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastTest {
    pub path: String,
    pub distance: u32,
}

/// Recent author of a changed path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastOwner {
    pub name: String,
    pub email: String,
}

/// What the blast analysis examined, so an empty list can be distinguished from
/// an analysis that was refused or truncated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastScope {
    pub indexed_head: String,
    pub change: String,
    pub changed_files_count: u32,
    pub seed_count: u32,
    pub unattributed_count: u32,
    pub refusals: Vec<String>,
}

/// Full change-set blast payload preserving `CodeintelResponse` plus unattributed
/// ranges, completeness, files, modules, affected tests, and owners.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelBlastPayload {
    pub response: CodeintelResponse<CodeintelBlastImpactedSymbol>,
    pub change: String,
    pub complete: bool,
    pub seeds: Vec<CodeintelBlastSeed>,
    pub unattributed: Vec<CodeintelBlastUnattributed>,
    pub impacted: Vec<CodeintelBlastImpactedSymbol>,
    pub files: Vec<CodeintelBlastFile>,
    pub modules: Vec<CodeintelBlastModule>,
    pub affected_tests: Vec<CodeintelBlastTest>,
    pub owners: Vec<CodeintelBlastOwner>,
    pub scope: Option<CodeintelBlastScope>,
}

/// DevMap index freshness metadata attached to [`ChangeImpactSummary`] (and
/// projected onto [`crate::insights::ChangeContextBlast`]) so agents can tell
/// when `devmap::live` cooldowns have deferred automatic indexing and a manual
/// refresh is needed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastFreshness {
    pub available: bool,
    pub is_fresh: Option<bool>,
    pub source_freshness: Option<bool>,
    pub analyzer_freshness: Option<bool>,
    pub pending_count: Option<usize>,
    pub generation_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl From<super::CodeintelStatus> for CodeintelBlastFreshness {
    fn from(status: super::CodeintelStatus) -> Self {
        Self {
            available: status.available,
            is_fresh: status.is_fresh,
            source_freshness: status.source_freshness,
            analyzer_freshness: status.analyzer_freshness,
            pending_count: status.pending_count,
            generation_id: status.generation_id,
            freshness_reason: status.freshness_reason,
            reason: status.reason,
        }
    }
}

/// Bounded symbol-level blast impact summary attached to [`crate::insights::ChangeContext`].
///
/// Computed from Waylode's `StackedStore`-aware blast layer over dirty working-tree
/// files (or branch changes ahead of the base branch when the tree is clean),
/// capped by depth, item count, and a strict wall-clock budget.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChangeImpactSummary {
    pub change: String,
    pub complete: bool,
    pub truncated: bool,
    pub depth: u32,
    pub seed_count: u32,
    pub impacted_symbols_total: u32,
    pub impacted_files_count: u32,
    pub unattributed_count: u32,
    pub impacted: Vec<CodeintelBlastImpactedSymbol>,
    pub affected_tests: Vec<CodeintelBlastTest>,
    pub unattributed: Vec<CodeintelBlastUnattributed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_head: Option<String>,
    pub stacked_overlay: bool,
    /// DevMap index freshness status captured from `codeintel::status` during
    /// this probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<CodeintelBlastFreshness>,
}

fn unattributed_reason_kind(reason: &UnattributedReason) -> &'static str {
    match reason {
        UnattributedReason::OutsideEverySymbol { .. } => "outside_every_symbol",
        UnattributedReason::FileNotIndexed => "file_not_indexed",
        UnattributedReason::NoPostImageLines { .. } => "no_post_image_lines",
        UnattributedReason::FileRenamed { .. } => "file_renamed",
        UnattributedReason::BasisMismatch { .. } => "basis_mismatch",
        UnattributedReason::BeyondEndOfFile { .. } => "beyond_end_of_file",
        UnattributedReason::ContentUnavailable { .. } => "content_unavailable",
    }
}

fn test_signal_label(signal: TestSignal) -> &'static str {
    match signal {
        TestSignal::Changed => "changed",
        TestSignal::Stale => "stale",
        TestSignal::None => "none",
        TestSignal::Na => "na",
        TestSignal::Unavailable => "unavailable",
    }
}

fn is_fatal(refusal: &Unavailable) -> bool {
    matches!(
        refusal,
        Unavailable::GraphEmpty { .. }
            | Unavailable::ChangeUnreadable { .. }
            | Unavailable::GitUnavailable { .. }
    )
}

fn refused(change: impl Into<String>, reason: impl Into<String>) -> CodeintelBlastPayload {
    CodeintelBlastPayload {
        response: CodeintelResponse::unavailable(reason),
        change: change.into(),
        complete: false,
        seeds: Vec::new(),
        unattributed: Vec::new(),
        impacted: Vec::new(),
        files: Vec::new(),
        modules: Vec::new(),
        affected_tests: Vec::new(),
        owners: Vec::new(),
        scope: None,
    }
}

fn to_payload(report: BlastReport, indexed_head: &str) -> CodeintelBlastPayload {
    let refusals: Vec<String> = report
        .unavailable
        .iter()
        .map(Unavailable::describe)
        .collect();
    let scope = CodeintelBlastScope {
        indexed_head: indexed_head.to_string(),
        change: report.change.clone(),
        changed_files_count: report.changed_files.len() as u32,
        seed_count: report.seeds.len() as u32,
        unattributed_count: report.unattributed.len() as u32,
        refusals: refusals.clone(),
    };

    if let Some(fatal) = report.unavailable.iter().find(|u| is_fatal(u)) {
        return CodeintelBlastPayload {
            response: CodeintelResponse::unavailable(fatal.describe()),
            change: report.change,
            complete: false,
            seeds: Vec::new(),
            unattributed: Vec::new(),
            impacted: Vec::new(),
            files: Vec::new(),
            modules: Vec::new(),
            affected_tests: Vec::new(),
            owners: Vec::new(),
            scope: Some(scope),
        };
    }

    let seeds = report
        .seeds
        .into_iter()
        .map(|s| CodeintelBlastSeed {
            qualified_name: s.qualified_name,
            file_path: s.file_path,
            start_line: s.start_line,
            end_line: s.end_line,
            changed_lines: s.changed_lines,
            deletion_only: s.deletion_only,
        })
        .collect();

    let unattributed = report
        .unattributed
        .into_iter()
        .map(|u| {
            let (nearest_symbol, lines_away) = match &u.reason {
                // `non_symbol_kind` reaches the reader through `describe()` below.
                UnattributedReason::OutsideEverySymbol {
                    nearest_symbol,
                    lines_away,
                    ..
                } => (nearest_symbol.clone(), *lines_away),
                _ => (None, None),
            };
            let reason = u.reason.describe();
            let reason_kind = unattributed_reason_kind(&u.reason).to_string();
            CodeintelBlastUnattributed {
                path: u.path,
                start_line: u.start_line,
                end_line: (u.end_line != WHOLE_FILE_END_LINE).then_some(u.end_line),
                reason_kind,
                reason,
                nearest_symbol,
                lines_away,
            }
        })
        .collect();

    let impacted: Vec<CodeintelBlastImpactedSymbol> = report
        .impacted
        .into_iter()
        .map(|i| CodeintelBlastImpactedSymbol {
            qualified_name: i.qualified_name,
            file_path: i.file_path,
            distance: i.distance,
            confidence: i.confidence,
        })
        .collect();

    let files = report
        .files
        .into_iter()
        .map(|f| CodeintelBlastFile {
            path: f.path,
            symbols: f.symbols,
            nearest_distance: f.nearest_distance,
            changed: f.changed,
        })
        .collect();

    let modules = report
        .modules
        .into_iter()
        .map(|m| CodeintelBlastModule {
            path: m.path,
            files: m.files,
            symbols: m.symbols,
            nearest_distance: m.nearest_distance,
            changed: m.changed,
            test_signal: test_signal_label(m.test_signal).to_string(),
        })
        .collect();

    let affected_tests = report
        .tests
        .into_iter()
        .map(|t| CodeintelBlastTest {
            path: t.path,
            distance: t.distance,
        })
        .collect();

    let owners = report
        .owners
        .into_iter()
        .map(|o| CodeintelBlastOwner {
            name: o.name,
            email: o.email,
        })
        .collect();

    let total = impacted.len() as u32;
    let mut response = CodeintelResponse::ok(impacted.clone(), total, total, false);
    if !refusals.is_empty() {
        response.walk_incomplete = Some(refusals.join("; "));
    }

    CodeintelBlastPayload {
        response,
        change: report.change,
        complete: report.complete,
        seeds,
        unattributed,
        impacted,
        files,
        modules,
        affected_tests,
        owners,
        scope: Some(scope),
    }
}

/// Computes forward change-set blast radius via `dc_regress::blast` over either
/// a revision range `since..indexed_head` or an explicit `at` location (`path`,
/// `path:line`, or `path:start-end`).
pub fn blast_report(
    repo_path: &str,
    since: Option<&str>,
    at: Option<&str>,
    depth: Option<u32>,
) -> CodeintelBlastPayload {
    blast_report_with_budget(repo_path, since, at, depth, None)
}

/// [`blast_report`] with an optional token budget cap.
///
/// When `budget` is `Some`, impacted items beyond the token budget are trimmed
/// and both `response.truncated` and `complete` are updated honestly so a
/// budgeted answer never claims completeness.
pub fn blast_report_with_budget(
    repo_path: &str,
    since: Option<&str>,
    at: Option<&str>,
    depth: Option<u32>,
    budget: Option<u32>,
) -> CodeintelBlastPayload {
    let mut payload = blast_report_inner(repo_path, since, at, depth);
    if let Some(budget_tokens) = budget {
        if payload.response.available {
            let max_bytes =
                (budget_tokens as usize).saturating_mul(devmap_query::BYTES_PER_TOKEN as usize);
            let mut used = 0usize;
            let mut keep = 0usize;
            for item in &payload.impacted {
                let item_bytes = item.qualified_name.len() + item.file_path.len() + 32;
                if used.saturating_add(item_bytes) > max_bytes && keep > 0 {
                    break;
                }
                used = used.saturating_add(item_bytes);
                keep += 1;
                if used >= max_bytes {
                    break;
                }
            }
            if keep < payload.impacted.len() {
                payload.impacted.truncate(keep);
                payload.response.items.truncate(keep);
                payload.response.shown = payload.response.items.len() as u32;
                payload.response.truncated = true;
                payload.complete = false;
            }
        }
    }
    payload
}

fn blast_report_inner(
    repo_path: &str,
    since: Option<&str>,
    at: Option<&str>,
    depth: Option<u32>,
) -> CodeintelBlastPayload {
    let since_trimmed = since.map(str::trim).filter(|s| !s.is_empty());
    let at_trimmed = at.map(str::trim).filter(|s| !s.is_empty());
    match (since_trimmed, at_trimmed) {
        (None, None) => {
            return refused(
                "",
                "provide either `since` (a base revision) or `at` (`path[:start[-end]]`)",
            );
        }
        (Some(_), Some(_)) => {
            return refused("", "provide either `since` or `at`, not both");
        }
        _ => {}
    }

    if let Some(depth) = depth {
        if depth == 0 || depth > MAX_BLAST_DEPTH {
            return refused(
                since_trimmed.or(at_trimmed).unwrap_or_default(),
                format!("`depth` must be between 1 and {MAX_BLAST_DEPTH}; got {depth}"),
            );
        }
    }

    let parsed_at = match at_trimmed {
        Some(loc) => match parse_location(loc) {
            Ok(parsed) => Some(parsed),
            Err(reason) => return refused(loc, reason),
        },
        None => None,
    };

    let repo = match resolve_repo(repo_path) {
        Ok(repo) => repo,
        Err(reason) => {
            return refused(
                since_trimmed.or(at_trimmed).unwrap_or_default(),
                reason.into_message(),
            );
        }
    };
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(reason) => {
            return refused(
                since_trimmed.or(at_trimmed).unwrap_or_default(),
                reason.into_message(),
            );
        }
    };
    let graph =
        match dc_regress_store::StoreGraph::new_with_stacked(&store, stacked.as_ref(), &repo) {
            Ok(graph) => graph,
            Err(error) => {
                return refused(
                    since_trimmed.or(at_trimmed).unwrap_or_default(),
                    format!("Could not read the code graph: {error}"),
                );
            }
        };

    let Some(until) = graph.indexed_head().map(str::to_string) else {
        return refused(
            since_trimmed.or(at_trimmed).unwrap_or_default(),
            "This map records no commit it was built at, so diff lines cannot be matched \
             to graph spans. Rebuild the index inside a git checkout.",
        );
    };

    let effective_depth = depth.unwrap_or(dc_regress::DEFAULT_BLAST_DEPTH);
    let report = if let Some((path, start, end)) = parsed_at {
        let change = ChangeSet::at(&path, start, end);
        let label = at_trimmed.unwrap_or_default();
        dc_regress::blast::blast_change_with_program(
            std::ffi::OsStr::new("git"),
            &repo,
            &graph,
            &change,
            label,
            &until,
            effective_depth,
        )
    } else {
        let rev = since_trimmed.unwrap_or_default();
        dc_regress::blast(&repo, &graph, rev, &until, effective_depth)
    };

    to_payload(report, &until)
}

/// Convenience wrapper for `blast_report(repo_path, Some(since), None, depth)`.
pub fn blast_since(repo_path: &str, since: &str, depth: Option<u32>) -> CodeintelBlastPayload {
    if since.trim().is_empty() {
        return refused(
            "",
            "`since` must name a revision: an empty window cannot bound the diff",
        );
    }
    blast_report(repo_path, Some(since), None, depth)
}

/// Resolves a base commit when a clean worktree is on a feature branch ahead of
/// `main` or `master`, returning `None` when `until` already sits on that base.
fn branch_base_commit(repo: &std::path::Path, until: &str, branch: Option<&str>) -> Option<String> {
    if matches!(branch, Some("main" | "master")) {
        return None;
    }
    for candidate in ["main", "master"] {
        if let Ok(base) = crate::engine::git_cli::git_text(repo, &["merge-base", until, candidate])
        {
            let trimmed = base.trim();
            if !trimmed.is_empty() && trimmed != until {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
thread_local! {
    static BLAST_WALK_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn blast_walk_count() -> usize {
    BLAST_WALK_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_blast_walk() {
    BLAST_WALK_COUNT.with(|c| c.set(c.get() + 1));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorktreeFileKind {
    Deleted,
    AddedOrUntracked,
    Modified,
}

/// Classifies a `git status --porcelain` status code (either two-character
/// `XY` or single-character shorthand) for blast seeding.
fn classify_worktree_file_status(status_code: &str) -> WorktreeFileKind {
    let bytes = status_code.as_bytes();
    if bytes.is_empty() {
        return WorktreeFileKind::Modified;
    }
    if bytes.contains(&b'?') {
        return WorktreeFileKind::AddedOrUntracked;
    }
    if bytes.len() == 1 {
        return match bytes[0] {
            b'D' => WorktreeFileKind::Deleted,
            b'A' => WorktreeFileKind::AddedOrUntracked,
            _ => WorktreeFileKind::Modified,
        };
    }
    let index = bytes[0];
    let work = bytes[1];
    if work == b'D' || (index == b'D' && work == b' ') {
        return WorktreeFileKind::Deleted;
    }
    if index == b'A' {
        return WorktreeFileKind::AddedOrUntracked;
    }
    WorktreeFileKind::Modified
}

fn whole_file_range() -> Vec<ChangedRange> {
    vec![ChangedRange {
        start_line: 1,
        end_line: WHOLE_FILE_END_LINE,
        deletion_only: false,
    }]
}

/// Computes a bounded, fail-open [`ChangeImpactSummary`] for `waylode_change_context`
/// using Waylode's `StackedStore`-aware blast layer over dirty working-tree files
/// (seeded from unified-0 diff hunks) or branch changes ahead of the base branch.
pub fn change_context_impact(
    worktree_path: &str,
    changes: &crate::insights::ActiveChanges,
    branch: Option<&str>,
) -> Result<ChangeImpactSummary, String> {
    change_context_impact_with_diff_cap(
        worktree_path,
        changes,
        branch,
        dc_regress::change::DIFF_OUTPUT_CAP,
    )
}

pub(crate) fn change_context_impact_with_diff_cap(
    worktree_path: &str,
    changes: &crate::insights::ActiveChanges,
    branch: Option<&str>,
    diff_output_cap: usize,
) -> Result<ChangeImpactSummary, String> {
    if !changes.ok {
        return Err(if changes.error.is_empty() {
            "working-tree changes could not be read; skipped impact probe".to_string()
        } else {
            format!(
                "working-tree changes could not be read ({}); skipped impact probe",
                changes.error
            )
        });
    }

    let repo = resolve_repo(worktree_path).map_err(|reason| reason.into_message())?;
    let (store, stacked) =
        open_repo_map_with_stacked(worktree_path).map_err(|reason| reason.into_message())?;
    let stacked_overlay = stacked.is_some();
    let graph = dc_regress_store::StoreGraph::new_with_stacked(&store, stacked.as_ref(), &repo)
        .map_err(|error| format!("Could not read the code graph: {error}"))?;

    let Some(until) = graph.indexed_head().map(str::to_string) else {
        return Err(
            "This map records no commit it was built at, so diff lines cannot be matched \
             to graph spans. Rebuild the index inside a git checkout."
                .to_string(),
        );
    };

    let freshness = Some(CodeintelBlastFreshness::from(super::status(worktree_path)));
    let depth = CHANGE_CONTEXT_IMPACT_DEPTH;
    let budget = Budget::within(CHANGE_CONTEXT_IMPACT_BUDGET);
    let mut diff_fallback_note: Option<String> = None;
    let mut input_capped = false;

    let report = if !changes.files.is_empty() {
        let included = changes.files.len().min(CHANGE_CONTEXT_IMPACT_MAX_FILES);
        let selected = &changes.files[..included];
        let needs_diff = selected.iter().any(|file| {
            classify_worktree_file_status(&file.status_code) == WorktreeFileKind::Modified
        });

        let diff_map = if needs_diff {
            match super::collect_worktree_diff_changes_with_cap(
                &repo,
                Some(&until),
                diff_output_cap,
            ) {
                Ok(map) => Some(map),
                Err(reason) => {
                    diff_fallback_note = Some(reason);
                    None
                }
            }
        } else {
            None
        };

        let mut files = Vec::with_capacity(included);
        for file in selected {
            let file_change = match classify_worktree_file_status(&file.status_code) {
                WorktreeFileKind::Deleted => FileChange {
                    path: file.path.clone(),
                    renamed_from: None,
                    status: ChangeStatus::Deleted,
                    ranges: Vec::new(),
                },
                WorktreeFileKind::AddedOrUntracked => FileChange {
                    path: file.path.clone(),
                    renamed_from: None,
                    status: ChangeStatus::Added,
                    ranges: whole_file_range(),
                },
                WorktreeFileKind::Modified => {
                    if let Some(parsed) = diff_map.as_ref().and_then(|m| m.get(&file.path)) {
                        parsed.clone()
                    } else {
                        FileChange {
                            path: file.path.clone(),
                            renamed_from: None,
                            status: ChangeStatus::Modified,
                            ranges: whole_file_range(),
                        }
                    }
                }
            };
            files.push(file_change);
        }
        let capped = changes.files.len() > included || changes.truncated;
        input_capped = capped;
        let partial_coverage = capped.then(|| PartialCoverage {
            total_files: changes.total.max(changes.files.len() as u32) as usize,
            included_files: included,
            excluded_paths: changes
                .files
                .iter()
                .skip(included)
                .take(CHANGE_CONTEXT_IMPACT_MAX_ITEMS)
                .map(|f| f.path.clone())
                .collect(),
        });
        let change_set = ChangeSet {
            files,
            capped,
            partial_coverage,
        };
        let label = if changes.total == 1 {
            "working-tree (1 file)".to_string()
        } else {
            format!("working-tree ({} files)", changes.total)
        };
        #[cfg(test)]
        record_blast_walk();
        dc_regress::blast::blast_change_bounded(
            std::ffi::OsStr::new("git"),
            &repo,
            &graph,
            &change_set,
            &label,
            &until,
            depth,
            &budget,
        )
    } else if let Some(base) = branch_base_commit(&repo, &until, branch) {
        #[cfg(test)]
        record_blast_walk();
        dc_regress::blast::blast_bounded(
            std::ffi::OsStr::new("git"),
            &repo,
            &graph,
            &base,
            &until,
            depth,
            &budget,
        )
    } else {
        return Ok(ChangeImpactSummary {
            change: "clean".to_string(),
            complete: true,
            truncated: false,
            depth,
            seed_count: 0,
            impacted_symbols_total: 0,
            impacted_files_count: 0,
            unattributed_count: 0,
            impacted: Vec::new(),
            affected_tests: Vec::new(),
            unattributed: Vec::new(),
            walk_incomplete: None,
            indexed_head: Some(until),
            stacked_overlay,
            freshness,
        });
    };

    let payload = to_payload(report, &until);
    if !payload.response.available {
        return Err(payload
            .response
            .reason
            .unwrap_or_else(|| "blast analysis unavailable".to_string()));
    }

    let impacted_symbols_total = payload.impacted.len() as u32;
    let impacted_files_count = payload.files.len() as u32;
    let seed_count = payload.seeds.len() as u32;
    let unattributed_count = payload.unattributed.len() as u32;

    let mut truncated = payload.response.truncated || input_capped || diff_fallback_note.is_some();
    let mut impacted = payload.impacted;
    if impacted.len() > CHANGE_CONTEXT_IMPACT_MAX_ITEMS {
        impacted.truncate(CHANGE_CONTEXT_IMPACT_MAX_ITEMS);
        truncated = true;
    }
    let mut affected_tests = payload.affected_tests;
    if affected_tests.len() > CHANGE_CONTEXT_IMPACT_MAX_ITEMS {
        affected_tests.truncate(CHANGE_CONTEXT_IMPACT_MAX_ITEMS);
        truncated = true;
    }
    let mut unattributed = payload.unattributed;
    if unattributed.len() > CHANGE_CONTEXT_IMPACT_MAX_ITEMS {
        unattributed.truncate(CHANGE_CONTEXT_IMPACT_MAX_ITEMS);
        truncated = true;
    }

    let walk_incomplete = match (
        payload.response.walk_incomplete,
        diff_fallback_note.as_ref(),
    ) {
        (Some(existing), Some(note)) => Some(format!("{existing}; {note}")),
        (Some(existing), None) => Some(existing),
        (None, Some(note)) => Some(note.clone()),
        (None, None) => None,
    };
    let complete = payload.complete && diff_fallback_note.is_none();

    Ok(ChangeImpactSummary {
        change: payload.change,
        complete,
        truncated,
        depth,
        seed_count,
        impacted_symbols_total,
        impacted_files_count,
        unattributed_count,
        impacted,
        affected_tests,
        unattributed,
        walk_incomplete,
        indexed_head: Some(until),
        stacked_overlay,
        freshness,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use dc_regress::{
        AffectedTestFile, FileChange, ImpactedFile, ImpactedModule, ImpactedSymbol, Owner,
        SeedSymbol, UnattributedChange,
    };

    /// Hermetic git + DevMap SQLite fixture with two commits (`c1` -> `c2`),
    /// `src/callee.rs::callee` called by `src/caller.rs::caller`, which is
    /// called by `tests/caller_test.rs::test_caller`. Needs no external `devmap`
    /// binary on PATH.
    pub(crate) fn indexed_blast_fixture() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(dir.path(), &["config", "user.name", "Test"]);
        crate::test_support::git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        crate::test_support::trust_repo(dir.path());

        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        let callee_v1 = "pub fn callee() -> i32 {\n    1\n}\n";
        let callee_v2 = "pub fn callee() -> i32 {\n    2\n}\n";
        let caller_src = "pub fn caller() -> i32 {\n    callee()\n}\n";
        let test_src = "pub fn test_caller() {\n    assert_eq!(caller(), 2);\n}\n";

        std::fs::write(dir.path().join("src/callee.rs"), callee_v1).unwrap();
        std::fs::write(dir.path().join("src/caller.rs"), caller_src).unwrap();
        std::fs::write(dir.path().join("tests/caller_test.rs"), test_src).unwrap();
        crate::test_support::git_in(dir.path(), &["add", "."]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "-m", "initial"]);
        let c1 = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        std::fs::write(dir.path().join("src/callee.rs"), callee_v2).unwrap();
        crate::test_support::git_in(dir.path(), &["add", "src/callee.rs"]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "-m", "update callee"]);
        let c2 = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let db = crate::codeintel::devmap_db_path(&root);
        if let Some(parent) = db.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let store = devmap_store::Store::open(&db).expect("open store");
        drop(store);

        let conn = rusqlite::Connection::open(&db).expect("open fixture db");
        let files = [
            ("src/callee.rs", callee_v2.len() as i64, "callee"),
            ("src/caller.rs", caller_src.len() as i64, "caller"),
            ("tests/caller_test.rs", test_src.len() as i64, "test_caller"),
        ];
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &c2,
                r#"{"total_files":3,"total_symbols":3,"total_edges":2,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                &root,
            ),
        )
        .unwrap();

        for (idx, (path, len, sym)) in files.iter().enumerate() {
            let id = (idx + 1) as i64;
            let qname = format!("{path}::{sym}");
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
                .unwrap();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?1, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
                [id],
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
                (id, *sym, &qname, *len),
            )
            .unwrap();
            let fts_rowid = id << 24;
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
                (fts_rowid, *sym, &qname, *path),
            )
            .unwrap();
        }

        // caller -> callee (edge 1) and test_caller -> caller (edge 2).
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES
               (1, 2, 1, 'src/caller.rs::caller', 'src/callee.rs::callee', 'Calls', 0.9, 1, NULL),
               (2, 3, 2, 'tests/caller_test.rs::test_caller', 'src/caller.rs::caller', 'Calls', 0.9, 1, NULL)",
            [],
        )
        .unwrap();

        (dir, c1, c2)
    }

    fn empty_report(unavailable: Vec<Unavailable>) -> BlastReport {
        BlastReport::new(
            "base..head".into(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            unavailable,
        )
    }

    #[test]
    fn nothing_found_and_nothing_examined_do_not_read_alike() {
        let clean = to_payload(empty_report(Vec::new()), "head");
        assert!(clean.response.available);
        assert!(clean.complete);
        assert!(clean.impacted.is_empty());
        assert!(clean.response.walk_incomplete.is_none());

        let refused = to_payload(
            empty_report(vec![Unavailable::ChangeUnreadable {
                reason: "bad rev".into(),
            }]),
            "head",
        );
        assert!(!refused.response.available);
        assert!(!refused.complete);
        assert!(refused
            .response
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("bad rev")));
    }

    #[test]
    fn unattributed_changes_make_report_incomplete_and_preserve_reason() {
        let report = BlastReport::new(
            "main..HEAD".into(),
            vec![FileChange {
                path: "src/lib.rs".into(),
                renamed_from: None,
                status: dc_regress::ChangeStatus::Modified,
                ranges: Vec::new(),
            }],
            Vec::new(),
            vec![UnattributedChange {
                path: "src/lib.rs".into(),
                start_line: 3,
                end_line: WHOLE_FILE_END_LINE,
                reason: UnattributedReason::OutsideEverySymbol {
                    nearest_symbol: Some("src/lib.rs::init".into()),
                    lines_away: Some(1),
                    non_symbol_kind: None,
                },
            }],
            Vec::new(),
            vec![ImpactedFile {
                path: "src/lib.rs".into(),
                symbols: 0,
                nearest_distance: 0,
                changed: true,
            }],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![Unavailable::ChangeUnattributed {
                ranges: 1,
                lines: 0,
                lines_unknown_ranges: 1,
            }],
        );
        let payload = to_payload(report, "deadbeef");
        assert!(payload.response.available);
        assert!(!payload.complete);
        assert!(payload
            .response
            .walk_incomplete
            .as_deref()
            .is_some_and(|w| w.contains("module-level")));
        assert_eq!(payload.unattributed.len(), 1);
        assert_eq!(payload.unattributed[0].reason_kind, "outside_every_symbol");
        assert_eq!(payload.unattributed[0].end_line, None);
        assert_eq!(
            payload.unattributed[0].nearest_symbol.as_deref(),
            Some("src/lib.rs::init")
        );
        assert_eq!(payload.unattributed[0].lines_away, Some(1));
        assert_eq!(payload.scope.as_ref().unwrap().unattributed_count, 1);
    }

    #[test]
    fn impacted_files_modules_tests_and_owners_are_preserved() {
        let report = BlastReport::new(
            "main..HEAD".into(),
            Vec::new(),
            vec![SeedSymbol {
                qualified_name: "src/auth.rs::login".into(),
                file_path: "src/auth.rs".into(),
                start_line: 10,
                end_line: 25,
                changed_lines: 4,
                deletion_only: false,
            }],
            Vec::new(),
            vec![ImpactedSymbol {
                qualified_name: "src/api.rs::handle".into(),
                file_path: "src/api.rs".into(),
                distance: 1,
                confidence: 0.75,
            }],
            vec![
                ImpactedFile {
                    path: "src/auth.rs".into(),
                    symbols: 1,
                    nearest_distance: 0,
                    changed: true,
                },
                ImpactedFile {
                    path: "src/api.rs".into(),
                    symbols: 1,
                    nearest_distance: 1,
                    changed: false,
                },
            ],
            vec![ImpactedModule {
                path: "src".into(),
                files: 2,
                symbols: 2,
                nearest_distance: 0,
                changed: true,
                test_signal: TestSignal::Stale,
            }],
            vec![AffectedTestFile {
                path: "tests/auth_test.rs".into(),
                distance: 2,
            }],
            vec![Owner {
                name: "Alice".into(),
                email: "alice@example.com".into(),
            }],
            Vec::new(),
        );
        let payload = to_payload(report, "deadbeef");
        assert!(payload.response.available);
        assert!(payload.complete);
        assert_eq!(payload.response.items.len(), 1);
        assert_eq!(payload.impacted.len(), 1);
        assert_eq!(payload.impacted[0].confidence, 0.75);
        assert_eq!(payload.seeds.len(), 1);
        assert_eq!(payload.files.len(), 2);
        assert_eq!(payload.modules.len(), 1);
        assert_eq!(payload.modules[0].test_signal, "stale");
        assert_eq!(payload.affected_tests.len(), 1);
        assert_eq!(payload.affected_tests[0].path, "tests/auth_test.rs");
        assert_eq!(payload.owners.len(), 1);
        assert_eq!(payload.owners[0].email, "alice@example.com");
    }

    #[test]
    fn fatal_refusal_outranks_narrowing_refusal() {
        let payload = to_payload(
            empty_report(vec![
                Unavailable::ImpactIncomplete {
                    depth: 3,
                    reached: 12,
                    reason: None,
                },
                Unavailable::GraphEmpty {
                    reason: "unbuilt".into(),
                },
            ]),
            "head",
        );
        assert!(!payload.response.available);
        assert!(!payload.complete);
        assert!(payload
            .response
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("unbuilt")));
    }

    #[test]
    fn inputs_and_depth_are_bounded_before_any_work() {
        let missing = blast_report("/nonexistent-repo", None, None, None);
        assert!(!missing.response.available);
        assert!(missing.scope.is_none());

        let both = blast_report(
            "/nonexistent-repo",
            Some("main"),
            Some("src/lib.rs:1"),
            None,
        );
        assert!(!both.response.available);
        assert!(both
            .response
            .reason
            .as_deref()
            .unwrap()
            .contains("not both"));

        let zero_depth = blast_since("/nonexistent-repo", "main", Some(0));
        assert!(!zero_depth.response.available);
        assert!(zero_depth
            .response
            .reason
            .as_deref()
            .unwrap()
            .contains("depth"));

        let over_depth = blast_since("/nonexistent-repo", "main", Some(MAX_BLAST_DEPTH + 1));
        assert!(!over_depth.response.available);
        assert!(over_depth
            .response
            .reason
            .as_deref()
            .unwrap()
            .contains("depth"));

        let bad_at = blast_report("/nonexistent-repo", None, Some("src/lib.rs:0"), None);
        assert!(!bad_at.response.available);
        assert!(bad_at
            .response
            .reason
            .as_deref()
            .unwrap()
            .contains("line 0"));
    }

    #[test]
    fn blast_since_reflects_stacked_delta_overlay_edits() {
        let (_sandbox, _anchor, lane, c1, _c2, _devmap) =
            super::super::tests::stacked_regress_fixture();
        let lane_str = lane.to_str().unwrap();

        let added = blast_since(lane_str, &c1, None);
        assert!(added.response.available, "{:?}", added.response.reason);
        assert!(
            added
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/delta_caller.rs::delta_symptom"),
            "delta_symptom missing from blast impacted: {:?}",
            added.impacted
        );
        assert!(
            added
                .affected_tests
                .iter()
                .any(|t| t.path == "tests/delta_test.rs"),
            "tests/delta_test.rs missing from blast affected_tests: {:?}",
            added.affected_tests
        );

        std::fs::remove_file(lane.join("src/base_caller.rs")).unwrap();
        super::super::sync_worktree_overlay(lane_str).unwrap();

        let tombstoned = blast_since(lane_str, &c1, None);
        assert!(
            tombstoned.response.available,
            "{:?}",
            tombstoned.response.reason
        );
        assert!(
            !tombstoned
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/base_caller.rs::base_caller"),
            "tombstoned base_caller should not appear in blast impacted: {:?}",
            tombstoned.impacted
        );
    }

    /// Hermetic git + DevMap SQLite fixture with a multi-symbol file
    /// (`src/multi.rs` defining both `alpha` and `beta`), separate callers and
    /// tests for each symbol, plus `src/doomed.rs` and `src/doomed_caller.rs`
    /// for deletion testing.
    pub(crate) fn multi_symbol_indexed_fixture() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(dir.path(), &["config", "user.name", "Test"]);
        crate::test_support::git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        crate::test_support::trust_repo(dir.path());

        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join(".gitignore"), ".devmap/\n").unwrap();

        let alpha_part = "pub fn alpha() -> i32 {\n    1\n}\n";
        let beta_part = "pub fn beta() -> i32 {\n    10\n}\n";
        let multi_src = format!("{alpha_part}\n{beta_part}");
        let alpha_start = 0i64;
        let alpha_end = alpha_part.len() as i64;
        let beta_start = (alpha_part.len() + 1) as i64;
        let beta_end = multi_src.len() as i64;

        let caller_alpha_src = "pub fn call_alpha() -> i32 {\n    alpha()\n}\n";
        let caller_beta_src = "pub fn call_beta() -> i32 {\n    beta()\n}\n";
        let test_alpha_src = "pub fn test_alpha() {\n    assert_eq!(call_alpha(), 1);\n}\n";
        let test_beta_src = "pub fn test_beta() {\n    assert_eq!(call_beta(), 10);\n}\n";
        let doomed_src = "pub fn doomed() -> i32 {\n    0\n}\n";
        let doomed_caller_src = "pub fn call_doomed() -> i32 {\n    doomed()\n}\n";

        std::fs::write(dir.path().join("src/multi.rs"), &multi_src).unwrap();
        std::fs::write(dir.path().join("src/caller_alpha.rs"), caller_alpha_src).unwrap();
        std::fs::write(dir.path().join("src/caller_beta.rs"), caller_beta_src).unwrap();
        std::fs::write(dir.path().join("tests/alpha_test.rs"), test_alpha_src).unwrap();
        std::fs::write(dir.path().join("tests/beta_test.rs"), test_beta_src).unwrap();
        std::fs::write(dir.path().join("src/doomed.rs"), doomed_src).unwrap();
        std::fs::write(dir.path().join("src/doomed_caller.rs"), doomed_caller_src).unwrap();

        crate::test_support::git_in(dir.path(), &["add", "."]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "-m", "initial"]);
        let head = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let db = crate::codeintel::devmap_db_path(&root);
        if let Some(parent) = db.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let store = devmap_store::Store::open(&db).expect("open store");
        drop(store);

        let conn = rusqlite::Connection::open(&db).expect("open fixture db");
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &head,
                r#"{"total_files":7,"total_symbols":8,"total_edges":5,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                &root,
            ),
        )
        .unwrap();

        type Lines<'a> = Vec<(&'a str, i64, i64)>;
        let files: [(&str, &str, Lines<'_>); 7] = [
            (
                "src/multi.rs",
                &multi_src,
                vec![
                    ("alpha", alpha_start, alpha_end),
                    ("beta", beta_start, beta_end),
                ],
            ),
            (
                "src/caller_alpha.rs",
                caller_alpha_src,
                vec![("call_alpha", 0, caller_alpha_src.len() as i64)],
            ),
            (
                "src/caller_beta.rs",
                caller_beta_src,
                vec![("call_beta", 0, caller_beta_src.len() as i64)],
            ),
            (
                "tests/alpha_test.rs",
                test_alpha_src,
                vec![("test_alpha", 0, test_alpha_src.len() as i64)],
            ),
            (
                "tests/beta_test.rs",
                test_beta_src,
                vec![("test_beta", 0, test_beta_src.len() as i64)],
            ),
            (
                "src/doomed.rs",
                doomed_src,
                vec![("doomed", 0, doomed_src.len() as i64)],
            ),
            (
                "src/doomed_caller.rs",
                doomed_caller_src,
                vec![("call_doomed", 0, doomed_caller_src.len() as i64)],
            ),
        ];

        for (idx, (path, _content, syms)) in files.iter().enumerate() {
            let id = (idx + 1) as i64;
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
                .unwrap();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?1, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
                [id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
            for (ord, (sym, start, end)) in syms.iter().enumerate() {
                let qname = format!("{path}::{sym}");
                conn.execute(
                    "INSERT INTO payload_nodes
                       (payload_id, ord_in_file, name, qualified_name, kind,
                        span_start, span_end, is_exported)
                     VALUES (?1, ?2, ?3, ?4, 'Function', ?5, ?6, 1)",
                    (id, ord as i64, *sym, &qname, *start, *end),
                )
                .unwrap();
                let fts_rowid = (id << 24) + ord as i64;
                conn.execute(
                    "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                     VALUES (?1, ?2, ?3, ?4)",
                    (fts_rowid, *sym, &qname, *path),
                )
                .unwrap();
            }
        }

        // call_alpha -> alpha, call_beta -> beta, test_alpha -> call_alpha,
        // test_beta -> call_beta, call_doomed -> doomed
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES
               (1, 2, 1, 'src/caller_alpha.rs::call_alpha', 'src/multi.rs::alpha', 'Calls', 0.9, 1, NULL),
               (2, 3, 1, 'src/caller_beta.rs::call_beta', 'src/multi.rs::beta', 'Calls', 0.9, 1, NULL),
               (3, 4, 2, 'tests/alpha_test.rs::test_alpha', 'src/caller_alpha.rs::call_alpha', 'Calls', 0.9, 1, NULL),
               (4, 5, 3, 'tests/beta_test.rs::test_beta', 'src/caller_beta.rs::call_beta', 'Calls', 0.9, 1, NULL),
               (5, 7, 6, 'src/doomed_caller.rs::call_doomed', 'src/doomed.rs::doomed', 'Calls', 0.9, 1, NULL)",
            [],
        )
        .unwrap();
        conn.close().unwrap();

        crate::codeintel::tests::stamp_current_payload_identity(dir.path());
        (dir, head)
    }

    #[test]
    fn classify_worktree_file_status_covers_porcelain_and_short_codes() {
        assert_eq!(
            classify_worktree_file_status(" M"),
            WorktreeFileKind::Modified
        );
        assert_eq!(
            classify_worktree_file_status("M "),
            WorktreeFileKind::Modified
        );
        assert_eq!(
            classify_worktree_file_status("MM"),
            WorktreeFileKind::Modified
        );
        assert_eq!(
            classify_worktree_file_status("R "),
            WorktreeFileKind::Modified
        );
        assert_eq!(
            classify_worktree_file_status("RM"),
            WorktreeFileKind::Modified
        );
        assert_eq!(
            classify_worktree_file_status(" D"),
            WorktreeFileKind::Deleted
        );
        assert_eq!(
            classify_worktree_file_status("D "),
            WorktreeFileKind::Deleted
        );
        assert_eq!(
            classify_worktree_file_status("MD"),
            WorktreeFileKind::Deleted
        );
        assert_eq!(
            classify_worktree_file_status("AD"),
            WorktreeFileKind::Deleted
        );
        assert_eq!(
            classify_worktree_file_status("D"),
            WorktreeFileKind::Deleted
        );
        assert_eq!(
            classify_worktree_file_status("A "),
            WorktreeFileKind::AddedOrUntracked
        );
        assert_eq!(
            classify_worktree_file_status("AM"),
            WorktreeFileKind::AddedOrUntracked
        );
        assert_eq!(
            classify_worktree_file_status("A"),
            WorktreeFileKind::AddedOrUntracked
        );
        assert_eq!(
            classify_worktree_file_status("??"),
            WorktreeFileKind::AddedOrUntracked
        );
        assert_eq!(
            classify_worktree_file_status("?"),
            WorktreeFileKind::AddedOrUntracked
        );
    }

    #[test]
    fn change_context_impact_seeds_only_touched_hunk_in_multi_symbol_file() {
        let (dir, _head) = multi_symbol_indexed_fixture();
        let root = dir.path().to_str().unwrap();

        // 1-line edit inside `alpha`, leaving `beta` untouched.
        let edited = "pub fn alpha() -> i32 {\n    2\n}\n\npub fn beta() -> i32 {\n    10\n}\n";
        std::fs::write(dir.path().join("src/multi.rs"), edited).unwrap();

        let changes = crate::insights::active_changes(root, None, None);
        assert!(changes.ok, "{changes:?}");
        assert_eq!(changes.files.len(), 1, "{changes:?}");

        let summary = change_context_impact(root, &changes, Some("main")).expect("impact");
        assert_eq!(
            summary.seed_count, 1,
            "1-line edit inside alpha must seed only alpha, not beta: {summary:?}"
        );
        assert!(
            summary
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/caller_alpha.rs::call_alpha"),
            "alpha caller missing: {summary:?}"
        );
        assert!(
            !summary
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/caller_beta.rs::call_beta"),
            "untouched beta caller must not be seeded: {summary:?}"
        );
        assert!(
            summary
                .affected_tests
                .iter()
                .any(|t| t.path == "tests/alpha_test.rs"),
            "alpha test missing: {summary:?}"
        );
        assert!(
            !summary
                .affected_tests
                .iter()
                .any(|t| t.path == "tests/beta_test.rs"),
            "untouched beta test must not appear: {summary:?}"
        );
        let freshness = summary
            .freshness
            .as_ref()
            .expect("impact should carry freshness metadata");
        assert!(freshness.available, "{freshness:?}");
        assert_eq!(freshness.generation_id, Some(1), "{freshness:?}");
        assert!(freshness.pending_count.is_some(), "{freshness:?}");
    }

    #[test]
    fn change_context_impact_handles_modified_added_untracked_and_deleted_files() {
        let (dir, _head) = multi_symbol_indexed_fixture();
        let root = dir.path().to_str().unwrap();

        // Modified (1-line edit in alpha)
        let edited = "pub fn alpha() -> i32 {\n    2\n}\n\npub fn beta() -> i32 {\n    10\n}\n";
        std::fs::write(dir.path().join("src/multi.rs"), edited).unwrap();
        // Staged newly added file
        std::fs::write(dir.path().join("src/added.rs"), "pub fn added() {}\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "src/added.rs"]);
        // Untracked file
        std::fs::write(
            dir.path().join("src/untracked.rs"),
            "pub fn untracked() {}\n",
        )
        .unwrap();
        // Deleted tracked file
        std::fs::remove_file(dir.path().join("src/doomed.rs")).unwrap();

        let changes = crate::insights::active_changes(root, None, None);
        assert!(changes.ok, "{changes:?}");

        let summary = change_context_impact(root, &changes, Some("main")).expect("impact");
        // Deleted file's symbols are seeded so its callers surface, and it is recorded in unattributed.
        assert!(
            summary
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/doomed_caller.rs::call_doomed"),
            "deleted file caller must not be dropped: {summary:?}"
        );
        assert!(
            summary
                .unattributed
                .iter()
                .any(|u| u.path == "src/doomed.rs" && u.reason_kind == "no_post_image_lines"),
            "deleted file must record no_post_image_lines: {summary:?}"
        );
        // Added and untracked files use whole-file ranges (end_line: None) and report file_not_indexed.
        for path in ["src/added.rs", "src/untracked.rs"] {
            assert!(
                summary.unattributed.iter().any(|u| {
                    u.path == path && u.reason_kind == "file_not_indexed" && u.end_line.is_none()
                }),
                "expected whole-file unattributed entry for {path}: {summary:?}"
            );
        }
        // Modified file still seeds only alpha, not beta.
        assert!(
            summary
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/caller_alpha.rs::call_alpha"),
            "{summary:?}"
        );
        assert!(
            !summary
                .impacted
                .iter()
                .any(|s| s.qualified_name == "src/caller_beta.rs::call_beta"),
            "untouched beta caller must not be seeded: {summary:?}"
        );
    }

    #[test]
    fn change_context_impact_falls_back_honestly_when_diff_exceeds_cap() {
        let (dir, _head) = multi_symbol_indexed_fixture();
        let root = dir.path().to_str().unwrap();

        let edited = "pub fn alpha() -> i32 {\n    2\n}\n\npub fn beta() -> i32 {\n    10\n}\n";
        std::fs::write(dir.path().join("src/multi.rs"), edited).unwrap();

        let changes = crate::insights::active_changes(root, None, None);
        assert!(changes.ok, "{changes:?}");

        // Force diff cap refusal with a 16-byte cap.
        let summary =
            change_context_impact_with_diff_cap(root, &changes, Some("main"), 16).expect("impact");
        assert!(summary.truncated, "{summary:?}");
        assert!(!summary.complete, "{summary:?}");
        assert!(
            summary
                .walk_incomplete
                .as_deref()
                .is_some_and(|w| w.contains("byte cap")),
            "expected byte-cap fallback note in walk_incomplete: {summary:?}"
        );
        // Whole-file fallback seeds both alpha and beta.
        assert_eq!(summary.seed_count, 2, "{summary:?}");
    }
}
