//! `waylode collisions [--repo <path>] [--base <ref>] [--json] [--fail-on <none|file|symbol|claim|merge>]`
//! implementation.
//!
//! Combines local-first collision engines without network calls or desktop daemon dependency:
//! - `insights::collision_risk` (overlapping dirty files across worktrees, shared worktrees, claims)
//! - `insights::classify_overlapping_path` (`EntityCollisionVerdict`: shared symbols, contended lines, stale index)
//! - `engine::agent_bus::scan_parallel_agent_radar` (claim conflicts, CSR semantic conflicts, ODB merge-tree conflicts)
//!
//! Exit codes:
//! - `0`: clean (or `--fail-on none`)
//! - `1`: active collision meets or exceeds `--fail-on` threshold
//! - `2`: invalid CLI usage (handled by argument parser)
//! - `3`: incomplete scan (`EXIT_INCOMPLETE`) when `--fail-on` is active and worktrees/indexes/radar failed or truncated

use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use waylode_lib::engine::agent_bus::{scan_parallel_agent_radar, ParallelAgentRadarReport};
use waylode_lib::engine::git_cli::git_text;
use waylode_lib::insights::{
    classify_overlapping_path, collision_risk, CollisionRisk, EntityCollisionKind,
    EntityCollisionVerdict,
};

/// Exit code for incomplete scans when `--fail-on` is active (matches `waylode-worktree` and `waylode-mcp`).
pub const EXIT_INCOMPLETE: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionFailOn {
    None,
    File,
    Symbol,
    Claim,
    Merge,
}

