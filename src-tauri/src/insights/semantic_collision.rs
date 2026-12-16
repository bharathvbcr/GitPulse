//! Research prototype: cross-file semantic collision detection via DevMap
//! inbound blast-cone intersection.
//!
//! Gated at compile time behind the `research-semantic-collision` Cargo feature
//! (disabled in `default = ["gui"]`) and at runtime behind
//! `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`.
//!
//! Unlike [`super::entity_collision`] (same-file symbol overlap) and
//! [`super::merge_conflicts`] (`diff-tree --name-only` path intersection and
//! textual `git merge-tree`), this module invokes [`crate::codeintel::blast::blast_report`]
//! for two branch diffs relative to their merge base and intersects their
//! impacted symbol (`CodeintelBlastImpactedSymbol`) and file
//! (`CodeintelBlastFile`) cones at configurable depth `k` (`1..=MAX_BLAST_DEPTH`).
//!
//! Lower-bound honesty: whenever either side's DevMap index is missing, stale,
//! truncated, or has unattributed changed ranges (`complete == false` or
//! non-empty `CodeintelBlastScope::refusals`), an empty intersection is reported
//! as [`SemanticCollisionVerdict::Inconclusive`] — never silently as clean.

use crate::codeintel::blast::{
    blast_report, CodeintelBlastFile, CodeintelBlastPayload, CodeintelBlastUnattributed,
    MAX_BLAST_DEPTH,
};
use crate::engine::git_cli::git_text;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Runtime opt-in environment variable required to execute the prototype.
pub const RESEARCH_SEMANTIC_COLLISION_ENV: &str = "WAYLODE_RESEARCH_SEMANTIC_COLLISION";

/// Maximum number of per-file diff targets evaluated per side in single-checkout
/// revision-pair replay mode before truncating and marking the side incomplete.
pub const MAX_REPLAY_TARGETS_PER_SIDE: usize = 64;

/// High-level verdict of a two-branch blast-cone intersection check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticCollisionVerdict {
    /// Both sides' inbound blast cones share at least one impacted symbol or file.
    /// When `complete == false`, this is a proved lower-bound overlap.
    Overlap,
    /// Both sides were completely analyzed with fresh indexes and zero
    /// unattributed/refused ranges, and their blast cones are disjoint.
    Disjoint,
    /// Analysis could not prove disjointness: missing/stale DevMap index,
    /// unattributed changed lines, walk cap, or invalid parameters.
    Inconclusive,
    /// Runtime opt-in env var `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` is not set.
    Disabled,
}

/// One downstream (or cross-seed) symbol present in both sides' blast cones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedImpactedSymbol {
    pub qualified_name: String,
    pub file_path: String,
    /// Shortest hop distance from the left branch's changed seeds (`0` = seed).
    pub left_distance: u32,
    /// Shortest hop distance from the right branch's changed seeds (`0` = seed).
    pub right_distance: u32,
}

/// One file present in both sides' blast cones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedImpactedFile {
    pub path: String,
    pub left_nearest_distance: u32,
    pub right_nearest_distance: u32,
    pub left_changed: bool,
    pub right_changed: bool,
}

/// Per-side blast-cone summary preserving honesty signals (`complete`,
/// `unattributed`, and `refusals`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideBlastSummary {
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_head: Option<String>,
    pub available: bool,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub seed_count: usize,
    pub impacted_symbol_count: usize,
    pub impacted_file_count: usize,
    pub unattributed: Vec<CodeintelBlastUnattributed>,
    pub refusals: Vec<String>,
}

/// Result of intersecting two branch diffs' DevMap inbound blast cones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticCollisionReport {
    pub verdict: SemanticCollisionVerdict,
    pub depth: u32,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub shared_symbols: Vec<SharedImpactedSymbol>,
    pub shared_files: Vec<SharedImpactedFile>,
    pub left: SideBlastSummary,
    pub right: SideBlastSummary,
}

