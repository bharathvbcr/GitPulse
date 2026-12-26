// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 007 standalone benchmark CLI harness for deterministic edit-atom
//! patch fusion.
//!
//! Double-gated: requires `--features research-patch-fusion` at compile time
//! and `WAYLODE_RESEARCH_PATCH_FUSION=1` at runtime.
//!
//! Usage:
//! ```text
//! WAYLODE_RESEARCH_PATCH_FUSION=1 cargo run --no-default-features \
//!   --features research-patch-fusion --example waylode-patch-fusion -- \
//!   --repo /app/GitPulse --repo /app/Manvi --repo /app/DevCouncil \
//!   --commits 20 --runs 5 --format both
//! ```

use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;
use waylode_lib::engine::best_of_n::{CandidateMetrics, CiVerdictSummary, DiffMetrics};
use waylode_lib::engine::research_patch_fusion::{
    fuse_candidates, materialize_fused_atoms_quarantined, parse_unified_diff, require_runtime_flag,
    run_cross_verification, CandidateEvidence, CandidatePatch, EditAtom, FusionConfig,
    FusionOutcome, TrustPolicy,
};
use waylode_lib::procguard::LockedSpawn;

#[derive(Debug)]
struct CliArgs {
    repos: Vec<PathBuf>,
    commits_per_repo: usize,
    runs: usize,
    format: String,
    trust_repo: bool,
    verify_cmd: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct TimingStats {
    runs: usize,
    median_ms: f64,
    iqr_ms: f64,
    q1_ms: f64,
    q3_ms: f64,
    min_ms: f64,
    max_ms: f64,
    samples_ms: Vec<f64>,
}

#[derive(Debug, Clone, Serialize)]
struct CommitBenchmarkRow {
    commit_oid: String,
    base_oid: String,
    atom_count: usize,
    touches_prod_and_test: bool,
    single_winner_exact_match: bool,
    fused_exact_match: bool,
    ecf_conflict_resolved_exact_match: bool,
    had_conflict_or_breakage: bool,
    cross_verify_winner: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct RepoBenchmarkReport {
    repo_name: String,
    repo_path: String,
    commits_sampled: usize,
    prod_and_test_commits: usize,
    single_winner_solved: usize,
    fused_solved: usize,
    ecf_conflict_solved: usize,
    conflict_or_breakage_count: usize,
    single_winner_rate_pct: f64,
    fused_rate_pct: f64,
    gain_pp: f64,
    conflict_or_breakage_rate_pct: f64,
    decision_latency_per_race: TimingStats,
    materialization_latency_per_race: TimingStats,
    rows: Vec<CommitBenchmarkRow>,
}

#[derive(Debug, Clone, Serialize)]
struct FullBenchmarkReport {
    runs: usize,
    noise_floor: TimingStats,
    repos: Vec<RepoBenchmarkReport>,
    aggregate_commits: usize,
    aggregate_single_winner_rate_pct: f64,
    aggregate_fused_rate_pct: f64,
    aggregate_gain_pp: f64,
    aggregate_conflict_rate_pct: f64,
    aggregate_decision_median_ms: f64,
    aggregate_materialization_median_ms: f64,
}

fn main() -> ExitCode {
    if let Err(err) = require_runtime_flag() {
        eprintln!("error: {err}");
        return ExitCode::from(2);
    }

    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    let noise_floor = measure_noise_floor(args.runs);
    let mut repo_reports = Vec::new();

    for repo in &args.repos {
        match benchmark_repo(
            repo,
            args.commits_per_repo,
            args.runs,
            args.trust_repo,
            args.verify_cmd.as_deref(),
        ) {
            Ok(report) => repo_reports.push(report),
            Err(err) => {
                eprintln!("error benchmarking {}: {err}", repo.display());
                return ExitCode::from(1);
            }
        }
    }

    let aggregate_commits: usize = repo_reports.iter().map(|r| r.commits_sampled).sum();
    let total_single: usize = repo_reports.iter().map(|r| r.single_winner_solved).sum();
    let total_fused: usize = repo_reports.iter().map(|r| r.fused_solved).sum();
    let total_conflict: usize = repo_reports
        .iter()
        .map(|r| r.conflict_or_breakage_count)
        .sum();

    let pct = |num: usize, den: usize| -> f64 {
        if den == 0 {
            0.0
        } else {
            (num as f64 / den as f64) * 100.0
        }
    };

    let aggregate_single_winner_rate_pct = pct(total_single, aggregate_commits);
    let aggregate_fused_rate_pct = pct(total_fused, aggregate_commits);
    let aggregate_gain_pp = aggregate_fused_rate_pct - aggregate_single_winner_rate_pct;
    let aggregate_conflict_rate_pct = pct(total_conflict, aggregate_commits);

    let mut decision_medians: Vec<f64> = repo_reports
        .iter()
        .map(|r| r.decision_latency_per_race.median_ms)
        .collect();
    let mut mat_medians: Vec<f64> = repo_reports
        .iter()
        .map(|r| r.materialization_latency_per_race.median_ms)
        .collect();
    let aggregate_decision_median_ms = median(&mut decision_medians);
    let aggregate_materialization_median_ms = median(&mut mat_medians);

    let full = FullBenchmarkReport {
        runs: args.runs,
        noise_floor,
        repos: repo_reports,
        aggregate_commits,
        aggregate_single_winner_rate_pct,
        aggregate_fused_rate_pct,
        aggregate_gain_pp,
        aggregate_conflict_rate_pct,
        aggregate_decision_median_ms,
        aggregate_materialization_median_ms,
    };

    if args.format == "markdown" || args.format == "both" {
        print_markdown(&full);
    }
    if args.format == "json" || args.format == "both" {
        match serde_json::to_string_pretty(&full) {
            Ok(json) => println!("\n```json\n{json}\n```"),
            Err(err) => {
                eprintln!("failed to serialize JSON report: {err}");
                return ExitCode::from(1);
            }
        }
    }

    ExitCode::SUCCESS
}

fn parse_args() -> Result<CliArgs, String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut repos = Vec::new();
    let mut commits_per_repo = 20usize;
    let mut runs = 5usize;
    let mut format = "both".to_string();
    let mut trust_repo = false;
    let mut verify_cmd = None;