impl CollisionFailOn {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "file" => Ok(Self::File),
            "symbol" => Ok(Self::Symbol),
            "claim" => Ok(Self::Claim),
            "merge" => Ok(Self::Merge),
            other => Err(format!(
                "invalid `--fail-on` value `{other}` (expected none, file, symbol, claim, or merge)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::File => "file",
            Self::Symbol => "symbol",
            Self::Claim => "claim",
            Self::Merge => "merge",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CollisionsSummary {
    pub file_collisions: usize,
    pub symbol_collisions: usize,
    pub claim_collisions: usize,
    pub merge_collisions: usize,
    pub incomplete: bool,
    pub incomplete_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollisionsReport {
    pub ok: bool,
    pub exit_code: i32,
    pub fail_on: CollisionFailOn,
    pub repo_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    pub summary: CollisionsSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collision_risk: Option<CollisionRisk>,
    pub entity_verdicts: Vec<EntityCollisionVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub radar: Option<ParallelAgentRadarReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn absolutize(raw: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?
            .join(p)
    };
    abs.canonicalize()
        .map_err(|e| format!("cannot access {}: {e}", abs.display()))
}

fn resolve_repo(repo_arg: Option<&str>) -> Result<PathBuf, String> {
    match repo_arg {
        Some(raw) => {
            let abs = absolutize(raw)?;
            let s = abs.to_string_lossy().into_owned();
            waylode_lib::engine::validate_repo_git_safe(&s).map_err(|e| e.into_message())
        }
        None => {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("failed to read current directory: {e}"))?;
            let found = waylode_lib::engine::find_git_root(&cwd)
                .ok_or_else(|| "not inside a git repository (pass --repo <path>)".to_string())?;
            let s = found.to_string_lossy().into_owned();
            waylode_lib::engine::validate_repo_git_safe(&s).map_err(|e| e.into_message())
        }
    }
}

/// Evaluates collision counts, completeness, and deterministic exit code from the
/// collected engine outputs. Pure function for direct unit testing.
pub fn evaluate_collisions(
    fail_on: CollisionFailOn,
    risk: &CollisionRisk,
    verdicts: &[EntityCollisionVerdict],
    radar: Option<&ParallelAgentRadarReport>,
    radar_err: Option<&str>,
    base_err: Option<&str>,
) -> (CollisionsSummary, i32) {
    let mut incomplete_reasons = Vec::new();

    if let Some(err) = base_err {
        incomplete_reasons.push(format!("base ref resolution failed: {err}"));
    }
    if !risk.ok {
        let msg = if risk.error.is_empty() {
            "worktree collision scan failed".to_string()
        } else {
            format!("worktree collision scan failed: {}", risk.error)
        };
        incomplete_reasons.push(msg);
    }
    if risk.failed_worktrees > 0 {
        incomplete_reasons.push(format!(
            "{} worktree(s) failed to scan",
            risk.failed_worktrees
        ));
    }
    if risk.unscanned_worktrees > 0 {
        incomplete_reasons.push(format!(
            "{} worktree(s) were not scanned",
            risk.unscanned_worktrees
        ));
    }
    if risk.truncated || !risk.truncated_worktrees.is_empty() {
        incomplete_reasons.push("worktree dirty-file scan was truncated".to_string());
    }
    if !risk.sessions_ok {
        let msg = if risk.sessions_error.is_empty() {
            "live session observation incomplete".to_string()
        } else {
            format!(
                "live session observation incomplete: {}",
                risk.sessions_error
            )
        };
        incomplete_reasons.push(msg);
    }
    if !risk.claims_error.is_empty() {
        incomplete_reasons.push(format!(
            "file claims read incomplete: {}",
            risk.claims_error
        ));
    }

    for v in verdicts {
        if v.index_stale() {
            incomplete_reasons.push(format!(
                "DevMap index stale for overlapping path `{}`",
                v.path
            ));
        }
    }

    let mut claim_collisions = 0usize;
    let mut radar_semantic_collisions = 0usize;
    let mut merge_collisions = 0usize;

    match radar {
        Some(r) => {
            claim_collisions = r.claim_conflicts.len();
            radar_semantic_collisions = r.semantic_conflicts.len();
            for odb in &r.odb_merge_conflicts {
                if odb.state == "conflict" {
                    merge_collisions += 1;
                } else if odb.state == "unknown" {
                    incomplete_reasons.push(format!(
                        "ODB merge check unknown between {} and {}",
                        odb.worktree_a, odb.worktree_b
                    ));
                }
            }
            if r.worktrees_unscanned > 0 {
                incomplete_reasons.push(format!(
                    "radar left {} worktree(s) unscanned",
                    r.worktrees_unscanned
                ));
            }
            if r.truncated {
                incomplete_reasons.push("parallel agent radar report was truncated".to_string());
            }
            for e in &r.scan_errors {
                incomplete_reasons.push(format!("radar scan error ({}): {}", e.worktree, e.error));
            }
        }
        None => {
            let msg = radar_err.unwrap_or("parallel agent radar unavailable");
            incomplete_reasons.push(format!("radar scan failed: {msg}"));
        }
    }

    let entity_symbol_collisions = verdicts
        .iter()
        .filter(|v| {
            matches!(
                v.kind,
                EntityCollisionKind::SharedSymbol | EntityCollisionKind::ContendedLine
            )
        })
        .count();

    let symbol_collisions = entity_symbol_collisions + radar_semantic_collisions;
    let file_collisions = (risk.overlapping_files as usize) + (risk.shared_worktree_files as usize);
    let incomplete = !incomplete_reasons.is_empty();

    let threshold_met = match fail_on {
        CollisionFailOn::None => false,
        CollisionFailOn::File => {
            file_collisions > 0
                || symbol_collisions > 0
                || claim_collisions > 0
                || merge_collisions > 0
        }
        CollisionFailOn::Symbol => symbol_collisions > 0 || merge_collisions > 0,
        CollisionFailOn::Claim => claim_collisions > 0,
        CollisionFailOn::Merge => merge_collisions > 0,
    };

    let exit_code = if fail_on == CollisionFailOn::None {
        0
    } else if threshold_met {
        1
    } else if incomplete {
        EXIT_INCOMPLETE
    } else {
        0
    };

    let summary = CollisionsSummary {
        file_collisions,
        symbol_collisions,
        claim_collisions,
        merge_collisions,
        incomplete,
        incomplete_reasons,
    };
    (summary, exit_code)
}

pub fn build_collisions_report(
    repo_arg: Option<&str>,
    base_arg: Option<&str>,
    fail_on: CollisionFailOn,
) -> CollisionsReport {
    let canon_repo = match resolve_repo(repo_arg) {
        Ok(p) => p,
        Err(err) => {
            let exit_code = if fail_on == CollisionFailOn::None {
                0
            } else {
                EXIT_INCOMPLETE
            };
            return CollisionsReport {
                ok: false,
                exit_code,
                fail_on,
                repo_path: repo_arg.unwrap_or("").to_string(),
                base_ref: base_arg.map(str::to_string),
                base_sha: None,
                summary: CollisionsSummary {
                    file_collisions: 0,
                    symbol_collisions: 0,
                    claim_collisions: 0,
                    merge_collisions: 0,
                    incomplete: true,
                    incomplete_reasons: vec![err.clone()],
                },
                collision_risk: None,
                entity_verdicts: Vec::new(),
                radar: None,
                error: Some(err),
            };
        }
    };

    let repo_str = canon_repo.to_string_lossy().into_owned();

    let (base_sha, base_err) = match base_arg {
        Some(b) => match git_text(&canon_repo, &["rev-parse", "--verify", b]) {
            Ok(sha) => (Some(sha.trim().to_string()), None),
            Err(e) => (None, Some(e.into_message())),
        },
        None => (None, None),
    };

    let risk = collision_risk(&repo_str);
    let entity_verdicts: Vec<EntityCollisionVerdict> =
        risk.items.iter().map(classify_overlapping_path).collect();

    let (radar_opt, radar_err) = match scan_parallel_agent_radar(&repo_str) {
        Ok(r) => (Some(r), None),
        Err(e) => (None, Some(e.into_message())),
    };

    let (summary, exit_code) = evaluate_collisions(
        fail_on,
        &risk,
        &entity_verdicts,
        radar_opt.as_ref(),
        radar_err.as_deref(),
        base_err.as_deref(),
    );

    let ok = exit_code == 0;
    let error = if exit_code == 1 {
        Some(format!(
            "collision threshold `{}` met (files={}, symbols={}, claims={}, merges={})",
            fail_on.as_str(),
            summary.file_collisions,
            summary.symbol_collisions,
            summary.claim_collisions,
            summary.merge_collisions
        ))
    } else if exit_code == EXIT_INCOMPLETE {
        Some(format!(
            "collision scan incomplete: {}",
            summary.incomplete_reasons.join("; ")
        ))
    } else {
        None
    };

    CollisionsReport {
        ok,
        exit_code,
        fail_on,
        repo_path: repo_str,
        base_ref: base_arg.map(str::to_string),
        base_sha,
        summary,
        collision_risk: Some(risk),
        entity_verdicts,
        radar: radar_opt,
        error,
    }
}

pub fn run(
    repo_arg: Option<&str>,
    base_arg: Option<&str>,
    json: bool,
    fail_on: CollisionFailOn,
) -> i32 {
    let report = build_collisions_report(repo_arg, base_arg, fail_on);
    if json {
        let rendered = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{rendered}");
    } else {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "waylode collisions ({}, fail-on={}): files={} symbols={} claims={} merges={} incomplete={}",
            report.repo_path,
            report.fail_on.as_str(),
            report.summary.file_collisions,
            report.summary.symbol_collisions,
            report.summary.claim_collisions,
            report.summary.merge_collisions,
            report.summary.incomplete,
        );
        for v in &report.entity_verdicts {
            if matches!(
                v.kind,
                EntityCollisionKind::SharedSymbol | EntityCollisionKind::ContendedLine
            ) {
                let syms = if v.shared_symbols.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", v.shared_symbols.join(", "))
                };
                let _ = writeln!(
                    out,
                    "  collision: {} ({:?}){} — {}",
                    v.path, v.kind, syms, v.reason
                );
            }
        }
        if let Some(radar) = &report.radar {
            for c in &radar.claim_conflicts {
                let _ = writeln!(
                    out,
                    "  claim conflict: {} ({}) vs {} ({}) — files=[{}] symbols=[{}]",
                    c.agent_a,
                    c.branch_a,
                    c.agent_b,
                    c.branch_b,
                    c.overlapping_files.join(", "),
                    c.overlapping_symbols.join(", ")
                );
            }
            for s in &radar.semantic_conflicts {
                let _ = writeln!(
                    out,
                    "  semantic conflict ({}): {} ({:?}) vs {} ({:?}) — {} direct, {} caller/callee",
                    s.relation,
                    s.worktree_a,
                    s.branch_a,
                    s.worktree_b,
                    s.branch_b,
                    s.direct_dirty_node_overlap,
                    s.caller_callee_linked_nodes
                );
            }
            for m in &radar.odb_merge_conflicts {
                if m.state == "conflict" {
                    let _ = writeln!(
                        out,
                        "  merge conflict: {} ({:?}) vs {} ({:?}) — {}",
                        m.worktree_a,
                        m.branch_a,
                        m.worktree_b,
                        m.branch_b,
                        m.paths.join(", ")
                    );
                }
            }
        }
        if report.summary.incomplete {
            for reason in &report.summary.incomplete_reasons {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "waylode collisions: incomplete: {reason}"
                );
            }
        }
        if let Some(err) = &report.error {
            let _ = writeln!(std::io::stderr().lock(), "waylode collisions: {err}");
        }
    }
    report.exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_lib::engine::agent_bus::{
        ClaimConflict, OdbPairConflict, RadarScanError, SemanticLaneConflict,
    };

