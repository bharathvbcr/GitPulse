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

/// Maximum number of hunks evaluated in a single `cmd_codeintel_hunk_impact` IPC call.
///
/// Hunks beyond this cap are reported explicitly in `scope.refusals` and
/// `response.walk_incomplete` rather than dropped silently.
pub const MAX_HUNK_IMPACT_BATCH: usize = 32;

/// Hunk line coordinates were verified against `indexed_head`.
pub const BASIS_MODE_EXACT: &str = "exact";

/// Diff head differed from `indexed_head`; reach is a whole-file estimate at
/// `indexed_head` and must never be folded into exact hunk lower bounds.
pub const BASIS_MODE_FILE_FALLBACK: &str = "file_fallback";

/// Diff came from an uncommitted working tree; post-image line numbers are
/// approximate matches against `indexed_head`.
pub const BASIS_MODE_UNCOMMITTED_APPROXIMATION: &str = "uncommitted_approximation";

/// One diff hunk line range requested for hunk-level blast analysis.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeintelHunkRange {
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
}

/// Per-hunk blast impact summary returned by [`hunk_impact_batch_with_cancel`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelHunkImpactItem {
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub complete: bool,
    /// Attribution basis for this hunk: `exact`, `file_fallback`, or
    /// `uncommitted_approximation`.
    pub basis_mode: String,
    pub seeds: Vec<CodeintelBlastSeed>,
    /// Direct inbound callers at hop distance 1.
    pub direct_callers: u32,
    /// Total inbound impacted symbols across all walked hops.
    pub impacted_count: u32,
    pub impacted: Vec<CodeintelBlastImpactedSymbol>,
    pub affected_tests: Vec<CodeintelBlastTest>,
    /// Worst module test signal for this hunk (`changed`, `stale`, `none`, `na`, or `unavailable`).
    pub test_signal: String,
    pub modules: Vec<CodeintelBlastModule>,
    pub unattributed: Vec<CodeintelBlastUnattributed>,
    pub refusals: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
}

/// Batch hunk-impact response preserving per-hunk attribution alongside
/// change-set roll-ups for `BlastRadiusPanel`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelHunkImpactPayload {
    pub response: CodeintelResponse<CodeintelHunkImpactItem>,
    pub complete: bool,
    pub hunks: Vec<CodeintelHunkImpactItem>,
    pub impacted: Vec<CodeintelBlastImpactedSymbol>,
    pub affected_tests: Vec<CodeintelBlastTest>,
    pub modules: Vec<CodeintelBlastModule>,
    pub unattributed: Vec<CodeintelBlastUnattributed>,
    pub scope: Option<CodeintelBlastScope>,
}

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

fn short_sha(sha: &str) -> &str {
    let trimmed = sha.trim();
    if trimmed.len() > 8 {
        &trimmed[..8]
    } else {
        trimmed
    }
}

fn head_matches_indexed(requested: &str, indexed: &str) -> bool {
    let req = requested.trim();
    let idx = indexed.trim();
    if req.is_empty() || idx.is_empty() {
        return true;
    }
    if req.eq_ignore_ascii_case(idx) {
        return true;
    }
    let min_prefix = 7;
    if req.len() >= min_prefix && idx.len() >= min_prefix {
        let req_lower = req.to_ascii_lowercase();
        let idx_lower = idx.to_ascii_lowercase();
        return idx_lower.starts_with(&req_lower) || req_lower.starts_with(&idx_lower);
    }
    false
}

fn signal_severity(signal: &str) -> u8 {
    match signal {
        "stale" => 4,
        "none" => 3,
        "changed" => 2,
        "unavailable" => 1,
        _ => 0,
    }
}

fn pick_hunk_test_signal(modules: &[CodeintelBlastModule]) -> String {
    if modules.is_empty() {
        return "unavailable".to_string();
    }
    // Prefer changed modules first; fall back to all impacted modules.
    let changed_iter = modules.iter().filter(|m| m.changed);
    let best_changed = changed_iter.max_by_key(|m| signal_severity(&m.test_signal));
    if let Some(m) = best_changed {
        return m.test_signal.clone();
    }
    modules
        .iter()
        .max_by_key(|m| signal_severity(&m.test_signal))
        .map(|m| m.test_signal.clone())
        .unwrap_or_else(|| "unavailable".to_string())
}