    let mut i = 0usize;
    while i < raw.len() {
        match raw[i].as_str() {
            "--repo" => {
                i += 1;
                let path = raw.get(i).ok_or("--repo requires a path")?;
                repos.push(PathBuf::from(path));
            }
            "--commits" => {
                i += 1;
                let v = raw.get(i).ok_or("--commits requires a number")?;
                commits_per_repo = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --commits value: {v}"))?;
            }
            "--runs" => {
                i += 1;
                let v = raw.get(i).ok_or("--runs requires a number")?;
                runs = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --runs value: {v}"))?;
                if runs < 3 {
                    return Err("--runs must be >= 3 for median/IQR reporting".to_string());
                }
            }
            "--format" => {
                i += 1;
                let v = raw.get(i).ok_or("--format requires markdown|json|both")?;
                if !matches!(v.as_str(), "markdown" | "json" | "both") {
                    return Err(format!("invalid --format value: {v}"));
                }
                format = v.clone();
            }
            "--trust-repo" => {
                trust_repo = true;
            }
            "--verify-cmd" => {
                i += 1;
                let v = raw.get(i).ok_or("--verify-cmd requires a command string")?;
                verify_cmd = Some(v.clone());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    if repos.is_empty() {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        repos.push(cwd);
    }

    Ok(CliArgs {
        repos,
        commits_per_repo,
        runs,
        format,
        trust_repo,
        verify_cmd,
    })
}

struct SampledRace {
    commit_oid: String,
    base_oid: String,
    target_tree: String,
    atom_count: usize,
    touches_prod_and_test: bool,
    candidates_complementary: Vec<CandidatePatch>,
    candidates_with_conflict: Vec<CandidatePatch>,
    evidence_with_conflict: BTreeMap<String, CandidateEvidence>,
}

fn benchmark_repo(
    repo: &Path,
    target_commits: usize,
    runs: usize,
    trust_repo: bool,
    verify_cmd: Option<&str>,
) -> Result<RepoBenchmarkReport, String> {
    let canonical = repo
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize {}: {e}", repo.display()))?;
    let repo_name = canonical
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string());

    let races = sample_multi_hunk_races(&canonical, target_commits)?;
    if races.is_empty() {
        return Err(format!(
            "no eligible multi-hunk text commits found in {}",
            canonical.display()
        ));
    }

    let cfg = FusionConfig::default();
    let empty_evidence = BTreeMap::new();

    // Measure decision latency and quarantined materialization latency across `runs >= 3`.
    let mut decision_per_race_ms = Vec::with_capacity(runs);
    let mut mat_per_race_ms = Vec::with_capacity(runs);

    for _ in 0..runs {
        let t0 = Instant::now();
        let mut decisions = Vec::with_capacity(races.len());
        for race in &races {
            let d = fuse_candidates(&race.candidates_complementary, &empty_evidence, &cfg)
                .map_err(|e| e.to_string())?;
            decisions.push(d);
        }
        let decision_elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        decision_per_race_ms.push(decision_elapsed_ms / races.len() as f64);

        let t1 = Instant::now();
        for (race, dec) in races.iter().zip(decisions.iter()) {
            let _mat = materialize_fused_atoms_quarantined(
                &canonical,
                &race.base_oid,
                &dec.selected_by_path,
            )
            .map_err(|e| e.to_string())?;
        }
        let mat_elapsed_ms = t1.elapsed().as_secs_f64() * 1000.0;
        mat_per_race_ms.push(mat_elapsed_ms / races.len() as f64);
    }

    // Evaluate correctness & conflict pruning on each race once (deterministic).
    let mut rows = Vec::with_capacity(races.len());
    let mut prod_and_test_commits = 0usize;
    let mut single_winner_solved = 0usize;
    let mut fused_solved = 0usize;
    let mut ecf_conflict_solved = 0usize;
    let mut conflict_or_breakage_count = 0usize;

    for race in &races {
        if race.touches_prod_and_test {
            prod_and_test_commits += 1;
        }

        // Complementary fusion.
        let decision = fuse_candidates(&race.candidates_complementary, &empty_evidence, &cfg)
            .map_err(|e| e.to_string())?;

        // Single-winner baseline (`score_candidate` winner materialized alone).
        let winner_cand = race
            .candidates_complementary
            .iter()
            .find(|c| c.candidate_id == decision.plan.baseline_winner_id)
            .unwrap_or(&race.candidates_complementary[0]);
        let mut winner_by_path: BTreeMap<String, Vec<EditAtom>> = BTreeMap::new();
        for atom in &winner_cand.atoms {
            winner_by_path
                .entry(atom.path.clone())
                .or_default()
                .push(atom.clone());
        }
        let winner_mat =
            materialize_fused_atoms_quarantined(&canonical, &race.base_oid, &winner_by_path)
                .map_err(|e| e.to_string())?;
        let single_exact = winner_mat.tree_oid == race.target_tree;

        // Fused tree exact match.
        let fused_mat = materialize_fused_atoms_quarantined(
            &canonical,
            &race.base_oid,
            &decision.selected_by_path,
        )
        .map_err(|e| e.to_string())?;
        let fused_exact = fused_mat.tree_oid == race.target_tree;

        // ECF conflict resolution with a noisy/failing 3rd candidate.
        let ecf_decision = fuse_candidates(
            &race.candidates_with_conflict,
            &race.evidence_with_conflict,
            &cfg,
        )
        .map_err(|e| e.to_string())?;
        let ecf_exact = match materialize_fused_atoms_quarantined(
            &canonical,
            &race.base_oid,
            &ecf_decision.selected_by_path,
        ) {
            Ok(m) => {
                m.tree_oid == race.target_tree && ecf_decision.plan.outcome == FusionOutcome::Fused
            }
            Err(_) => false,
        };

        let mut cross_verify_winner = None;
        if let (true, Some(cmd_str)) = (trust_repo, verify_cmd) {
            let trust = TrustPolicy {
                explicitly_trusted: true,
                allow_test_execution: true,
            };
            let solutions = vec![
                (
                    winner_cand.candidate_id.clone(),
                    winner_mat.tree_oid.clone(),
                    Some(winner_mat.quarantine_dir().to_path_buf()),
                ),
                (
                    "fused".to_string(),
                    fused_mat.tree_oid.clone(),
                    Some(fused_mat.quarantine_dir().to_path_buf()),
                ),
            ];
            let mut verifier = |dir: &Path, _label: &str| -> Result<(), String> {
                let status = Command::new("sh")
                    .arg("-c")
                    .arg(cmd_str)
                    .current_dir(dir)
                    .status_locked()
                    .map_err(|e| format!("failed spawning verify cmd: {e}"))?;
                if status.success() {
                    Ok(())
                } else {
                    Err(format!("exit status {:?}", status.code()))
                }
            };
            let matrix = run_cross_verification(
                &canonical,
                trust,
                &race.candidates_complementary,
                &solutions,
                &mut verifier,
            )
            .map_err(|e| e.to_string())?;
            cross_verify_winner = matrix.top_ranked_solution_id;
        }

        let had_conflict_or_breakage = !fused_exact || !ecf_exact;
        if single_exact {
            single_winner_solved += 1;
        }
        if fused_exact {
            fused_solved += 1;
        }
        if ecf_exact {
            ecf_conflict_solved += 1;
        }
        if had_conflict_or_breakage {
            conflict_or_breakage_count += 1;
        }

        rows.push(CommitBenchmarkRow {
            commit_oid: race.commit_oid.clone(),
            base_oid: race.base_oid.clone(),
            atom_count: race.atom_count,
            touches_prod_and_test: race.touches_prod_and_test,
            single_winner_exact_match: single_exact,
            fused_exact_match: fused_exact,
            ecf_conflict_resolved_exact_match: ecf_exact,
            had_conflict_or_breakage,
            cross_verify_winner,
        });
    }

    let n = races.len();
    let single_rate = (single_winner_solved as f64 / n as f64) * 100.0;
    let fused_rate = (fused_solved as f64 / n as f64) * 100.0;
    let conflict_rate = (conflict_or_breakage_count as f64 / n as f64) * 100.0;

    Ok(RepoBenchmarkReport {
        repo_name,
        repo_path: canonical.display().to_string(),
        commits_sampled: n,
        prod_and_test_commits,
        single_winner_solved,
        fused_solved,
        ecf_conflict_solved,
        conflict_or_breakage_count,
        single_winner_rate_pct: single_rate,
        fused_rate_pct: fused_rate,
        gain_pp: fused_rate - single_rate,
        conflict_or_breakage_rate_pct: conflict_rate,
        decision_latency_per_race: compute_stats(decision_per_race_ms),
        materialization_latency_per_race: compute_stats(mat_per_race_ms),
        rows,
    })
}

fn sample_multi_hunk_races(repo: &Path, limit: usize) -> Result<Vec<SampledRace>, String> {
    let scan_window = (limit * 12).max(120).to_string();
    let log_out = git_read(
        repo,
        &["log", "--no-merges", "--format=%H %P", "-n", &scan_window],
    )?;

    let mut races = Vec::new();
    for line in log_out.lines() {
        if races.len() >= limit {
            break;
        }
        let mut parts = line.split_whitespace();
        let Some(commit_oid) = parts.next() else {
            continue;
        };
        let Some(base_oid) = parts.next() else {
            continue;
        };

        // Check numstat / raw diff to skip binary or rename/mode-only commits so
        // exact tree reconstruction is cleanly testable via text edit atoms.
        let status_summary = git_read(
            repo,
            &[
                "diff",
                "--name-status",
                "--no-renames",
                base_oid,
                commit_oid,
            ],
        )?;
        if status_summary.is_empty() {
            continue;
        }

        let diff_text = git_read(repo, &["diff", "--no-renames", "-U3", base_oid, commit_oid])?;
        if diff_text.contains("Binary files ")
            || diff_text.contains("GIT binary patch")
            || diff_text.contains("\\ No newline at end of file")
            || diff_text.contains("old mode ")
            || diff_text.contains("submodule")
        {
            continue;
        }

        let Ok(atoms) = parse_unified_diff(&diff_text) else {
            continue;
        };
        if atoms.len() < 2 {
            continue;
        }

        // Verify that the full set of atoms reconstructs the exact target tree
        // cleanly (filters out mode-only or symlink diffs).
        let target_tree = git_read(repo, &["rev-parse", &format!("{commit_oid}^{{tree}}")])?;
        let mut all_by_path: BTreeMap<String, Vec<EditAtom>> = BTreeMap::new();
        for atom in &atoms {
            all_by_path
                .entry(atom.path.clone())
                .or_default()
                .push(atom.clone());
        }
        let Ok(check_mat) = materialize_fused_atoms_quarantined(repo, base_oid, &all_by_path)
        else {
            continue;
        };
        if check_mat.tree_oid != target_tree {
            continue;
        }

        let has_test = atoms.iter().any(|a| a.is_test_path);
        let has_prod = atoms.iter().any(|a| !a.is_test_path);
        let touches_prod_and_test = has_test && has_prod;

        // Partition atoms into two complementary candidates:
        // If commit touches both production & test files, Candidate A gets production
        // atoms and Candidate B gets test atoms; otherwise alternate atoms evenly.
        let (atoms_a, atoms_b): (Vec<EditAtom>, Vec<EditAtom>) = if touches_prod_and_test {
            atoms.iter().cloned().partition(|a| !a.is_test_path)
        } else {
            let mut a = Vec::new();
            let mut b = Vec::new();
            for (idx, atom) in atoms.iter().cloned().enumerate() {
                if idx % 2 == 0 {
                    a.push(atom);
                } else {
                    b.push(atom);
                }
            }
            (a, b)
        };
        if atoms_a.is_empty() || atoms_b.is_empty() {
            continue;
        }

        let cand_a = CandidatePatch {
            candidate_id: "cand-a".to_string(),
            base_oid: base_oid.to_string(),
            head_oid: None,
            raw_diff: String::new(),
            metrics: make_metrics(true, 0, &atoms_a, 1200, 0.02),
            atoms: atoms_a.clone(),
        };
        let cand_b = CandidatePatch {
            candidate_id: "cand-b".to_string(),
            base_oid: base_oid.to_string(),
            head_oid: None,
            raw_diff: String::new(),
            metrics: make_metrics(true, 0, &atoms_b, 1500, 0.03),
            atoms: atoms_b.clone(),
        };

        // Construct a conflicting 3rd candidate (failing CI) that corrupts the first atom.
        let mut corrupt_atom = atoms_a[0].clone();
        corrupt_atom
            .added_lines
            .push("// conflicting-unverified-edit".to_string());
        corrupt_atom.payload_hash =
            waylode_lib::engine::research_patch_fusion::atoms::compute_payload_hash(
                &corrupt_atom.path,
                corrupt_atom.base_start,
                corrupt_atom.base_len,
                &corrupt_atom.removed_lines,
                &corrupt_atom.added_lines,
                corrupt_atom.is_new_file,
                corrupt_atom.is_deleted_file,
            );
        let cand_c = CandidatePatch {
            candidate_id: "cand-c-conflict".to_string(),
            base_oid: base_oid.to_string(),
            head_oid: None,
            raw_diff: String::new(),
            metrics: make_metrics(false, 1, std::slice::from_ref(&corrupt_atom), 1800, 0.04),
            atoms: vec![corrupt_atom],
        };

        let mut evidence_with_conflict = BTreeMap::new();
        evidence_with_conflict.insert(
            "cand-a".to_string(),
            CandidateEvidence {
                base_tests_passed: Some(true),
                cross_verify_score: 2.0,
                peer_tests_passed: 1,
                distinguishing_passed: 0,
            },
        );
        evidence_with_conflict.insert(
            "cand-b".to_string(),
            CandidateEvidence {
                base_tests_passed: Some(true),
                cross_verify_score: 2.0,
                peer_tests_passed: 1,
                distinguishing_passed: 0,
            },
        );
        evidence_with_conflict.insert(
            "cand-c-conflict".to_string(),
            CandidateEvidence {
                base_tests_passed: Some(false),
                cross_verify_score: 0.0,
                peer_tests_passed: 0,
                distinguishing_passed: 0,
            },
        );

        races.push(SampledRace {
            commit_oid: commit_oid.to_string(),
            base_oid: base_oid.to_string(),
            target_tree,
            atom_count: atoms.len(),
            touches_prod_and_test,
            candidates_complementary: vec![cand_a.clone(), cand_b.clone()],
            candidates_with_conflict: vec![cand_a, cand_b, cand_c],
            evidence_with_conflict,
        });
    }

    Ok(races)
}

fn make_metrics(
    all_passed: bool,
    failed: usize,
    atoms: &[EditAtom],
    duration_ms: u64,
    cost_usd: f64,
) -> CandidateMetrics {
    let insertions: usize = atoms.iter().map(|a| a.added_lines.len()).sum();
    let deletions: usize = atoms.iter().map(|a| a.removed_lines.len()).sum();
    let files_changed = atoms
        .iter()
        .map(|a| a.path.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    CandidateMetrics {
        ci: Some(CiVerdictSummary {
            own_checks: None,
            all_passed,
            narrowed: false,
            passed: usize::from(all_passed),
            failed,
            skipped: 0,
            duration_ms,
            summary: if all_passed {
                "ci_passed".to_string()
            } else {
                "ci_failed".to_string()
            },
        }),
        diff: DiffMetrics {
            files_changed,
            insertions,
            deletions,
        },
        dirty_files: 0,
        dirty_unknown: false,
        duration_ms,
        cost_usd,
    }
}

fn git_read(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output_locked()
        .map_err(|e| format!("failed spawning git {:?}: {e}", args))?;
    if !output.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string())
}

fn measure_noise_floor(runs: usize) -> TimingStats {
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t0 = Instant::now();
        std::hint::black_box(0u64);
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    compute_stats(samples)
}

fn compute_stats(samples_ms: Vec<f64>) -> TimingStats {
    let mut sorted = samples_ms.clone();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let med = median(&mut sorted.clone());
    let q1 = percentile(&sorted, 0.25);
    let q3 = percentile(&sorted, 0.75);
    TimingStats {
        runs: n,
        median_ms: med,
        iqr_ms: q3 - q1,
        q1_ms: q1,
        q3_ms: q3,
        min_ms: sorted.first().copied().unwrap_or(0.0),
        max_ms: sorted.last().copied().unwrap_or(0.0),
        samples_ms,
    }
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = p * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

fn print_markdown(report: &FullBenchmarkReport) {
    println!(
        "# Study 007 Patch Fusion Benchmark Results (n = {} runs)\n",
        report.runs
    );
    println!(
        "- Timing noise floor: median `{:.6} ms`, IQR `{:.6} ms` (min `{:.6} ms`, max `{:.6} ms`)\n",
        report.noise_floor.median_ms,
        report.noise_floor.iqr_ms,
        report.noise_floor.min_ms,
        report.noise_floor.max_ms
    );
    println!(
        "| Repository | Commits | Prod+Test | Single-Winner Exact | Fused Exact | Gain (pp) | ECF Conflict Solved | Conflict/Breakage | Decision Median (ms) | Decision IQR (ms) | Materialize Median (ms) | Materialize IQR (ms) |"
    );
    println!(
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for r in &report.repos {
        println!(
            "| {} | {} | {} | {}/{} ({:.1}%) | {}/{} ({:.1}%) | +{:.1} pp | {}/{} | {:.1}% | {:.4} | {:.4} | {:.3} | {:.3} |",
            r.repo_name,
            r.commits_sampled,
            r.prod_and_test_commits,
            r.single_winner_solved,
            r.commits_sampled,
            r.single_winner_rate_pct,
            r.fused_solved,
            r.commits_sampled,
            r.fused_rate_pct,
            r.gain_pp,
            r.ecf_conflict_solved,
            r.commits_sampled,
            r.conflict_or_breakage_rate_pct,
            r.decision_latency_per_race.median_ms,
            r.decision_latency_per_race.iqr_ms,
            r.materialization_latency_per_race.median_ms,
            r.materialization_latency_per_race.iqr_ms
        );
    }
    println!(
        "| **Aggregate** | **{}** | **{}** | **{:.1}%** | **{:.1}%** | **+{:.1} pp** | — | **{:.1}%** | **{:.4}** | — | **{:.3}** | — |",
        report.aggregate_commits,
        report
            .repos
            .iter()
            .map(|r| r.prod_and_test_commits)
            .sum::<usize>(),
        report.aggregate_single_winner_rate_pct,
        report.aggregate_fused_rate_pct,
        report.aggregate_gain_pp,
        report.aggregate_conflict_rate_pct,
        report.aggregate_decision_median_ms,
        report.aggregate_materialization_median_ms
    );
}