/// Returns `true` only when `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` is set.
pub fn is_enabled() -> bool {
    std::env::var(RESEARCH_SEMANTIC_COLLISION_ENV)
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

fn empty_side(change: impl Into<String>, reason: impl Into<String>) -> SideBlastSummary {
    SideBlastSummary {
        change: change.into(),
        indexed_head: None,
        available: false,
        complete: false,
        reason: Some(reason.into()),
        seed_count: 0,
        impacted_symbol_count: 0,
        impacted_file_count: 0,
        unattributed: Vec::new(),
        refusals: Vec::new(),
    }
}

impl SemanticCollisionReport {
    /// Constructs a refusal report when the runtime opt-in env flag is unset.
    pub fn disabled(depth: u32) -> Self {
        let msg = format!(
            "semantic collision research prototype is disabled; set {RESEARCH_SEMANTIC_COLLISION_ENV}=1 to opt in"
        );
        Self {
            verdict: SemanticCollisionVerdict::Disabled,
            depth,
            complete: false,
            reason: Some(msg.clone()),
            shared_symbols: Vec::new(),
            shared_files: Vec::new(),
            left: empty_side("", msg.clone()),
            right: empty_side("", msg),
        }
    }

    /// Constructs an inconclusive report before running blast walks (e.g. bad depth).
    pub fn inconclusive(depth: u32, reason: impl Into<String>) -> Self {
        let msg = reason.into();
        Self {
            verdict: SemanticCollisionVerdict::Inconclusive,
            depth,
            complete: false,
            reason: Some(msg.clone()),
            shared_symbols: Vec::new(),
            shared_files: Vec::new(),
            left: empty_side("", msg.clone()),
            right: empty_side("", msg),
        }
    }
}

fn validate_depth(depth: u32) -> Result<(), String> {
    if depth == 0 || depth > MAX_BLAST_DEPTH {
        return Err(format!(
            "`depth` must be between 1 and {MAX_BLAST_DEPTH}; got {depth}"
        ));
    }
    Ok(())
}

fn summarize_side(payload: &CodeintelBlastPayload) -> SideBlastSummary {
    let mut refusals = payload
        .scope
        .as_ref()
        .map(|s| s.refusals.clone())
        .unwrap_or_default();
    if let Some(w) = &payload.response.walk_incomplete {
        if !w.is_empty() && !refusals.iter().any(|r| r == w) {
            refusals.push(w.clone());
        }
    }
    if !payload.response.available {
        if let Some(reason) = &payload.response.reason {
            if !reason.is_empty() && !refusals.iter().any(|r| r == reason) {
                refusals.push(reason.clone());
            }
        }
    }
    let complete = payload.response.available
        && payload.complete
        && payload.unattributed.is_empty()
        && refusals.is_empty();
    SideBlastSummary {
        change: payload.change.clone(),
        indexed_head: payload.scope.as_ref().map(|s| s.indexed_head.clone()),
        available: payload.response.available,
        complete,
        reason: payload.response.reason.clone(),
        seed_count: payload.seeds.len(),
        impacted_symbol_count: payload.impacted.len(),
        impacted_file_count: payload.files.len(),
        unattributed: payload.unattributed.clone(),
        refusals,
    }
}

/// Builds a map `(qualified_name, file_path) -> min_distance` for all impacted
/// symbols within `depth` (and seeds at distance `0` for cross-seed matching).
fn symbol_distance_map(
    payload: &CodeintelBlastPayload,
    depth: u32,
) -> BTreeMap<(String, String), u32> {
    let mut map: BTreeMap<(String, String), u32> = BTreeMap::new();
    for seed in &payload.seeds {
        let key = (seed.qualified_name.clone(), seed.file_path.clone());
        map.insert(key, 0);
    }
    for sym in &payload.impacted {
        if sym.distance <= depth {
            let key = (sym.qualified_name.clone(), sym.file_path.clone());
            map.entry(key)
                .and_modify(|d| *d = (*d).min(sym.distance))
                .or_insert(sym.distance);
        }
    }
    map
}

fn file_map(payload: &CodeintelBlastPayload, depth: u32) -> BTreeMap<String, &CodeintelBlastFile> {
    let mut map: BTreeMap<String, &CodeintelBlastFile> = BTreeMap::new();
    for file in &payload.files {
        if file.nearest_distance <= depth {
            map.entry(file.path.clone())
                .and_modify(|existing| {
                    if file.nearest_distance < existing.nearest_distance {
                        *existing = file;
                    }
                })
                .or_insert(file);
        }
    }
    map
}

/// Pure intersection of two [`CodeintelBlastPayload`]s at hop bound `depth`.
///
/// Intersects both `CodeintelBlastImpactedSymbol` (including cross-seed hits
/// where one side's seed is in the other side's inbound blast cone) and
/// `CodeintelBlastFile`. Preserves all `unattributed` ranges, `refusals`, and
/// `complete` flags; an empty intersection when either side is unavailable or
/// incomplete returns [`SemanticCollisionVerdict::Inconclusive`].
pub fn intersect_blast_payloads(
    left: &CodeintelBlastPayload,
    right: &CodeintelBlastPayload,
    depth: u32,
) -> SemanticCollisionReport {
    if let Err(err) = validate_depth(depth) {
        return SemanticCollisionReport::inconclusive(depth, err);
    }

    let left_summary = summarize_side(left);
    let right_summary = summarize_side(right);

    if !left_summary.available || !right_summary.available {
        let mut reasons = Vec::new();
        if !left_summary.available {
            reasons.push(format!(
                "left unavailable: {}",
                left_summary
                    .reason
                    .as_deref()
                    .unwrap_or("unknown blast failure")
            ));
        }
        if !right_summary.available {
            reasons.push(format!(
                "right unavailable: {}",
                right_summary
                    .reason
                    .as_deref()
                    .unwrap_or("unknown blast failure")
            ));
        }
        return SemanticCollisionReport {
            verdict: SemanticCollisionVerdict::Inconclusive,
            depth,
            complete: false,
            reason: Some(reasons.join("; ")),
            shared_symbols: Vec::new(),
            shared_files: Vec::new(),
            left: left_summary,
            right: right_summary,
        };
    }

    let left_syms = symbol_distance_map(left, depth);
    let right_syms = symbol_distance_map(right, depth);
    let mut shared_symbols: Vec<SharedImpactedSymbol> = Vec::new();
    for ((qname, file_path), &ld) in &left_syms {
        if let Some(&rd) = right_syms.get(&(qname.clone(), file_path.clone())) {
            shared_symbols.push(SharedImpactedSymbol {
                qualified_name: qname.clone(),
                file_path: file_path.clone(),
                left_distance: ld,
                right_distance: rd,
            });
        }
    }
    shared_symbols.sort_by(|a, b| {
        (a.left_distance + a.right_distance)
            .cmp(&(b.left_distance + b.right_distance))
            .then_with(|| a.file_path.cmp(&b.file_path))
            .then_with(|| a.qualified_name.cmp(&b.qualified_name))
    });

    let left_files = file_map(left, depth);
    let right_files = file_map(right, depth);
    let mut shared_files: Vec<SharedImpactedFile> = Vec::new();
    for (path, lf) in &left_files {
        if let Some(rf) = right_files.get(path) {
            shared_files.push(SharedImpactedFile {
                path: path.clone(),
                left_nearest_distance: lf.nearest_distance,
                right_nearest_distance: rf.nearest_distance,
                left_changed: lf.changed,
                right_changed: rf.changed,
            });
        }
    }
    shared_files.sort_by(|a, b| {
        (a.left_nearest_distance + a.right_nearest_distance)
            .cmp(&(b.left_nearest_distance + b.right_nearest_distance))
            .then_with(|| a.path.cmp(&b.path))
    });

    let complete = left_summary.complete && right_summary.complete;
    let has_overlap = !shared_symbols.is_empty() || !shared_files.is_empty();

    let (verdict, reason) = if has_overlap {
        let note = if complete {
            None
        } else {
            Some(
                "overlap detected on partial blast cones (one or both sides incomplete or had unattributed/refused ranges)"
                    .to_string(),
            )
        };
        (SemanticCollisionVerdict::Overlap, note)
    } else if complete {
        (SemanticCollisionVerdict::Disjoint, None)
    } else {
        let mut reasons = Vec::new();
        if !left_summary.complete {
            reasons.push(format!(
                "left incomplete (unattributed={}, refusals={})",
                left_summary.unattributed.len(),
                left_summary.refusals.len()
            ));
        }
        if !right_summary.complete {
            reasons.push(format!(
                "right incomplete (unattributed={}, refusals={})",
                right_summary.unattributed.len(),
                right_summary.refusals.len()
            ));
        }
        (
            SemanticCollisionVerdict::Inconclusive,
            Some(reasons.join("; ")),
        )
    };

    SemanticCollisionReport {
        verdict,
        depth,
        complete,
        reason,
        shared_symbols,
        shared_files,
        left: left_summary,
        right: right_summary,
    }
}

/// Checks whether a worktree's `HEAD` matches the DevMap generation's `indexed_head`.
/// If mismatched (stale index), marks the payload incomplete and appends an
/// explicit refusal so a stale index is never treated as clean.
fn enforce_worktree_index_freshness(repo_path: &str, payload: &mut CodeintelBlastPayload) {
    let head = match git_text(Path::new(repo_path), &["rev-parse", "HEAD"]) {
        Ok(out) => out.trim().to_string(),
        Err(err) => {
            payload.complete = false;
            let msg = format!("could not read worktree HEAD: {}", err.into_message());
            if let Some(scope) = payload.scope.as_mut() {
                scope.refusals.push(msg);
            }
            return;
        }
    };
    if let Some(scope) = payload.scope.as_mut() {
        if !scope.indexed_head.is_empty() && scope.indexed_head != head {
            payload.complete = false;
            scope.refusals.push(format!(
                "stale DevMap index: indexed_head {} does not match worktree HEAD {}",
                scope.indexed_head, head
            ));
        }
    }
}

/// Compares two active worktrees against a common `merge_base` by invoking
/// [`blast_report`] for each worktree at `depth` and intersecting their cones.
///
/// Requires `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` at runtime.
pub fn analyze_worktree_pair(
    left_repo_path: &str,
    right_repo_path: &str,
    merge_base: &str,
    depth: u32,
) -> SemanticCollisionReport {
    if !is_enabled() {
        return SemanticCollisionReport::disabled(depth);
    }
    if let Err(err) = validate_depth(depth) {
        return SemanticCollisionReport::inconclusive(depth, err);
    }
    if merge_base.trim().is_empty() {
        return SemanticCollisionReport::inconclusive(depth, "`merge_base` must not be empty");
    }

    let mut left = blast_report(left_repo_path, Some(merge_base), None, Some(depth));
    let mut right = blast_report(right_repo_path, Some(merge_base), None, Some(depth));

    enforce_worktree_index_freshness(left_repo_path, &mut left);
    enforce_worktree_index_freshness(right_repo_path, &mut right);

    intersect_blast_payloads(&left, &right, depth)
}

/// Evaluates two historical revisions (`base_rev..left_rev` vs
/// `base_rev..right_rev`) against a single repository checkout's DevMap index
/// using exact line-level diff hunks (`changes_between_with_program`).
///
/// Intended for offline merge-replay benchmarking without mutating worktrees or
/// refs. Requires `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` at runtime.
pub fn analyze_revision_pair(
    repo_path: &str,
    base_rev: &str,
    left_rev: &str,
    right_rev: &str,
    depth: u32,
) -> SemanticCollisionReport {
    if !is_enabled() {
        return SemanticCollisionReport::disabled(depth);
    }
    if let Err(err) = validate_depth(depth) {
        return SemanticCollisionReport::inconclusive(depth, err);
    }

    let left =
        crate::codeintel::blast::blast_for_revision_range(repo_path, base_rev, left_rev, depth);
    let right =
        crate::codeintel::blast::blast_for_revision_range(repo_path, base_rev, right_rev, depth);
    intersect_blast_payloads(&left, &right, depth)
}

/// Runs a batch of revision-pair blast-cone intersections against a single
/// pre-opened `StoreGraph` session using exact line-level diff hunks so offline
/// replay benchmarks can evaluate hundreds of merges without reloading SQLite
/// on every pair.
///
/// Requires `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` at runtime.
pub fn with_warm_revision_session<T, F>(repo_path: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&mut dyn FnMut(&str, &str, &str, u32) -> SemanticCollisionReport) -> T,
{
    if !is_enabled() {
        return Err(format!(
            "semantic collision research prototype is disabled; set {RESEARCH_SEMANTIC_COLLISION_ENV}=1"
        ));
    }
    crate::codeintel::blast::with_warm_blast_session(repo_path, |eval_range| {
        let mut eval_pair = |base_rev: &str,
                             left_rev: &str,
                             right_rev: &str,
                             depth: u32|
         -> SemanticCollisionReport {
            if let Err(err) = validate_depth(depth) {
                return SemanticCollisionReport::inconclusive(depth, err);
            }
            let left = eval_range(base_rev, left_rev, depth);
            let right = eval_range(base_rev, right_rev, depth);
            intersect_blast_payloads(&left, &right, depth)
        };
        f(&mut eval_pair)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codeintel::blast::{CodeintelBlastScope, CodeintelBlastSeed};
    use crate::codeintel::CodeintelResponse;

    fn make_payload(
        change: &str,
        seeds: Vec<CodeintelBlastSeed>,
        impacted: Vec<CodeintelBlastImpactedSymbol>,
        files: Vec<CodeintelBlastFile>,
        unattributed: Vec<CodeintelBlastUnattributed>,
        refusals: Vec<String>,
        complete: bool,
    ) -> CodeintelBlastPayload {
        let total = impacted.len() as u32;
        let mut response = CodeintelResponse::ok(impacted.clone(), total, total, false);
        if !refusals.is_empty() {
            response.walk_incomplete = Some(refusals.join("; "));
        }
        CodeintelBlastPayload {
            response,
            change: change.to_string(),
            complete,
            seeds: seeds.clone(),
            unattributed: unattributed.clone(),
            impacted,
            files,
            modules: Vec::new(),
            affected_tests: Vec::new(),
            owners: Vec::new(),
            scope: Some(CodeintelBlastScope {
                indexed_head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                change: change.to_string(),
                changed_files_count: 1,
                seed_count: seeds.len() as u32,
                unattributed_count: unattributed.len() as u32,
                refusals,
            }),
        }
    }

    #[test]
    fn shared_downstream_symbol_reports_overlap_with_hop_distances() {
        let left = make_payload(
            "base..left",
            vec![CodeintelBlastSeed {
                qualified_name: "src/a.rs::alpha".into(),
                file_path: "src/a.rs".into(),
                start_line: 1,
                end_line: 5,
                changed_lines: 2,
                deletion_only: false,
            }],
            vec![CodeintelBlastImpactedSymbol {
                qualified_name: "src/shared.rs::handler".into(),
                file_path: "src/shared.rs".into(),
                distance: 1,
            }],
            vec![
                CodeintelBlastFile {
                    path: "src/a.rs".into(),
                    symbols: 1,
                    nearest_distance: 0,
                    changed: true,
                },
                CodeintelBlastFile {
                    path: "src/shared.rs".into(),
                    symbols: 1,
                    nearest_distance: 1,
                    changed: false,
                },
            ],
            Vec::new(),
            Vec::new(),
            true,
        );
        let right = make_payload(
            "base..right",
            vec![CodeintelBlastSeed {
                qualified_name: "src/b.rs::beta".into(),
                file_path: "src/b.rs".into(),
                start_line: 1,
                end_line: 5,
                changed_lines: 2,
                deletion_only: false,
            }],
            vec![CodeintelBlastImpactedSymbol {
                qualified_name: "src/shared.rs::handler".into(),
                file_path: "src/shared.rs".into(),
                distance: 2,
            }],
            vec![
                CodeintelBlastFile {
                    path: "src/b.rs".into(),
                    symbols: 1,
                    nearest_distance: 0,
                    changed: true,
                },
                CodeintelBlastFile {
                    path: "src/shared.rs".into(),
                    symbols: 1,
                    nearest_distance: 2,
                    changed: false,
                },
            ],
            Vec::new(),
            Vec::new(),
            true,
        );

        let k1 = intersect_blast_payloads(&left, &right, 1);
        assert_eq!(k1.verdict, SemanticCollisionVerdict::Disjoint);
        assert!(k1.complete);
        assert!(k1.shared_symbols.is_empty());

        let k2 = intersect_blast_payloads(&left, &right, 2);
        assert_eq!(k2.verdict, SemanticCollisionVerdict::Overlap);
        assert!(k2.complete);
        assert_eq!(k2.shared_symbols.len(), 1);
        assert_eq!(
            k2.shared_symbols[0].qualified_name,
            "src/shared.rs::handler"
        );
        assert_eq!(k2.shared_symbols[0].left_distance, 1);
        assert_eq!(k2.shared_symbols[0].right_distance, 2);
        assert_eq!(k2.shared_files.len(), 1);
        assert_eq!(k2.shared_files[0].path, "src/shared.rs");
    }

    #[test]
    fn disjoint_complete_cones_report_disjoint() {
        let left = make_payload(
            "base..left",
            Vec::new(),
            vec![CodeintelBlastImpactedSymbol {
                qualified_name: "src/x.rs::fx".into(),
                file_path: "src/x.rs".into(),
                distance: 1,
            }],
            vec![CodeintelBlastFile {
                path: "src/x.rs".into(),
                symbols: 1,
                nearest_distance: 1,
                changed: false,
            }],
            Vec::new(),
            Vec::new(),
            true,
        );
        let right = make_payload(
            "base..right",
            Vec::new(),
            vec![CodeintelBlastImpactedSymbol {
                qualified_name: "src/y.rs::fy".into(),
                file_path: "src/y.rs".into(),
                distance: 1,
            }],
            vec![CodeintelBlastFile {
                path: "src/y.rs".into(),
                symbols: 1,
                nearest_distance: 1,
                changed: false,
            }],
            Vec::new(),
            Vec::new(),
            true,
        );

        let report = intersect_blast_payloads(&left, &right, 2);
        assert_eq!(report.verdict, SemanticCollisionVerdict::Disjoint);
        assert!(report.complete);
        assert!(report.shared_symbols.is_empty());
        assert!(report.shared_files.is_empty());
    }

    #[test]
    fn stale_or_unattributed_cones_never_report_clean_disjoint() {
        let clean_left = make_payload(
            "base..left",
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            true,
        );
        let stale_right = make_payload(
            "base..right",
            Vec::new(),
            Vec::new(),
            Vec::new(),
            vec![CodeintelBlastUnattributed {
                path: "src/lib.rs".into(),
                start_line: 1,
                end_line: Some(4),
                reason_kind: "outside_every_symbol".into(),
                reason: "module-level constant".into(),
                nearest_symbol: Some("src/lib.rs::init".into()),
                lines_away: Some(1),
            }],
            vec!["stale DevMap index".into()],
            false,
        );

        let report = intersect_blast_payloads(&clean_left, &stale_right, 1);
        assert_eq!(report.verdict, SemanticCollisionVerdict::Inconclusive);
        assert!(!report.complete);
        assert_eq!(report.right.unattributed.len(), 1);
        assert!(!report.right.refusals.is_empty());
    }

    #[test]
    fn depth_bounds_are_enforced() {
        let p = make_payload(
            "base..a",
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            true,
        );
        assert_eq!(
            intersect_blast_payloads(&p, &p, 0).verdict,
            SemanticCollisionVerdict::Inconclusive
        );
        assert_eq!(
            intersect_blast_payloads(&p, &p, MAX_BLAST_DEPTH + 1).verdict,
            SemanticCollisionVerdict::Inconclusive
        );
    }
}