fn refused_hunk_batch(reason: impl Into<String>) -> CodeintelHunkImpactPayload {
    CodeintelHunkImpactPayload {
        response: CodeintelResponse::unavailable(reason),
        complete: false,
        hunks: Vec::new(),
        impacted: Vec::new(),
        affected_tests: Vec::new(),
        modules: Vec::new(),
        unattributed: Vec::new(),
        scope: None,
    }
}

fn payload_to_hunk_item(
    hunk: &CodeintelHunkRange,
    payload: CodeintelBlastPayload,
    basis_mode: &str,
) -> CodeintelHunkImpactItem {
    let direct_callers = payload
        .impacted
        .iter()
        .filter(|sym| sym.distance == 1)
        .count() as u32;
    let impacted_count = payload.impacted.len() as u32;
    let test_signal = pick_hunk_test_signal(&payload.modules);
    let mut refusals = payload
        .scope
        .as_ref()
        .map(|s| s.refusals.clone())
        .unwrap_or_default();
    if !payload.response.available {
        if let Some(reason) = payload.response.reason.as_deref() {
            if !refusals.iter().any(|r| r == reason) {
                refusals.push(reason.to_string());
            }
        }
    }
    let walk_incomplete = payload.response.walk_incomplete.or_else(|| {
        if !payload.response.available {
            payload.response.reason.clone()
        } else {
            None
        }
    });
    CodeintelHunkImpactItem {
        file_path: hunk.file_path.clone(),
        start_line: hunk.start_line,
        end_line: hunk.end_line,
        complete: payload.complete && payload.response.available,
        basis_mode: basis_mode.to_string(),
        seeds: payload.seeds,
        direct_callers,
        impacted_count,
        impacted: payload.impacted,
        affected_tests: payload.affected_tests,
        test_signal,
        modules: payload.modules,
        unattributed: payload.unattributed,
        refusals,
        walk_incomplete,
    }
}

