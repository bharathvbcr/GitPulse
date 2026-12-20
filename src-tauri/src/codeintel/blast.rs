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

/// Computes a bounded, fail-open [`ChangeImpactSummary`] for `waylode_change_context`
/// using Waylode's `StackedStore`-aware blast layer over dirty working-tree files
/// or branch changes ahead of the base branch.
pub fn change_context_impact(
    worktree_path: &str,
    changes: &crate::insights::ActiveChanges,
    branch: Option<&str>,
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

    let depth = CHANGE_CONTEXT_IMPACT_DEPTH;
    let budget = Budget::within(CHANGE_CONTEXT_IMPACT_BUDGET);

    let report = if !changes.files.is_empty() {
        let included = changes.files.len().min(CHANGE_CONTEXT_IMPACT_MAX_FILES);
        let mut files = Vec::with_capacity(included);
        for file in changes.files.iter().take(included) {
            let (status, ranges) = match file.status_code.as_str() {
                "D" => (ChangeStatus::Deleted, Vec::new()),
                "A" | "?" => (
                    ChangeStatus::Added,
                    vec![ChangedRange {
                        start_line: 1,
                        end_line: WHOLE_FILE_END_LINE,
                        deletion_only: false,
                    }],
                ),
                _ => (
                    ChangeStatus::Modified,
                    vec![ChangedRange {
                        start_line: 1,
                        end_line: WHOLE_FILE_END_LINE,
                        deletion_only: false,
                    }],
                ),
            };
            files.push(FileChange {
                path: file.path.clone(),
                renamed_from: None,
                status,
                ranges,
            });
        }
        let capped = changes.files.len() > included || changes.truncated;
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

    let mut truncated = payload.response.truncated;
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

    Ok(ChangeImpactSummary {
        change: payload.change,
        complete: payload.complete,
        truncated,
        depth,
        seed_count,
        impacted_symbols_total,
        impacted_files_count,
        unattributed_count,
        impacted,
        affected_tests,
        unattributed,
        walk_incomplete: payload.response.walk_incomplete,
        indexed_head: Some(until),
        stacked_overlay,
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
}
