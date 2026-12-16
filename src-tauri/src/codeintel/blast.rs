//! "These lines changed — what depends on them?" — `dc_regress::blast` wired
//! into `codeintel`.
//!
//! Mirrors [`super::suspects`] in the forward direction: instead of walking
//! outbound from a symptom to commits, [`blast_report`] walks inbound from a
//! revision window (`since..indexed_head`) or explicit file/line target (`at`)
//! to impacted symbols, files, modules, affected tests, recent owners, and
//! unattributed ranges (preserving lower-bound honesty whenever lines fall
//! outside indexed symbols or a walk stops at a cap).

use dc_regress::change::{parse_location, ChangeSet, WHOLE_FILE_END_LINE};
use dc_regress::{BlastReport, TestSignal, UnattributedReason, Unavailable};
use serde::{Deserialize, Serialize};

use super::suspects::MAX_CONE_DEPTH;
use super::{open_repo_map_with_stacked, resolve_repo, CodeintelResponse};

/// Deepest inbound walk this surface permits (matches `suspects::MAX_CONE_DEPTH`).
pub const MAX_BLAST_DEPTH: u32 = MAX_CONE_DEPTH;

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
    /// `basis_mismatch`, `beyond_end_of_file`, or `content_unavailable`.
    pub reason_kind: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nearest_symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_away: Option<u32>,
}

/// One symbol reached by the inbound walk from the seeds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelBlastImpactedSymbol {
    pub qualified_name: String,
    pub file_path: String,
    pub distance: u32,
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

fn unattributed_reason_kind(reason: &UnattributedReason) -> &'static str {
    match reason {
        UnattributedReason::OutsideEverySymbol { .. } => "outside_every_symbol",
        UnattributedReason::FileNotIndexed => "file_not_indexed",
        UnattributedReason::NoPostImageLines { .. } => "no_post_image_lines",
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
                UnattributedReason::OutsideEverySymbol {
                    nearest_symbol,
                    lines_away,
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

/// Evaluates a revision range `since..until_rev` using exact line-level diff hunks
/// (`dc_regress::change::changes_between_with_program`) in a single `StoreGraph`
/// open and `dc_regress::blast` walk, sharing [`blast_report`]'s exact repo
/// resolution, stacked overlay, depth bounds, and [`to_payload`] conversion.
#[cfg(feature = "research-semantic-collision")]
pub(crate) fn blast_for_revision_range(
    repo_path: &str,
    since: &str,
    until_rev: &str,
    depth: u32,
) -> CodeintelBlastPayload {
    let label = format!("{since}..{until_rev}");
    if depth == 0 || depth > MAX_BLAST_DEPTH {
        return refused(
            label,
            format!("`depth` must be between 1 and {MAX_BLAST_DEPTH}; got {depth}"),
        );
    }
    let repo = match resolve_repo(repo_path) {
        Ok(repo) => repo,
        Err(reason) => return refused(label, reason.into_message()),
    };
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(reason) => return refused(label, reason.into_message()),
    };
    let graph =
        match dc_regress_store::StoreGraph::new_with_stacked(&store, stacked.as_ref(), &repo) {
            Ok(graph) => graph,
            Err(error) => {
                return refused(label, format!("Could not read the code graph: {error}"));
            }
        };
    let Some(until) = graph.indexed_head().map(str::to_string) else {
        return refused(
            label,
            "This map records no commit it was built at, so diff lines cannot be matched \
             to graph spans. Rebuild the index inside a git checkout.",
        );
    };
    let change = match dc_regress::change::changes_between_with_program(
        std::ffi::OsStr::new("git"),
        &repo,
        since,
        until_rev,
    ) {
        Ok(change) => change,
        Err(refusal) => return refused(label, refusal.describe()),
    };
    let report = dc_regress::blast::blast_change_with_program(
        std::ffi::OsStr::new("git"),
        &repo,
        &graph,
        &change,
        &label,
        &until,
        depth,
    );
    to_payload(report, &until)
}

/// Opens `StoreGraph` once and invokes `f` with a reusable closure that runs
/// `dc_regress::blast::blast_change_with_program` over exact line-level diff
/// hunks (`since..until_rev`) without re-reading the full symbol table on every pair.
#[cfg(feature = "research-semantic-collision")]
pub(crate) fn with_warm_blast_session<T, F>(repo_path: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&mut dyn FnMut(&str, &str, u32) -> CodeintelBlastPayload) -> T,
{
    let repo = resolve_repo(repo_path).map_err(|r| r.into_message())?;
    let (store, stacked) = open_repo_map_with_stacked(repo_path).map_err(|r| r.into_message())?;
    let graph = dc_regress_store::StoreGraph::new_with_stacked(&store, stacked.as_ref(), &repo)
        .map_err(|e| format!("Could not read the code graph: {e}"))?;
    let until = graph.indexed_head().map(str::to_string).ok_or_else(|| {
        "This map records no commit it was built at, so diff lines cannot be matched \
         to graph spans. Rebuild the index inside a git checkout."
            .to_string()
    })?;
    let mut eval = |since: &str, until_rev: &str, depth: u32| -> CodeintelBlastPayload {
        let label = format!("{since}..{until_rev}");
        if depth == 0 || depth > MAX_BLAST_DEPTH {
            return refused(
                label,
                format!("`depth` must be between 1 and {MAX_BLAST_DEPTH}; got {depth}"),
            );
        }
        let change = match dc_regress::change::changes_between_with_program(
            std::ffi::OsStr::new("git"),
            &repo,
            since,
            until_rev,
        ) {
            Ok(change) => change,
            Err(refusal) => return refused(label, refusal.describe()),
        };
        let report = dc_regress::blast::blast_change_with_program(
            std::ffi::OsStr::new("git"),
            &repo,
            &graph,
            &change,
            &label,
            &until,
            depth,
        );
        to_payload(report, &until)
    };
    Ok(f(&mut eval))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dc_regress::{
        AffectedTestFile, FileChange, ImpactedFile, ImpactedModule, ImpactedSymbol, Owner,
        SeedSymbol, UnattributedChange,
    };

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