    fn clean_risk() -> CollisionRisk {
        CollisionRisk {
            ok: true,
            error: String::new(),
            overlapping_files: 0,
            worktrees_involved: 0,
            scanned_worktrees: 1,
            unscanned_worktrees: 0,
            failed_worktrees: 0,
            missing_worktrees: Vec::new(),
            truncated: false,
            items: Vec::new(),
            shared_worktree_files: 0,
            shared_worktrees: Vec::new(),
            sessions_ok: true,
            sessions_error: String::new(),
            file_claims: Vec::new(),
            claims_error: String::new(),
            claims_total: 0,
            claims_truncated: false,
            truncated_worktrees: Vec::new(),
        }
    }

    fn clean_radar() -> ParallelAgentRadarReport {
        ParallelAgentRadarReport {
            worktrees_scanned: 1,
            worktrees_unscanned: 0,
            lanes_registered: 0,
            csr_graph_available: true,
            csr_generation: Some(1),
            claim_conflicts: Vec::new(),
            semantic_conflicts: Vec::new(),
            odb_merge_conflicts: Vec::new(),
            truncated: false,
            scan_errors: Vec::new(),
        }
    }

    #[test]
    fn fail_on_parser_accepts_all_levels_and_rejects_unknown() {
        assert_eq!(CollisionFailOn::parse("none"), Ok(CollisionFailOn::None));
        assert_eq!(CollisionFailOn::parse("file"), Ok(CollisionFailOn::File));
        assert_eq!(
            CollisionFailOn::parse("symbol"),
            Ok(CollisionFailOn::Symbol)
        );
        assert_eq!(CollisionFailOn::parse("claim"), Ok(CollisionFailOn::Claim));
        assert_eq!(CollisionFailOn::parse("merge"), Ok(CollisionFailOn::Merge));
        assert!(CollisionFailOn::parse("bogus").is_err());
    }