/// Evaluates a batch of diff hunks against `dc_regress::blast` in a single
/// repository/graph open, with cooperative cancellation and an explicit batch cap.
///
/// When `head_sha` is supplied and differs from `graph.indexed_head()`, each
/// hunk receives `basis_mode = "file_fallback"` and a `basis_mismatch`
/// unattributed entry naming both commits, plus cached file-level estimate
/// reach where the file is indexed at `indexed_head`. File-fallback symbols are
/// excluded from the batch-level exact `impacted` roll-up so whole-file reach
/// never inflates hunk lower bounds.
///
/// When `working_tree` is true (uncommitted local diff), evaluated hunks are
/// tagged `basis_mode = "uncommitted_approximation"` so reviewers see that
/// post-image line numbers are approximate matches against `indexed_head`.
pub fn hunk_impact_batch_with_cancel(
    repo_path: &str,
    hunks: &[CodeintelHunkRange],
    head_sha: Option<&str>,
    depth: Option<u32>,
    cancel: Option<devmap_query::Cancel>,
    working_tree: bool,
) -> CodeintelHunkImpactPayload {
    if let Some(depth) = depth {
        if depth == 0 || depth > MAX_BLAST_DEPTH {
            return refused_hunk_batch(format!(
                "`depth` must be between 1 and {MAX_BLAST_DEPTH}; got {depth}"
            ));
        }
    }

    if hunks.is_empty() {
        let response = CodeintelResponse::ok(Vec::new(), 0, 0, false);
        return CodeintelHunkImpactPayload {
            response,
            complete: true,
            hunks: Vec::new(),
            impacted: Vec::new(),
            affected_tests: Vec::new(),
            modules: Vec::new(),
            unattributed: Vec::new(),
            scope: None,
        };
    }

    if cancel
        .as_ref()
        .is_some_and(devmap_query::Cancel::is_cancelled)
    {
        return refused_hunk_batch("query cancelled");
    }

    let repo = match resolve_repo(repo_path) {
        Ok(repo) => repo,
        Err(reason) => return refused_hunk_batch(reason.into_message()),
    };
    let (store, stacked) = match open_repo_map_with_stacked(repo_path) {
        Ok(pair) => pair,
        Err(reason) => return refused_hunk_batch(reason.into_message()),
    };
    let graph =
        match dc_regress_store::StoreGraph::new_with_stacked(&store, stacked.as_ref(), &repo) {
            Ok(graph) => graph,
            Err(error) => {
                return refused_hunk_batch(format!("Could not read the code graph: {error}"));
            }
        };

    let Some(until) = graph.indexed_head().map(str::to_string) else {
        return refused_hunk_batch(
            "This map records no commit it was built at, so diff lines cannot be matched \
             to graph spans. Rebuild the index inside a git checkout.",
        );
    };

    let effective_depth = depth.unwrap_or(dc_regress::DEFAULT_BLAST_DEPTH);
    let requested_head = head_sha.map(str::trim).filter(|s| !s.is_empty());
    let head_mismatched = requested_head.is_some_and(|req| !head_matches_indexed(req, &until));

    let total_requested = hunks.len();
    let capped_count = total_requested.min(MAX_HUNK_IMPACT_BATCH);
    let omitted_hunks = total_requested.saturating_sub(capped_count);

    let mut items: Vec<CodeintelHunkImpactItem> = Vec::with_capacity(capped_count);
    let mut all_refusals: Vec<String> = Vec::new();
    let mut all_complete = omitted_hunks == 0 && !head_mismatched && !working_tree;

    if omitted_hunks > 0 {
        all_refusals.push(format!(
            "batch capped at {MAX_HUNK_IMPACT_BATCH} hunks; {omitted_hunks} hunk(s) omitted"
        ));
    }

    if let (true, Some(req)) = (head_mismatched, requested_head) {
        all_refusals.push(format!(
            "basis_mismatch: index is at {} while diff head is {}; using file-level estimate at indexed HEAD",
            short_sha(&until),
            short_sha(req)
        ));
    } else if working_tree {
        all_refusals.push(format!(
            "working_tree_approximation: uncommitted line numbers are approximate matches against indexed HEAD {}",
            short_sha(&until)
        ));
    }

    // Cache file-level fallback blast payloads when `head_mismatched` is true so
    // multiple hunks in the same file share a single graph walk.
    let mut file_fallback_cache: std::collections::HashMap<String, CodeintelBlastPayload> =
        std::collections::HashMap::new();

    for hunk in &hunks[..capped_count] {
        if cancel
            .as_ref()
            .is_some_and(devmap_query::Cancel::is_cancelled)
        {
            all_complete = false;
            if !all_refusals.iter().any(|r| r == "query cancelled") {
                all_refusals.push("query cancelled".to_string());
            }
            break;
        }

        let budget = match cancel.clone() {
            Some(c) => dc_regress::Budget::default().with_cancel(move || c.is_cancelled()),
            None => dc_regress::Budget::default(),
        };

        let path = hunk.file_path.trim();
        if path.is_empty() {
            let reason = "hunk file_path is empty".to_string();
            all_complete = false;
            all_refusals.push(reason.clone());
            items.push(CodeintelHunkImpactItem {
                file_path: hunk.file_path.clone(),
                start_line: hunk.start_line,
                end_line: hunk.end_line,
                complete: false,
                basis_mode: if working_tree {
                    BASIS_MODE_UNCOMMITTED_APPROXIMATION.to_string()
                } else {
                    BASIS_MODE_EXACT.to_string()
                },
                seeds: Vec::new(),
                direct_callers: 0,
                impacted_count: 0,
                impacted: Vec::new(),
                affected_tests: Vec::new(),
                test_signal: "unavailable".to_string(),
                modules: Vec::new(),
                unattributed: Vec::new(),
                refusals: vec![reason.clone()],
                walk_incomplete: Some(reason),
            });
            continue;
        }

        if head_mismatched {
            let req = requested_head.unwrap_or_default();
            let fallback = file_fallback_cache
                .entry(path.to_string())
                .or_insert_with(|| {
                    let change = ChangeSet::at(path, 1, WHOLE_FILE_END_LINE);
                    let report = dc_regress::blast::blast_change_bounded(
                        std::ffi::OsStr::new("git"),
                        &repo,
                        &graph,
                        &change,
                        path,
                        &until,
                        effective_depth,
                        &budget,
                    );
                    to_payload(report, &until)
                })
                .clone();

            let mismatch_reason = format!(
                "Index built at {} while diff head is {}; exact line spans could not be verified (file-level estimate at indexed HEAD shown where indexed)",
                short_sha(&until),
                short_sha(req)
            );
            let mut item = payload_to_hunk_item(hunk, fallback, BASIS_MODE_FILE_FALLBACK);
            // Exact hunk seeds are not trusted across a head mismatch.
            item.seeds.clear();
            item.complete = false;
            item.unattributed.insert(
                0,
                CodeintelBlastUnattributed {
                    path: path.to_string(),
                    start_line: hunk.start_line.max(1),
                    end_line: Some(hunk.end_line.max(hunk.start_line.max(1))),
                    reason_kind: "basis_mismatch".to_string(),
                    reason: mismatch_reason.clone(),
                    nearest_symbol: None,
                    lines_away: None,
                },
            );
            if !item.refusals.iter().any(|r| r == &mismatch_reason) {
                item.refusals.push(mismatch_reason.clone());
            }
            item.walk_incomplete = Some(match item.walk_incomplete {
                Some(existing) if !existing.is_empty() => format!("{mismatch_reason}; {existing}"),
                _ => mismatch_reason,
            });
            items.push(item);
            continue;
        }

        if hunk.start_line == 0 {
            let reason = "deletion-only hunk has no post-image lines to attribute".to_string();
            all_complete = false;
            items.push(CodeintelHunkImpactItem {
                file_path: path.to_string(),
                start_line: hunk.start_line,
                end_line: hunk.end_line,
                complete: false,
                basis_mode: if working_tree {
                    BASIS_MODE_UNCOMMITTED_APPROXIMATION.to_string()
                } else {
                    BASIS_MODE_EXACT.to_string()
                },
                seeds: Vec::new(),
                direct_callers: 0,
                impacted_count: 0,
                impacted: Vec::new(),
                affected_tests: Vec::new(),
                test_signal: "unavailable".to_string(),
                modules: Vec::new(),
                unattributed: vec![CodeintelBlastUnattributed {
                    path: path.to_string(),
                    start_line: 1,
                    end_line: None,
                    reason_kind: "no_post_image_lines".to_string(),
                    reason: reason.clone(),
                    nearest_symbol: None,
                    lines_away: None,
                }],
                refusals: vec![reason.clone()],
                walk_incomplete: Some(reason),
            });
            continue;
        }

        let start = hunk.start_line;
        let end = hunk.end_line.max(start);
        let label = format!("{path}:{start}-{end}");
        let change = ChangeSet::at(path, start, end);
        let report = dc_regress::blast::blast_change_bounded(
            std::ffi::OsStr::new("git"),
            &repo,
            &graph,
            &change,
            &label,
            &until,
            effective_depth,
            &budget,
        );
        let payload = to_payload(report, &until);
        let basis_mode = if working_tree {
            BASIS_MODE_UNCOMMITTED_APPROXIMATION
        } else {
            BASIS_MODE_EXACT
        };
        let mut item = payload_to_hunk_item(hunk, payload, basis_mode);
        if working_tree {
            let approx_note = format!(
                "Uncommitted working-tree line numbers are approximate matches against indexed HEAD {}",
                short_sha(&until)
            );
            item.complete = false;
            item.walk_incomplete = Some(match item.walk_incomplete {
                Some(existing) if !existing.is_empty() => format!("{approx_note}; {existing}"),
                _ => approx_note,
            });
        }
        if !item.complete {
            all_complete = false;
        }
        for r in &item.refusals {
            if !all_refusals.iter().any(|existing| existing == r) {
                all_refusals.push(r.clone());
            }
        }
        items.push(item);
    }

    // Aggregate deduplicated change-set roll-ups across all evaluated hunks.
    let mut impacted_map: std::collections::BTreeMap<String, CodeintelBlastImpactedSymbol> =
        std::collections::BTreeMap::new();
    let mut tests_map: std::collections::BTreeMap<String, CodeintelBlastTest> =
        std::collections::BTreeMap::new();
    let mut modules_map: std::collections::BTreeMap<String, CodeintelBlastModule> =
        std::collections::BTreeMap::new();
    let mut unattributed_all: Vec<CodeintelBlastUnattributed> = Vec::new();
    let mut changed_files_set: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    let mut seed_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    for item in &items {
        changed_files_set.insert(item.file_path.clone());
        for seed in &item.seeds {
            seed_names.insert(seed.qualified_name.clone());
        }
        // Keep file-level fallback estimates out of exact hunk lower-bound roll-ups;
        // reviewers inspect them per-hunk as indexed-HEAD estimates.
        if item.basis_mode != BASIS_MODE_FILE_FALLBACK {
            for sym in &item.impacted {
                impacted_map
                    .entry(sym.qualified_name.clone())
                    .and_modify(|existing| {
                        if sym.distance < existing.distance {
                            existing.distance = sym.distance;
                        }
                    })
                    .or_insert_with(|| sym.clone());
            }
        }
        for test in &item.affected_tests {
            tests_map
                .entry(test.path.clone())
                .and_modify(|existing| {
                    if test.distance < existing.distance {
                        existing.distance = test.distance;
                    }
                })
                .or_insert_with(|| test.clone());
        }
        for module in &item.modules {
            modules_map
                .entry(module.path.clone())
                .and_modify(|existing| {
                    existing.files = existing.files.max(module.files);
                    existing.symbols = existing.symbols.max(module.symbols);
                    existing.nearest_distance =
                        existing.nearest_distance.min(module.nearest_distance);
                    existing.changed = existing.changed || module.changed;
                    if signal_severity(&module.test_signal) > signal_severity(&existing.test_signal)
                    {
                        existing.test_signal = module.test_signal.clone();
                    }
                })
                .or_insert_with(|| module.clone());
        }
        for unattr in &item.unattributed {
            if !unattributed_all.contains(unattr) {
                unattributed_all.push(unattr.clone());
            }
        }
    }

    let mut impacted: Vec<CodeintelBlastImpactedSymbol> = impacted_map.into_values().collect();
    impacted.sort_by(|a, b| {
        a.distance
            .cmp(&b.distance)
            .then_with(|| a.qualified_name.cmp(&b.qualified_name))
    });

    let mut affected_tests: Vec<CodeintelBlastTest> = tests_map.into_values().collect();
    affected_tests.sort_by(|a, b| {
        a.distance
            .cmp(&b.distance)
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut modules: Vec<CodeintelBlastModule> = modules_map.into_values().collect();
    modules.sort_by(|a, b| {
        b.changed
            .cmp(&a.changed)
            .then_with(|| a.nearest_distance.cmp(&b.nearest_distance))
            .then_with(|| a.path.cmp(&b.path))
    });

    if !unattributed_all.is_empty() {
        all_complete = false;
    }

    let scope = CodeintelBlastScope {
        indexed_head: until,
        change: format!("{} hunk(s)", total_requested),
        changed_files_count: changed_files_set.len() as u32,
        seed_count: seed_names.len() as u32,
        unattributed_count: unattributed_all.len() as u32,
        refusals: all_refusals.clone(),
    };

    let shown = items.len() as u32;
    let total = total_requested as u32;
    let truncated = omitted_hunks > 0 || items.len() < capped_count;
    let mut response = CodeintelResponse::ok(items.clone(), total, shown, truncated);
    if !all_refusals.is_empty() {
        response.walk_incomplete = Some(all_refusals.join("; "));
    }

    CodeintelHunkImpactPayload {
        response,
        complete: all_complete,
        hunks: items,
        impacted,
        affected_tests,
        modules,
        unattributed: unattributed_all,
        scope: Some(scope),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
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

    #[test]
    fn hunk_impact_batch_resolves_seeds_tests_and_unattributed_reasons_in_one_call() {
        let (_sandbox, _anchor, lane, _c1, _c2, _devmap) =
            super::super::tests::stacked_regress_fixture();
        let lane_str = lane.to_str().unwrap();

        let hunks = vec![
            CodeintelHunkRange {
                file_path: "src/lib.rs".into(),
                start_line: 1,
                end_line: 3,
            },
            CodeintelHunkRange {
                file_path: "src/unindexed_ghost.rs".into(),
                start_line: 1,
                end_line: 3,
            },
            CodeintelHunkRange {
                file_path: "src/lib.rs".into(),
                start_line: 999,
                end_line: 1005,
            },
        ];

        let payload = hunk_impact_batch_with_cancel(lane_str, &hunks, None, None, None, false);
        assert!(payload.response.available, "{:?}", payload.response.reason);
        assert_eq!(payload.hunks.len(), 3);
        assert!(
            !payload.complete,
            "unattributed hunks must mark batch incomplete"
        );

        // Hunk 0: indexed symbol with callers and affected tests.
        let h0 = &payload.hunks[0];
        assert_eq!(h0.basis_mode, BASIS_MODE_EXACT);
        assert!(
            !h0.seeds.is_empty(),
            "expected attributed seed for src/lib.rs:1-3"
        );
        assert!(
            h0.impacted_count > 0,
            "expected inbound impacted symbols for src/lib.rs:1-3"
        );
        assert!(
            h0.affected_tests
                .iter()
                .any(|t| t.path == "tests/delta_test.rs"),
            "expected tests/delta_test.rs in hunk affected_tests: {:?}",
            h0.affected_tests
        );

        // Hunk 1: unindexed file reports exact `file_not_indexed` reason.
        let h1 = &payload.hunks[1];
        assert!(!h1.complete);
        assert!(
            h1.unattributed
                .iter()
                .any(|u| u.reason_kind == "file_not_indexed"),
            "expected file_not_indexed for ghost file: {:?}",
            h1.unattributed
        );

        // Hunk 2: lines past EOF report `beyond_end_of_file`.
        let h2 = &payload.hunks[2];
        assert!(!h2.complete);
        assert!(
            h2.unattributed
                .iter()
                .any(|u| u.reason_kind == "beyond_end_of_file"),
            "expected beyond_end_of_file for line 999: {:?}",
            h2.unattributed
        );

        // Batch-level roll-ups include affected tests and unattributed ranges.
        assert!(!payload.affected_tests.is_empty());
        assert!(payload.unattributed.len() >= 2);
        assert!(payload.scope.as_ref().unwrap().unattributed_count >= 2);
    }

    #[test]
    fn hunk_impact_batch_detects_basis_mismatch_and_uses_file_fallback() {
        let (_sandbox, _anchor, lane, _c1, _c2, _devmap) =
            super::super::tests::stacked_regress_fixture();
        let lane_str = lane.to_str().unwrap();

        let hunks = vec![CodeintelHunkRange {
            file_path: "src/lib.rs".into(),
            start_line: 1,
            end_line: 3,
        }];

        let payload = hunk_impact_batch_with_cancel(
            lane_str,
            &hunks,
            Some("deadbeefcafe1234567890"),
            None,
            None,
            false,
        );
        assert!(payload.response.available, "{:?}", payload.response.reason);
        assert!(!payload.complete);
        assert_eq!(payload.hunks.len(), 1);
        let h0 = &payload.hunks[0];
        assert!(!h0.complete);
        assert_eq!(
            h0.basis_mode, BASIS_MODE_FILE_FALLBACK,
            "head mismatch must tag item basis_mode as file_fallback"
        );
        assert!(
            h0.seeds.is_empty(),
            "exact hunk seeds must not be asserted across a head mismatch"
        );
        assert!(
            h0.unattributed
                .iter()
                .any(|u| u.reason_kind == "basis_mismatch" && u.reason.contains("deadbeef")),
            "expected basis_mismatch naming PR head: {:?}",
            h0.unattributed
        );
        // File-level fallback should still surface reach on the hunk item,
        // while staying excluded from exact batch lower-bound impacted totals.
        assert!(
            h0.impacted_count > 0,
            "expected file-level fallback reach on indexed file"
        );
        assert!(
            payload.impacted.is_empty(),
            "file_fallback symbols must not be folded into exact batch impacted roll-up"
        );
        assert!(payload
            .scope
            .as_ref()
            .unwrap()
            .refusals
            .iter()
            .any(|r| r.contains("basis_mismatch")));
    }

    #[test]
    fn hunk_impact_batch_tags_working_tree_requests_as_uncommitted_approximation() {
        let (_sandbox, _anchor, lane, _c1, _c2, _devmap) =
            super::super::tests::stacked_regress_fixture();
        let lane_str = lane.to_str().unwrap();

        let hunks = vec![CodeintelHunkRange {
            file_path: "src/lib.rs".into(),
            start_line: 1,
            end_line: 3,
        }];

        let payload = hunk_impact_batch_with_cancel(lane_str, &hunks, None, None, None, true);
        assert!(payload.response.available, "{:?}", payload.response.reason);
        assert!(!payload.complete);
        assert_eq!(payload.hunks.len(), 1);
        let h0 = &payload.hunks[0];
        assert_eq!(
            h0.basis_mode, BASIS_MODE_UNCOMMITTED_APPROXIMATION,
            "working-tree requests must tag basis_mode as uncommitted_approximation"
        );
        assert!(!h0.complete);
        assert!(h0
            .walk_incomplete
            .as_deref()
            .is_some_and(|w| w.contains("approximate")));
        assert!(payload
            .scope
            .as_ref()
            .unwrap()
            .refusals
            .iter()
            .any(|r| r.contains("working_tree_approximation")));
    }

    #[test]
    fn hunk_impact_batch_caps_size_and_reports_omitted_hunks_in_refusals() {
        let (_sandbox, _anchor, lane, _c1, _c2, _devmap) =
            super::super::tests::stacked_regress_fixture();
        let lane_str = lane.to_str().unwrap();

        let hunks: Vec<CodeintelHunkRange> = (0..(MAX_HUNK_IMPACT_BATCH + 4))
            .map(|i| CodeintelHunkRange {
                file_path: "src/lib.rs".into(),
                start_line: 1 + (i as u32 % 3),
                end_line: 1 + (i as u32 % 3),
            })
            .collect();

        let payload = hunk_impact_batch_with_cancel(lane_str, &hunks, None, Some(1), None, false);
        assert!(payload.response.available, "{:?}", payload.response.reason);
        assert_eq!(payload.hunks.len(), MAX_HUNK_IMPACT_BATCH);
        assert!(!payload.complete);
        assert!(payload.response.truncated);
        assert_eq!(payload.response.total, (MAX_HUNK_IMPACT_BATCH + 4) as u32);
        assert_eq!(payload.response.shown, MAX_HUNK_IMPACT_BATCH as u32);
        assert!(payload
            .scope
            .as_ref()
            .unwrap()
            .refusals
            .iter()
            .any(|r| r.contains("4 hunk(s) omitted")));
    }

    #[test]
    fn hunk_impact_batch_respects_cooperative_cancellation_and_depth_bounds() {
        let cancel = devmap_query::Cancel::new();
        cancel.cancel();
        let hunks = vec![CodeintelHunkRange {
            file_path: "src/shared.rs".into(),
            start_line: 1,
            end_line: 2,
        }];
        let cancelled = hunk_impact_batch_with_cancel(
            "/nonexistent-repo",
            &hunks,
            None,
            None,
            Some(cancel),
            false,
        );
        assert!(!cancelled.response.available);
        assert!(!cancelled.complete);
        assert!(cancelled
            .response
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("cancelled")));

        let bad_depth =
            hunk_impact_batch_with_cancel("/nonexistent-repo", &hunks, None, Some(0), None, false);
        assert!(!bad_depth.response.available);
        assert!(bad_depth
            .response
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("depth")));
    }

    fn in_process_hunk_impact_fixture() -> (tempfile::TempDir, String) {
        let repo = super::super::tests::repo_with_one_generation();
        let callee_src = "pub fn probe_callee() {}\n";
        std::fs::write(repo.path().join("src/callee.rs"), callee_src).expect("write callee");

        let status = std::process::Command::new("git")
            .args(["add", "src/caller.rs", "src/callee.rs"])
            .current_dir(repo.path())
            .status_locked()
            .expect("git add");
        assert!(status.success(), "git add failed");
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "seed fixture",
            ])
            .current_dir(repo.path())
            .status_locked()
            .expect("git commit");
        assert!(status.success(), "git commit failed");

        let head_out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo.path())
            .output_locked()
            .expect("git rev-parse HEAD");
        assert!(head_out.status.success());
        let head_sha = String::from_utf8(head_out.stdout)
            .expect("utf8 head")
            .trim()
            .to_string();

        let conn = rusqlite::Connection::open(super::super::map_path(repo.path()))
            .expect("open fixture db");
        conn.execute("UPDATE generations SET head_sha = ?1", [&head_sha])
            .expect("update generation head");
        conn.execute("UPDATE build_history SET head_sha = ?1", [&head_sha])
            .expect("update build_history head");
        let callee_hash = devmap_extract::source_identity(callee_src) as i64;
        conn.execute(
            "UPDATE file_payloads SET content_hash = ?1 WHERE file_id = 2",
            [callee_hash],
        )
        .expect("update callee content_hash");
        conn.execute(
            "UPDATE payload_nodes SET qualified_name = 'src/caller.rs::probe_caller' WHERE payload_id = 1",
            [],
        )
        .expect("qualify caller node");
        conn.execute(
            "UPDATE payload_nodes SET qualified_name = 'src/callee.rs::probe_callee', span_end = ?1 WHERE payload_id = 2",
            [callee_src.len() as i64],
        )
        .expect("update callee node");
        conn.execute(
            "UPDATE edge_rows SET source_symbol = 'src/caller.rs::probe_caller', target_symbol = 'src/callee.rs::probe_callee'",
            [],
        )
        .expect("qualify edge symbols");
        conn.execute("DELETE FROM nodes_fts", [])
            .expect("clear fts");
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path) VALUES (?1, 'probe_caller', 'src/caller.rs::probe_caller', 'src/caller.rs')",
            [1i64 << 24],
        )
        .expect("insert caller fts");
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path) VALUES (?1, 'probe_callee', 'src/callee.rs::probe_callee', 'src/callee.rs')",
            [2i64 << 24],
        )
        .expect("insert callee fts");
        drop(conn);

        (repo, head_sha)
    }

    #[test]
    fn hunk_impact_batch_in_process_basis_mismatch_uses_file_fallback_and_excludes_exact_rollup() {
        let (repo, _head_sha) = in_process_hunk_impact_fixture();
        let root = repo.path().to_str().unwrap();
        let hunks = vec![CodeintelHunkRange {
            file_path: "src/callee.rs".into(),
            start_line: 1,
            end_line: 5,
        }];

        let payload = hunk_impact_batch_with_cancel(
            root,
            &hunks,
            Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"),
            None,
            None,
            false,
        );
        assert!(payload.response.available, "{:?}", payload.response.reason);
        assert!(!payload.complete);
        assert_eq!(payload.hunks.len(), 1);
        let h0 = &payload.hunks[0];
        assert_eq!(h0.basis_mode, BASIS_MODE_FILE_FALLBACK);
        assert!(
            h0.impacted_count > 0,
            "expected file-level fallback reach on src/callee.rs"
        );
        assert!(
            payload.impacted.is_empty(),
            "file_fallback symbols must stay excluded from exact batch impacted roll-up"
        );
        assert!(payload
            .scope
            .as_ref()
            .unwrap()
            .refusals
            .iter()
            .any(|r| r.contains("basis_mismatch")));
    }

    #[test]
    fn hunk_impact_batch_in_process_working_tree_tags_uncommitted_approximation() {
        let (repo, _head_sha) = in_process_hunk_impact_fixture();
        let root = repo.path().to_str().unwrap();
        let hunks = vec![CodeintelHunkRange {
            file_path: "src/callee.rs".into(),
            start_line: 1,
            end_line: 5,
        }];

        let payload = hunk_impact_batch_with_cancel(root, &hunks, None, None, None, true);
        assert!(payload.response.available, "{:?}", payload.response.reason);
        assert!(!payload.complete);
        assert_eq!(payload.hunks.len(), 1);
        let h0 = &payload.hunks[0];
        assert_eq!(h0.basis_mode, BASIS_MODE_UNCOMMITTED_APPROXIMATION);
        assert!(!h0.complete);
        assert!(h0
            .walk_incomplete
            .as_deref()
            .is_some_and(|w| w.contains("approximate")));
        assert!(payload
            .scope
            .as_ref()
            .unwrap()
            .refusals
            .iter()
            .any(|r| r.contains("working_tree_approximation")));
    }

    #[test]
    fn hunk_impact_batch_in_process_exact_basis_populates_batch_impacted() {
        let (repo, head_sha) = in_process_hunk_impact_fixture();
        let root = repo.path().to_str().unwrap();
        let hunks = vec![CodeintelHunkRange {
            file_path: "src/callee.rs".into(),
            start_line: 1,
            end_line: 5,
        }];

        let payload =
            hunk_impact_batch_with_cancel(root, &hunks, Some(&head_sha), None, None, false);
        assert!(payload.response.available, "{:?}", payload.response.reason);
        assert_eq!(payload.hunks.len(), 1);
        let h0 = &payload.hunks[0];
        assert_eq!(h0.basis_mode, BASIS_MODE_EXACT);
        assert!(
            !payload.impacted.is_empty(),
            "exact basis hunk should populate batch impacted roll-up"
        );

        // Measure 5 repeated runs for latency median and spread reporting.
        let mut samples_us: Vec<u128> = Vec::with_capacity(5);
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let run =
                hunk_impact_batch_with_cancel(root, &hunks, Some(&head_sha), None, None, false);
            let elapsed = start.elapsed().as_micros();
            assert!(run.response.available);
            assert_eq!(run.hunks[0].basis_mode, BASIS_MODE_EXACT);
            assert!(!run.impacted.is_empty());
            samples_us.push(elapsed);
        }
        samples_us.sort_unstable();
        let median_us = samples_us[samples_us.len() / 2];
        let spread_us = samples_us[samples_us.len() - 1] - samples_us[0];
        println!(
            "hunk_impact_batch_with_cancel 5-run latency (us): samples={samples_us:?} median={median_us}us spread={spread_us}us"
        );
    }
}
