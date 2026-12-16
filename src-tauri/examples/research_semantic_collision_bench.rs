//! Offline merge-replay benchmark harness for DevMap blast-cone intersection
//! vs. path intersection (`diff-tree --name-only`), pairwise `git merge-tree`
//! in `ObjectQuarantine`, and lightweight Git churn heuristics.
//!
//! Run with:
//! `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1 cargo run --manifest-path src-tauri/Cargo.toml --no-default-features --features research-semantic-collision --example research_semantic_collision_bench -- --runs 5 --out /tmp/research-001-benchmark.json`

use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use waylode_lib::engine::object_quarantine::{MergeCandidate, ObjectQuarantine};
use waylode_lib::insights::semantic_collision::{
    analyze_revision_pair, is_enabled, with_warm_revision_session, SemanticCollisionVerdict,
    RESEARCH_SEMANTIC_COLLISION_ENV,
};
use waylode_lib::procguard::LockedSpawn;

fn bench_git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    let out = cmd
        .output_locked()
        .map_err(|e| format!("git spawn failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug, Clone)]
struct MergeSample {
    merge_sha: String,
    parent1: String,
    parent2: String,
    base_sha: String,
    subject: String,
    files_p1: HashSet<String>,
    files_p2: HashSet<String>,
    is_disjoint: bool,
    textual_conflict: bool,
    evil_merge: bool,
    post_merge_fixup_sha: Option<String>,
    post_merge_fixup_subject: Option<String>,
    semantic_breakage: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ConfusionMetrics {
    tp: usize,
    fp: usize,
    fn_count: usize,
    tn: usize,
    inconclusive: usize,
    precision: f64,
    recall: f64,
    f1: f64,
    false_alarm_rate: f64,
    inconclusive_rate: f64,
}

#[derive(Debug, Clone, Serialize)]
struct PredictorRunResult {
    run_index: usize,
    disjoint_metrics: ConfusionMetrics,
    all_metrics: ConfusionMetrics,
    median_pair_ms: f64,
    iqr_pair_ms: f64,
    total_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
struct PredictorSummary {
    name: String,
    runs: usize,
    disjoint_metrics: ConfusionMetrics,
    all_metrics: ConfusionMetrics,
    median_pair_ms_across_runs: f64,
    iqr_pair_ms_across_runs: f64,
    per_run_median_pair_ms: Vec<f64>,
}

#[derive(Debug, Clone, Serialize)]
struct ErrorCase {
    merge_sha: String,
    subject: String,
    category: String,
    predictor: String,
    shared_symbols_count: usize,
    shared_files_count: usize,
    sample_shared_symbols: Vec<String>,
    verdict: String,
    complete: bool,
    fixup_sha: Option<String>,
    fixup_subject: Option<String>,
    refusal_sample: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct RepoBenchmarkReport {
    repo_name: String,
    repo_path: String,
    sampled_two_parent_merges: usize,
    nontrivial_merges: usize,
    disjoint_merges: usize,
    disjoint_pct: f64,
    blast_evaluated_disjoint: usize,
    blast_timing_cohort_size: usize,
    textual_conflicts: usize,
    evil_clean_merges: usize,
    disjoint_semantic_breakages: usize,
    noise_floor_median_ms: f64,
    noise_floor_iqr_ms: f64,
    cold_api_median_pair_ms: f64,
    cold_api_iqr_pair_ms: f64,
    cold_api_sample_count: usize,
    predictors: Vec<PredictorSummary>,
    error_analysis: Vec<ErrorCase>,
}

#[derive(Debug, Clone, Serialize)]
struct BenchmarkOutput {
    runs: usize,
    max_merges: usize,
    repos: Vec<RepoBenchmarkReport>,
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn median_and_iqr(values: &[f64]) -> (f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0);
    }
    let mut s = values.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let med = percentile_sorted(&s, 0.50);
    let q1 = percentile_sorted(&s, 0.25);
    let q3 = percentile_sorted(&s, 0.75);
    (med, q3 - q1)
}

fn compute_metrics(
    tp: usize,
    fp: usize,
    fn_count: usize,
    tn: usize,
    inconclusive: usize,
) -> ConfusionMetrics {
    let total = tp + fp + fn_count + tn + inconclusive;
    let precision = if tp + fp > 0 {
        tp as f64 / (tp + fp) as f64
    } else {
        0.0
    };
    let recall = if tp + fn_count > 0 {
        tp as f64 / (tp + fn_count) as f64
    } else {
        0.0
    };
    let f1 = if precision + recall > 0.0 {
        2.0 * precision * recall / (precision + recall)
    } else {
        0.0
    };
    let clean_total = fp + tn;
    let false_alarm_rate = if clean_total > 0 {
        fp as f64 / clean_total as f64
    } else {
        0.0
    };
    let inconclusive_rate = if total > 0 {
        inconclusive as f64 / total as f64
    } else {
        0.0
    };
    ConfusionMetrics {
        tp,
        fp,
        fn_count,
        tn,
        inconclusive,
        precision,
        recall,
        f1,
        false_alarm_rate,
        inconclusive_rate,
    }
}

fn is_fixup_subject(subject: &str) -> bool {
    let lower = subject.to_ascii_lowercase();
    for kw in [
        "fix", "revert", "broken", "compile", "build", "regress", "hotfix", "repair", "ci",
    ] {
        if lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == kw)
        {
            return true;
        }
    }
    false
}

fn diff_tree_set(repo: &Path, base: &str, head: &str) -> HashSet<String> {
    bench_git(repo, &["diff-tree", "-r", "--name-only", base, head])
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn sample_merges(repo: &Path, max_merges: usize) -> (usize, Vec<MergeSample>) {
    // One batched `git log` for first-parent commits, subjects, and changed files.
    let fp_out = bench_git(
        repo,
        &[
            "log",
            "--first-parent",
            "--max-count=600",
            "--name-only",
            "--format=__COMMIT__\t%H\t%s",
            "HEAD",
        ],
    )
    .unwrap_or_default();

    let mut fp_commits: Vec<String> = Vec::new();
    let mut fp_index: HashMap<String, usize> = HashMap::new();
    let mut fp_subjects: HashMap<String, String> = HashMap::new();
    let mut fp_files: HashMap<String, HashSet<String>> = HashMap::new();
    let mut cur_sha: Option<String> = None;
    let mut cur_is_fix = false;

    for line in fp_out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("__COMMIT__\t") {
            if let Some((sha, subj)) = rest.split_once('\t') {
                let idx = fp_commits.len();
                fp_commits.push(sha.to_string());
                fp_index.insert(sha.to_string(), idx);
                fp_subjects.insert(sha.to_string(), subj.to_string());
                cur_is_fix = is_fixup_subject(subj);
                cur_sha = Some(sha.to_string());
            }
        } else if cur_is_fix {
            if let Some(sha) = &cur_sha {
                fp_files
                    .entry(sha.clone())
                    .or_default()
                    .insert(trimmed.to_string());
            }
        }
    }

    let max_arg = format!("--max-count={max_merges}");
    let merge_lines = bench_git(
        repo,
        &[
            "log",
            "--merges",
            &max_arg,
            "--format=%H\t%P\t%T\t%s",
            "HEAD",
        ],
    )
    .unwrap_or_default();

    let mut two_parent: Vec<(String, String, String, String, String)> = Vec::new();
    for line in merge_lines.lines() {
        let mut parts = line.splitn(4, '\t');
        let (Some(m), Some(parents), Some(tree), Some(subj)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let p: Vec<&str> = parents.split_whitespace().collect();
        if p.len() == 2 {
            two_parent.push((
                m.to_string(),
                p[0].to_string(),
                p[1].to_string(),
                tree.to_string(),
                subj.to_string(),
            ));
        }
    }

    let sampled_count = two_parent.len();
    let mut samples = Vec::new();

    let batch_deadline = Instant::now() + Duration::from_secs(300);
    let mut stream = ObjectQuarantine::open_stream(repo, batch_deadline).ok();

    for (m, p1, p2, actual_tree, subject) in two_parent {
        let Ok(base_raw) = bench_git(repo, &["merge-base", &p1, &p2]) else {
            continue;
        };
        let base = base_raw.trim().to_string();
        if base.is_empty() || base == p1 || base == p2 {
            continue;
        }
        let files_p1 = diff_tree_set(repo, &base, &p1);
        let files_p2 = diff_tree_set(repo, &base, &p2);
        if files_p1.is_empty() || files_p2.is_empty() {
            continue;
        }
        let is_disjoint = files_p1.is_disjoint(&files_p2);

        let (textual_conflict, evil_merge) = if let Some(st) = stream.as_mut() {
            let pair_deadline = Instant::now() + Duration::from_secs(15);
            match st.merge_candidate_until(&p1, &p2, pair_deadline) {
                MergeCandidate::Conflict { .. } => (true, false),
                MergeCandidate::Clean { tree } => {
                    (false, !actual_tree.is_empty() && tree != actual_tree)
                }
                MergeCandidate::Unknown { .. } => (false, false),
            }
        } else {
            (false, false)
        };

        let mut post_merge_fixup = false;
        let mut post_merge_fixup_sha = None;
        let mut post_merge_fixup_subject = None;
        if let Some(&idx) = fp_index.get(&m) {
            let merged_union: HashSet<&String> = files_p1.union(&files_p2).collect();
            for step in 1..=3 {
                if idx < step {
                    break;
                }
                let nxt = &fp_commits[idx - step];
                if let Some(touched) = fp_files.get(nxt) {
                    if touched.iter().any(|f| merged_union.contains(f)) {
                        post_merge_fixup = true;
                        post_merge_fixup_sha = Some(nxt.clone());
                        post_merge_fixup_subject = fp_subjects.get(nxt).cloned();
                        break;
                    }
                }
            }
        }

        let semantic_breakage = evil_merge || post_merge_fixup;
        samples.push(MergeSample {
            merge_sha: m,
            parent1: p1,
            parent2: p2,
            base_sha: base,
            subject,
            files_p1,
            files_p2,
            is_disjoint,
            textual_conflict,
            evil_merge,
            post_merge_fixup_sha,
            post_merge_fixup_subject,
            semantic_breakage,
        });
    }

    (sampled_count, samples)
}

fn measure_noise_floor(repo: &Path) -> (f64, f64) {
    let mut times = Vec::with_capacity(50);
    for _ in 0..50 {
        let t0 = Instant::now();
        let _ = bench_git(repo, &["rev-parse", "HEAD"]);
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    median_and_iqr(&times)
}

/// Lightweight Git churn heuristic inspired by Owhadi-Kareshk et al.
/// (DOI:10.1109/ESEM.2019.8870173): combines changed file counts, shared
/// parent directories, commit counts, and line churn on both branches.
fn predict_git_churn(repo: &Path, s: &MergeSample) -> bool {
    let dirs = |files: &HashSet<String>| -> HashSet<String> {
        files
            .iter()
            .map(|f| match f.rfind('/') {
                Some(i) => f[..i].to_string(),
                None => ".".to_string(),
            })
            .collect()
    };
    let d1 = dirs(&s.files_p1);
    let d2 = dirs(&s.files_p2);
    let shared_dirs = d1.intersection(&d2).count();

    let count_lines = |base: &str, head: &str| -> usize {
        let out = bench_git(repo, &["diff", "--numstat", base, head]).unwrap_or_default();
        out.lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                let a = parts.next()?.parse::<usize>().ok()?;
                let d = parts.next()?.parse::<usize>().ok()?;
                Some(a + d)
            })
            .sum()
    };
    let churn_a = count_lines(&s.base_sha, &s.parent1);
    let churn_b = count_lines(&s.base_sha, &s.parent2);
    let total_files = s.files_p1.len() + s.files_p2.len();
    let total_churn = churn_a + churn_b;

    shared_dirs > 0 && total_files >= 4 && total_churn >= 50
}

#[derive(Clone, Copy)]
enum PredOutcome {
    Positive,
    Negative,
    Inconclusive,
}

fn run_predictor_once<F>(
    samples: &[MergeSample],
    mut eval: F,
) -> (ConfusionMetrics, ConfusionMetrics, f64, f64, f64)
where
    F: FnMut(&MergeSample) -> PredOutcome,
{
    let mut d_tp = 0;
    let mut d_fp = 0;
    let mut d_fn = 0;
    let mut d_tn = 0;
    let mut d_inc = 0;

    let mut a_tp = 0;
    let mut a_fp = 0;
    let mut a_fn = 0;
    let mut a_tn = 0;
    let mut a_inc = 0;

    let mut pair_ms = Vec::with_capacity(samples.len());
    let t_total = Instant::now();

    for s in samples {
        let t0 = Instant::now();
        let pred = eval(s);
        pair_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let all_truth = s.textual_conflict || s.semantic_breakage;
        match (pred, all_truth) {
            (PredOutcome::Positive, true) => a_tp += 1,
            (PredOutcome::Positive, false) => a_fp += 1,
            (PredOutcome::Negative, true) => a_fn += 1,
            (PredOutcome::Negative, false) => a_tn += 1,
            (PredOutcome::Inconclusive, _) => a_inc += 1,
        }

        if s.is_disjoint {
            let disj_truth = s.semantic_breakage;
            match (pred, disj_truth) {
                (PredOutcome::Positive, true) => d_tp += 1,
                (PredOutcome::Positive, false) => d_fp += 1,
                (PredOutcome::Negative, true) => d_fn += 1,
                (PredOutcome::Negative, false) => d_tn += 1,
                (PredOutcome::Inconclusive, _) => d_inc += 1,
            }
        }
    }

    let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
    let (med, iqr) = median_and_iqr(&pair_ms);
    (
        compute_metrics(d_tp, d_fp, d_fn, d_tn, d_inc),
        compute_metrics(a_tp, a_fp, a_fn, a_tn, a_inc),
        med,
        iqr,
        total_ms,
    )
}

fn summarize_runs(name: &str, runs: Vec<PredictorRunResult>) -> PredictorSummary {
    let per_run_meds: Vec<f64> = runs.iter().map(|r| r.median_pair_ms).collect();
    let (med_across, iqr_across) = median_and_iqr(&per_run_meds);
    let last = runs.last().expect("at least one run");
    PredictorSummary {
        name: name.to_string(),
        runs: runs.len(),
        disjoint_metrics: last.disjoint_metrics.clone(),
        all_metrics: last.all_metrics.clone(),
        median_pair_ms_across_runs: med_across,
        iqr_pair_ms_across_runs: iqr_across,
        per_run_median_pair_ms: per_run_meds,
    }
}

fn benchmark_repo(
    repo_name: &str,
    repo_path: &Path,
    runs: usize,
    max_merges: usize,
    max_blast_disjoint: usize,
    blast_timing_pairs: usize,
) -> RepoBenchmarkReport {
    eprintln!(
        "[{repo_name}] sampling up to {max_merges} two-parent merges from {}...",
        repo_path.display()
    );
    let (sampled_two_parent_merges, samples) = sample_merges(repo_path, max_merges);
    let nontrivial_merges = samples.len();
    let disjoint_merges = samples.iter().filter(|s| s.is_disjoint).count();
    let disjoint_pct = if nontrivial_merges > 0 {
        100.0 * disjoint_merges as f64 / nontrivial_merges as f64
    } else {
        0.0
    };
    let textual_conflicts = samples.iter().filter(|s| s.textual_conflict).count();
    let evil_clean_merges = samples.iter().filter(|s| s.evil_merge).count();
    let disjoint_semantic_breakages = samples
        .iter()
        .filter(|s| s.is_disjoint && s.semantic_breakage)
        .count();

    let (noise_floor_median_ms, noise_floor_iqr_ms) = measure_noise_floor(repo_path);
    eprintln!(
        "[{repo_name}] nontrivial={nontrivial_merges} disjoint={disjoint_merges} ({disjoint_pct:.1}%) disjoint_breakages={disjoint_semantic_breakages} noise_floor={noise_floor_median_ms:.2}ms"
    );

    let repo_str = repo_path.to_str().expect("utf8 path");
    let mut predictors = Vec::new();
    let mut error_analysis: Vec<ErrorCase> = Vec::new();

    // 1. diff-tree --name-only path intersection baseline
    let mut diff_runs = Vec::with_capacity(runs);
    for run_index in 0..runs {
        let (dm, am, med, iqr, total) = run_predictor_once(&samples, |s| {
            let f1 = diff_tree_set(repo_path, &s.base_sha, &s.parent1);
            let f2 = diff_tree_set(repo_path, &s.base_sha, &s.parent2);
            if f1.is_disjoint(&f2) {
                PredOutcome::Negative
            } else {
                PredOutcome::Positive
            }
        });
        diff_runs.push(PredictorRunResult {
            run_index,
            disjoint_metrics: dm,
            all_metrics: am,
            median_pair_ms: med,
            iqr_pair_ms: iqr,
            total_ms: total,
        });
    }
    predictors.push(summarize_runs("diff_tree_path_intersection", diff_runs));

    // 2. Pairwise git merge-tree in ObjectQuarantine baseline
    let mut mt_runs = Vec::with_capacity(runs);
    for run_index in 0..runs {
        let batch_deadline = Instant::now() + Duration::from_secs(300);
        let mut stream = ObjectQuarantine::open_stream(repo_path, batch_deadline).ok();
        let (dm, am, med, iqr, total) = run_predictor_once(&samples, |s| {
            let Some(st) = stream.as_mut() else {
                return PredOutcome::Inconclusive;
            };
            let pair_deadline = Instant::now() + Duration::from_secs(15);
            match st.merge_candidate_until(&s.parent1, &s.parent2, pair_deadline) {
                MergeCandidate::Conflict { .. } => PredOutcome::Positive,
                MergeCandidate::Clean { .. } => PredOutcome::Negative,
                MergeCandidate::Unknown { .. } => PredOutcome::Inconclusive,
            }
        });
        mt_runs.push(PredictorRunResult {
            run_index,
            disjoint_metrics: dm,
            all_metrics: am,
            median_pair_ms: med,
            iqr_pair_ms: iqr,
            total_ms: total,
        });
    }
    predictors.push(summarize_runs("git_merge_tree_quarantine", mt_runs));

    // 3. Lightweight Git churn heuristic (Owhadi-Kareshk et al.)
    let mut churn_runs = Vec::with_capacity(runs);
    for run_index in 0..runs {
        let (dm, am, med, iqr, total) = run_predictor_once(&samples, |s| {
            if predict_git_churn(repo_path, s) {
                PredOutcome::Positive
            } else {
                PredOutcome::Negative
            }
        });
        churn_runs.push(PredictorRunResult {
            run_index,
            disjoint_metrics: dm,
            all_metrics: am,
            median_pair_ms: med,
            iqr_pair_ms: iqr,
            total_ms: total,
        });
    }
    predictors.push(summarize_runs("git_churn_heuristic", churn_runs));

    // 4 & 5. DevMap blast-cone intersection at k = 1 and k = 2 (warm StoreGraph session)
    // Evaluated on disjoint-file merges (retaining 100% of disjoint semantic breakages
    // plus a deterministic prefix of clean disjoint merges up to `max_blast_disjoint` when > 0).
    let mut blast_disjoint_indices: Vec<usize> = Vec::new();
    for (i, s) in samples.iter().enumerate() {
        if s.is_disjoint && s.semantic_breakage {
            blast_disjoint_indices.push(i);
        }
    }
    for (i, s) in samples.iter().enumerate() {
        if s.is_disjoint
            && !s.semantic_breakage
            && (max_blast_disjoint == 0 || blast_disjoint_indices.len() < max_blast_disjoint)
        {
            blast_disjoint_indices.push(i);
        }
    }
    blast_disjoint_indices.sort_unstable();
    let blast_evaluated_disjoint = blast_disjoint_indices.len();

    // Optional stratified timing cohort for repeated runs when per-pair blast latency is multi-second.
    let timing_indices: Vec<usize> =
        if blast_timing_pairs > 0 && blast_timing_pairs < blast_disjoint_indices.len() {
            let mut chosen = Vec::with_capacity(blast_timing_pairs);
            let mut breakages: Vec<usize> = blast_disjoint_indices
                .iter()
                .copied()
                .filter(|&i| samples[i].semantic_breakage)
                .collect();
            let mut clean: Vec<usize> = blast_disjoint_indices
                .iter()
                .copied()
                .filter(|&i| !samples[i].semantic_breakage)
                .collect();
            let target_breakages = (blast_timing_pairs / 2).min(breakages.len());
            chosen.extend(breakages.drain(..target_breakages));
            let remaining = blast_timing_pairs.saturating_sub(chosen.len());
            chosen.extend(clean.drain(..remaining.min(clean.len())));
            chosen.sort_unstable();
            chosen
        } else {
            blast_disjoint_indices.clone()
        };
    let timing_set: HashSet<usize> = timing_indices.iter().copied().collect();
    let full_set: HashSet<usize> = blast_disjoint_indices.iter().copied().collect();

    eprintln!(
        "[{repo_name}] baselines complete; running blast_cone k=1,2 on {blast_evaluated_disjoint}/{disjoint_merges} disjoint merges (timing cohort={} x {runs} runs)...",
        timing_indices.len()
    );

    for depth in [1u32, 2u32] {
        let pred_name = format!("blast_cone_k{depth}");
        let mut blast_runs = Vec::with_capacity(runs);
        with_warm_revision_session(repo_str, |eval_pair| {
            // Run 0 evaluates the full accuracy cohort; runs 1..runs evaluate the timing cohort
            // (identical to full cohort when blast_timing_pairs == 0).
            let mut full_dm: Option<ConfusionMetrics> = None;
            let mut full_am: Option<ConfusionMetrics> = None;

            for run_index in 0..runs {
                let is_accuracy_pass = run_index == 0;
                let active_set = if is_accuracy_pass {
                    &full_set
                } else {
                    &timing_set
                };
                let mut tp_logged = 0usize;
                let mut fp_logged = 0usize;
                let mut fn_logged = 0usize;
                let mut inc_logged = 0usize;

                let mut d_tp = 0;
                let mut d_fp = 0;
                let mut d_fn = 0;
                let mut d_tn = 0;
                let mut d_inc = 0;
                let mut a_tp = 0;
                let mut a_fp = 0;
                let mut a_fn = 0;
                let mut a_tn = 0;
                let mut a_inc = 0;
                let mut timing_pair_ms = Vec::new();
                let mut all_pair_ms = Vec::new();
                let t_total = Instant::now();

                for (i, s) in samples.iter().enumerate() {
                    let all_truth = s.textual_conflict || s.semantic_breakage;
                    if !s.is_disjoint {
                        // Stage-1 path intersection already flags overlapping-file merges.
                        if all_truth {
                            a_tp += 1;
                        } else {
                            a_fp += 1;
                        }
                        continue;
                    }
                    if !active_set.contains(&i) {
                        continue;
                    }
                    let t0 = Instant::now();
                    let rep = eval_pair(&s.base_sha, &s.parent1, &s.parent2, depth);
                    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    all_pair_ms.push(elapsed_ms);
                    if timing_set.contains(&i) {
                        timing_pair_ms.push(elapsed_ms);
                    }

                    let outcome = match rep.verdict {
                        SemanticCollisionVerdict::Overlap => PredOutcome::Positive,
                        SemanticCollisionVerdict::Disjoint => PredOutcome::Negative,
                        SemanticCollisionVerdict::Inconclusive
                        | SemanticCollisionVerdict::Disabled => PredOutcome::Inconclusive,
                    };
                    match (outcome, all_truth) {
                        (PredOutcome::Positive, true) => a_tp += 1,
                        (PredOutcome::Positive, false) => a_fp += 1,
                        (PredOutcome::Negative, true) => a_fn += 1,
                        (PredOutcome::Negative, false) => a_tn += 1,
                        (PredOutcome::Inconclusive, _) => a_inc += 1,
                    }
                    match (outcome, s.semantic_breakage) {
                        (PredOutcome::Positive, true) => d_tp += 1,
                        (PredOutcome::Positive, false) => d_fp += 1,
                        (PredOutcome::Negative, true) => d_fn += 1,
                        (PredOutcome::Negative, false) => d_tn += 1,
                        (PredOutcome::Inconclusive, _) => d_inc += 1,
                    }
                    if is_accuracy_pass {
                        let cat = match (outcome, s.semantic_breakage) {
                            (PredOutcome::Positive, true) if tp_logged < 5 => {
                                tp_logged += 1;
                                Some("tp")
                            }
                            (PredOutcome::Positive, false) if fp_logged < 5 => {
                                fp_logged += 1;
                                Some("fp")
                            }
                            (PredOutcome::Negative, true) if fn_logged < 5 => {
                                fn_logged += 1;
                                Some("fn")
                            }
                            (PredOutcome::Inconclusive, _) if inc_logged < 5 => {
                                inc_logged += 1;
                                Some("inconclusive")
                            }
                            _ => None,
                        };
                        if let Some(category) = cat {
                            let refusal_sample = rep
                                .left
                                .refusals
                                .first()
                                .or_else(|| rep.right.refusals.first())
                                .or(rep.reason.as_ref())
                                .cloned();
                            error_analysis.push(ErrorCase {
                                merge_sha: s.merge_sha.clone(),
                                subject: s.subject.clone(),
                                category: category.to_string(),
                                predictor: pred_name.clone(),
                                shared_symbols_count: rep.shared_symbols.len(),
                                shared_files_count: rep.shared_files.len(),
                                sample_shared_symbols: rep
                                    .shared_symbols
                                    .iter()
                                    .take(5)
                                    .map(|sym| {
                                        format!(
                                            "{} (L={},R={})",
                                            sym.qualified_name,
                                            sym.left_distance,
                                            sym.right_distance
                                        )
                                    })
                                    .collect(),
                                verdict: format!("{:?}", rep.verdict),
                                complete: rep.complete,
                                fixup_sha: s.post_merge_fixup_sha.clone(),
                                fixup_subject: s.post_merge_fixup_subject.clone(),
                                refusal_sample,
                            });
                        }
                    }
                }
                let total = t_total.elapsed().as_secs_f64() * 1000.0;
                let (med, iqr) = median_and_iqr(&timing_pair_ms);
                let dm = compute_metrics(d_tp, d_fp, d_fn, d_tn, d_inc);
                let am = compute_metrics(a_tp, a_fp, a_fn, a_tn, a_inc);
                if is_accuracy_pass {
                    let (full_med, full_iqr) = median_and_iqr(&all_pair_ms);
                    eprintln!(
                        "[{repo_name}] {pred_name} accuracy pass (n={}): disjoint P={:.3} R={:.3} F1={:.3} FAR={:.3} INC={:.3} full_med={:.2}ms full_iqr={:.2}ms",
                        all_pair_ms.len(),
                        dm.precision,
                        dm.recall,
                        dm.f1,
                        dm.false_alarm_rate,
                        dm.inconclusive_rate,
                        full_med,
                        full_iqr
                    );
                    full_dm = Some(dm.clone());
                    full_am = Some(am.clone());
                }
                eprintln!(
                    "[{repo_name}] {pred_name} timing run {}/{}: cohort_n={} med={:.2}ms iqr={:.2}ms",
                    run_index + 1,
                    runs,
                    timing_pair_ms.len(),
                    med,
                    iqr
                );
                blast_runs.push(PredictorRunResult {
                    run_index,
                    disjoint_metrics: full_dm.clone().unwrap_or(dm),
                    all_metrics: full_am.clone().unwrap_or(am),
                    median_pair_ms: med,
                    iqr_pair_ms: iqr,
                    total_ms: total,
                });
            }
        })
        .unwrap_or_else(|e| panic!("warm blast session failed for {repo_name}: {e}"));
        predictors.push(summarize_runs(&pred_name, blast_runs));
    }

    // Also measure cold-API per-pair latency (opening StoreGraph per blast_report call)
    // on up to 2 stratified disjoint pairs x `runs` iterations so cold vs warm latency is documented.
    let cold_pairs: Vec<&MergeSample> = timing_indices
        .iter()
        .take(2)
        .map(|&i| &samples[i])
        .collect();
    let mut cold_times_ms = Vec::new();
    for _ in 0..runs {
        for s in &cold_pairs {
            let t0 = Instant::now();
            let _ = analyze_revision_pair(repo_str, &s.base_sha, &s.parent1, &s.parent2, 1);
            cold_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let (cold_api_median_pair_ms, cold_api_iqr_pair_ms) = median_and_iqr(&cold_times_ms);
    eprintln!(
        "[{repo_name}] cold blast_report API: med={cold_api_median_pair_ms:.1}ms iqr={cold_api_iqr_pair_ms:.1}ms (n={})",
        cold_times_ms.len()
    );

    RepoBenchmarkReport {
        repo_name: repo_name.to_string(),
        repo_path: repo_path.to_string_lossy().into_owned(),
        sampled_two_parent_merges,
        nontrivial_merges,
        disjoint_merges,
        disjoint_pct,
        blast_evaluated_disjoint,
        blast_timing_cohort_size: timing_indices.len(),
        textual_conflicts,
        evil_clean_merges,
        disjoint_semantic_breakages,
        noise_floor_median_ms,
        noise_floor_iqr_ms,
        cold_api_median_pair_ms,
        cold_api_iqr_pair_ms,
        cold_api_sample_count: cold_times_ms.len(),
        predictors,
        error_analysis,
    }
}

fn main() {
    if !is_enabled() {
        eprintln!(
            "Refusing to run: set {RESEARCH_SEMANTIC_COLLISION_ENV}=1 to opt in to the research benchmark."
        );
        std::process::exit(2);
    }

    let mut runs: usize = 5;
    let mut max_merges: usize = 200;
    let mut max_blast_disjoint: usize = 0;
    let mut blast_timing_pairs: usize = 0;
    let mut out_path = PathBuf::from("/tmp/research-001-benchmark.json");
    let mut repos: Vec<(String, PathBuf)> = Vec::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--runs" => {
                runs = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--runs expects integer >= 1");
            }
            "--max-merges" => {
                max_merges = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--max-merges expects integer >= 1");
            }
            "--max-blast-disjoint" => {
                max_blast_disjoint = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--max-blast-disjoint expects integer >= 0");
            }
            "--blast-timing-pairs" => {
                blast_timing_pairs = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--blast-timing-pairs expects integer >= 0");
            }
            "--out" => {
                out_path = PathBuf::from(args.next().expect("--out expects path"));
            }
            "--repo" => {
                let spec = args.next().expect("--repo expects name=path");
                let (name, path) = spec
                    .split_once('=')
                    .expect("--repo must be formatted as name=path");
                repos.push((name.to_string(), PathBuf::from(path)));
            }
            other => {
                eprintln!("Unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    if repos.is_empty() {
        repos = vec![
            ("GitPulse".into(), PathBuf::from("/app/GitPulse")),
            ("DevCouncil".into(), PathBuf::from("/app/DevCouncil")),
            ("Manvi".into(), PathBuf::from("/app/Manvi")),
        ];
    }

    let mut repo_reports = Vec::new();
    for (name, path) in repos {
        repo_reports.push(benchmark_repo(
            &name,
            &path,
            runs,
            max_merges,
            max_blast_disjoint,
            blast_timing_pairs,
        ));
    }

    let output = BenchmarkOutput {
        runs,
        max_merges,
        repos: repo_reports,
    };
    let json = serde_json::to_string_pretty(&output).expect("serialize benchmark output");
    std::fs::write(&out_path, &json).expect("write benchmark JSON");
    println!("Wrote benchmark summary to {}", out_path.display());
}