    #[test]
    fn clean_scan_exits_zero_for_all_thresholds() {
        let risk = clean_risk();
        let radar = clean_radar();
        for mode in [
            CollisionFailOn::None,
            CollisionFailOn::File,
            CollisionFailOn::Symbol,
            CollisionFailOn::Claim,
            CollisionFailOn::Merge,
        ] {
            let (summary, code) = evaluate_collisions(mode, &risk, &[], Some(&radar), None, None);
            assert_eq!(code, 0, "mode={mode:?}");
            assert!(!summary.incomplete);
        }
    }

    #[test]
    fn symbol_collision_exits_one_for_symbol_and_file_but_zero_for_none_claim_merge() {
        let mut risk = clean_risk();
        risk.overlapping_files = 1;
        let radar = clean_radar();
        let verdicts = vec![EntityCollisionVerdict {
            path: "src/lib.rs".into(),
            kind: EntityCollisionKind::SharedSymbol,
            reason: "shared symbol".into(),
            shared_symbols: vec!["foo".into()],
            contended_lines: Vec::new(),
            stale: false,
        }];

        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::None,
                &risk,
                &verdicts,
                Some(&radar),
                None,
                None
            )
            .1,
            0
        );
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::File,
                &risk,
                &verdicts,
                Some(&radar),
                None,
                None
            )
            .1,
            1
        );
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Symbol,
                &risk,
                &verdicts,
                Some(&radar),
                None,
                None
            )
            .1,
            1
        );
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Claim,
                &risk,
                &verdicts,
                Some(&radar),
                None,
                None
            )
            .1,
            0
        );
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Merge,
                &risk,
                &verdicts,
                Some(&radar),
                None,
                None
            )
            .1,
            0
        );
    }

    #[test]
    fn disjoint_symbols_fails_on_file_only_not_symbol() {
        let mut risk = clean_risk();
        risk.overlapping_files = 1;
        let radar = clean_radar();
        let verdicts = vec![EntityCollisionVerdict {
            path: "src/lib.rs".into(),
            kind: EntityCollisionKind::DisjointSymbols,
            reason: "disjoint".into(),
            shared_symbols: Vec::new(),
            contended_lines: Vec::new(),
            stale: false,
        }];

        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::File,
                &risk,
                &verdicts,
                Some(&radar),
                None,
                None
            )
            .1,
            1
        );
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Symbol,
                &risk,
                &verdicts,
                Some(&radar),
                None,
                None
            )
            .1,
            0
        );
    }

    #[test]
    fn stale_index_or_radar_error_fails_closed_with_exit_incomplete() {
        let mut risk = clean_risk();
        risk.overlapping_files = 1;
        let radar = clean_radar();
        let stale_verdict = vec![EntityCollisionVerdict {
            path: "src/lib.rs".into(),
            kind: EntityCollisionKind::FileLevel,
            reason: "index stale".into(),
            shared_symbols: Vec::new(),
            contended_lines: Vec::new(),
            stale: true,
        }];
        let (summary, code) = evaluate_collisions(
            CollisionFailOn::Symbol,
            &risk,
            &stale_verdict,
            Some(&radar),
            None,
            None,
        );
        assert_eq!(code, EXIT_INCOMPLETE);
        assert!(summary.incomplete);

        // Radar scan error with --fail-on symbol -> EXIT_INCOMPLETE (3).
        let clean = clean_risk();
        let mut err_radar = clean_radar();
        err_radar.scan_errors.push(RadarScanError {
            worktree: "/tmp/wt".into(),
            error: "git failed".into(),
        });
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Symbol,
                &clean,
                &[],
                Some(&err_radar),
                None,
                None
            )
            .1,
            EXIT_INCOMPLETE
        );
        // --fail-on none still exits 0.
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::None,
                &clean,
                &[],
                Some(&err_radar),
                None,
                None
            )
            .1,
            0
        );
    }

    #[test]
    fn claim_and_merge_and_semantic_radar_conflicts_map_to_exit_one() {
        let risk = clean_risk();
        let mut radar = clean_radar();
        radar.claim_conflicts.push(ClaimConflict {
            agent_a: "a".into(),
            branch_a: "feat/a".into(),
            agent_b: "b".into(),
            branch_b: "feat/b".into(),
            overlapping_files: vec!["src/a.rs".into()],
            overlapping_symbols: Vec::new(),
        });
        assert_eq!(
            evaluate_collisions(CollisionFailOn::Claim, &risk, &[], Some(&radar), None, None).1,
            1
        );
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Symbol,
                &risk,
                &[],
                Some(&radar),
                None,
                None
            )
            .1,
            0
        );

        let mut radar_sem = clean_radar();
        radar_sem.semantic_conflicts.push(SemanticLaneConflict {
            worktree_a: "/a".into(),
            branch_a: Some("feat/a".into()),
            worktree_b: "/b".into(),
            branch_b: Some("feat/b".into()),
            relation: "same_csr_node".into(),
            direct_dirty_node_overlap: 1,
            caller_callee_linked_nodes: 0,
        });
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Symbol,
                &risk,
                &[],
                Some(&radar_sem),
                None,
                None
            )
            .1,
            1
        );

        let mut radar_merge = clean_radar();
        radar_merge.odb_merge_conflicts.push(OdbPairConflict {
            worktree_a: "/a".into(),
            branch_a: Some("feat/a".into()),
            worktree_b: "/b".into(),
            branch_b: Some("feat/b".into()),
            state: "conflict".into(),
            paths: vec!["src/a.rs".into()],
            paths_total: 1,
            reason: None,
        });
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Merge,
                &risk,
                &[],
                Some(&radar_merge),
                None,
                None
            )
            .1,
            1
        );
        assert_eq!(
            evaluate_collisions(
                CollisionFailOn::Symbol,
                &risk,
                &[],
                Some(&radar_merge),
                None,
                None
            )
            .1,
            1
        );
    }
}
