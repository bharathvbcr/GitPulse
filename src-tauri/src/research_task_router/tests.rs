//! Unit tests for Study 003 (`research-task-router`).

use super::cascade::{execute_cascade, AttemptMetrics, MAX_ESCALATION_STEPS};
use super::features::{aggregate_blast_payloads, extract_blast_features, BlastFeatures};
use super::harness::{
    run_paired_evaluation, study003_manvibench_tasks, write_study003_summaries, BenchmarkArm,
    OfflineReplayExecutor,
};
use super::policy::{decide_route, ModelTier, RoutingThresholds};
use super::{is_enabled_from_value, plan_task_dispatch, RESEARCH_TASK_ROUTER_ENV};
use crate::codeintel::blast::{
    CodeintelBlastFile, CodeintelBlastModule, CodeintelBlastPayload, CodeintelBlastScope,
    CodeintelBlastTest,
};
use crate::codeintel::CodeintelResponse;
use crate::engine::best_of_n::{CiVerdictSummary, DiffMetrics};
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn make_payload(
    files: &[&str],
    modules: &[&str],
    tests: &[&str],
    complete: bool,
    refusals: &[&str],
) -> CodeintelBlastPayload {
    CodeintelBlastPayload {
        response: CodeintelResponse::ok(Vec::new(), 0, 0, false),
        change: "src/lib.rs".into(),
        complete,
        seeds: Vec::new(),
        unattributed: Vec::new(),
        impacted: Vec::new(),
        files: files
            .iter()
            .enumerate()
            .map(|(i, p)| CodeintelBlastFile {
                path: (*p).into(),
                symbols: 1,
                nearest_distance: if i == 0 { 0 } else { 1 },
                changed: i == 0,
            })
            .collect(),
        modules: modules
            .iter()
            .map(|m| CodeintelBlastModule {
                path: (*m).into(),
                files: 1,
                symbols: 1,
                nearest_distance: 0,
                changed: true,
                test_signal: if tests.is_empty() {
                    "none".into()
                } else {
                    "changed".into()
                },
            })
            .collect(),
        affected_tests: tests
            .iter()
            .map(|t| CodeintelBlastTest {
                path: (*t).into(),
                distance: 1,
            })
            .collect(),
        owners: Vec::new(),
        scope: Some(CodeintelBlastScope {
            indexed_head: "deadbeef".into(),
            change: "src/lib.rs".into(),
            changed_files_count: 1,
            seed_count: 1,
            unattributed_count: 0,
            refusals: refusals.iter().map(|r| (*r).into()).collect(),
        }),
    }
}

fn make_attempt(
    tier: ModelTier,
    label: &str,
    passed: bool,
    tokens: u64,
    wall_s: f64,
    cost: f64,
) -> AttemptMetrics {
    AttemptMetrics {
        tier,
        lane_label: label.into(),
        prompt_tokens: tokens,
        output_tokens: tokens / 5,
        wall_s,
        cost_usd: cost,
        steps: 8,
        tool_errors: if passed { 0 } else { 1 },
        ci: Some(CiVerdictSummary {
            passed: if passed { 3 } else { 2 },
            failed: if passed { 0 } else { 1 },
            skipped: 0,
            all_passed: passed,
            duration_ms: 500,
            summary: if passed {
                "3 passed (0 failed)".into()
            } else {
                "1 failed, 2 passed".into()
            },
        }),
        diff: DiffMetrics {
            files_changed: 1,
            insertions: 12,
            deletions: 4,
        },
    }
}

#[test]
fn runtime_env_gate_requires_exact_one() {
    assert!(!is_enabled_from_value(None));
    assert!(!is_enabled_from_value(Some("")));
    assert!(!is_enabled_from_value(Some("0")));
    assert!(!is_enabled_from_value(Some("false")));
    assert!(!is_enabled_from_value(Some("true")));
    assert!(is_enabled_from_value(Some("1")));
    assert!(is_enabled_from_value(Some(" 1 ")));
}

#[test]
fn plan_task_dispatch_stays_disabled_when_env_unset_or_zero() {
    let _guard = ENV_LOCK.lock().unwrap();
    let prev = std::env::var(RESEARCH_TASK_ROUTER_ENV).ok();

    std::env::remove_var(RESEARCH_TASK_ROUTER_ENV);
    let thresholds = RoutingThresholds::default();
    let (features_unset, decision_unset) =
        plan_task_dispatch("/nonexistent", &["src/lib.rs".into()], None, &thresholds);
    assert!(!decision_unset.enabled);
    assert_eq!(decision_unset.initial_tier, ModelTier::Frontier);
    assert_eq!(decision_unset.fanout_width, 1);
    assert_eq!(features_unset.devmap_invocations, 0);

    std::env::set_var(RESEARCH_TASK_ROUTER_ENV, "0");
    let (features_zero, decision_zero) =
        plan_task_dispatch("/nonexistent", &["src/lib.rs".into()], None, &thresholds);
    assert!(!decision_zero.enabled);
    assert_eq!(decision_zero.initial_tier, ModelTier::Frontier);
    assert_eq!(decision_zero.fanout_width, 1);
    assert_eq!(features_zero.devmap_invocations, 0);

    match prev {
        Some(v) => std::env::set_var(RESEARCH_TASK_ROUTER_ENV, v),
        None => std::env::remove_var(RESEARCH_TASK_ROUTER_ENV),
    }
}

#[test]
fn blast_feature_extraction_aggregates_files_modules_tests_and_refusals() {
    let p1 = make_payload(
        &["src/a.rs", "src/shared.rs"],
        &["src"],
        &["tests/a_test.rs"],
        true,
        &[],
    );
    let p2 = make_payload(
        &["src/b.rs", "src/shared.rs"],
        &["src", "src/sub"],
        &["tests/a_test.rs", "tests/b_test.rs"],
        true,
        &[],
    );
    let features =
        aggregate_blast_payloads(&[p1, p2], vec!["src/a.rs".into(), "src/b.rs".into()], 12);
    assert!(features.is_trustworthy());
    assert_eq!(features.impacted_files, 3);
    assert_eq!(features.impacted_modules, 2);
    assert_eq!(features.affected_tests, 2);
    assert_eq!(features.devmap_invocations, 2);
    assert!(features.refusals.is_empty());
}

#[test]
fn missing_devmap_or_incomplete_walk_fails_safe_to_frontier_n1() {
    let thresholds = RoutingThresholds::default();

    // Real blast_report against a nonexistent repo -> unavailable -> fail-safe.
    let missing = extract_blast_features("/nonexistent-waylode-repo", &["src/lib.rs".into()], None);
    assert!(!missing.available);
    assert!(!missing.complete);
    assert!(!missing.refusals.is_empty());
    let d_missing = decide_route(&missing, &thresholds, true);
    assert!(d_missing.enabled);
    assert!(d_missing.fail_safe_fallback);
    assert_eq!(d_missing.initial_tier, ModelTier::Frontier);
    assert_eq!(d_missing.fanout_width, 1);
    assert!(!d_missing.allow_verifier_escalation);

    // Complete == false with scope refusals -> fail-safe.
    let incomplete_payload = make_payload(
        &["src/a.rs"],
        &["src"],
        &["tests/a_test.rs"],
        false,
        &["walk capped at depth 3"],
    );
    let incomplete = aggregate_blast_payloads(&[incomplete_payload], vec!["src/a.rs".into()], 5);
    assert!(!incomplete.is_trustworthy());
    let d_inc = decide_route(&incomplete, &thresholds, true);
    assert!(d_inc.fail_safe_fallback);
    assert_eq!(d_inc.initial_tier, ModelTier::Frontier);
    assert_eq!(d_inc.fanout_width, 1);
}

#[test]
fn low_blast_test_covered_routes_cheap_and_escalates_at_most_once_on_ci_failure() {
    let thresholds = RoutingThresholds::default();
    let low_blast = BlastFeatures {
        target_paths: vec!["src/util.rs".into()],
        impacted_files: 2,
        impacted_modules: 1,
        affected_tests: 2,
        available: true,
        complete: true,
        refusals: Vec::new(),
        unattributed_count: 0,
        max_distance: 1,
        devmap_invocations: 1,
        extraction_wall_ms: 15,
    };
    let decision = decide_route(&low_blast, &thresholds, true);
    assert_eq!(decision.initial_tier, ModelTier::Cheap);
    assert_eq!(decision.fanout_width, 1);
    assert!(decision.allow_verifier_escalation);

    // Case 1: Cheap passes ci_local -> no escalation, zero frontier spend.
    let mut pass_calls = 0usize;
    let pass_out = execute_cascade(&decision, 0.02, |tier, label, _| {
        pass_calls += 1;
        assert_eq!(tier, ModelTier::Cheap);
        make_attempt(tier, label, true, 5_000, 12.0, 0.01)
    });
    assert_eq!(pass_calls, 1);
    assert!(pass_out.passed);
    assert!(!pass_out.escalated);
    assert_eq!(pass_out.escalation_count, 0);
    assert_eq!(pass_out.final_tier, ModelTier::Cheap);

    // Case 2: Cheap fails ci_local, frontier also fails -> capped at 1 escalation step!
    let mut fail_calls = 0usize;
    let fail_out = execute_cascade(&decision, 0.02, |tier, label, idx| {
        fail_calls += 1;
        if idx == 0 {
            assert_eq!(tier, ModelTier::Cheap);
            make_attempt(tier, label, false, 5_000, 12.0, 0.01)
        } else {
            assert_eq!(tier, ModelTier::Frontier);
            make_attempt(tier, label, false, 18_000, 30.0, 0.35)
        }
    });
    assert_eq!(fail_calls, 2);
    assert!(!fail_out.passed);
    assert!(fail_out.escalated);
    assert_eq!(fail_out.escalation_count, MAX_ESCALATION_STEPS);
    assert_eq!(fail_out.final_tier, ModelTier::Frontier);
}

#[test]
fn selective_best_of_n_triggers_on_high_blast_and_scores_with_ci_local() {
    let thresholds = RoutingThresholds::default();

    let n2_features = BlastFeatures {
        target_paths: vec!["src/a.rs".into(), "src/b.rs".into()],
        impacted_files: 9,
        impacted_modules: 3,
        affected_tests: 2,
        available: true,
        complete: true,
        refusals: Vec::new(),
        unattributed_count: 0,
        max_distance: 2,
        devmap_invocations: 2,
        extraction_wall_ms: 25,
    };
    let d2 = decide_route(&n2_features, &thresholds, true);
    assert_eq!(d2.initial_tier, ModelTier::Frontier);
    assert_eq!(d2.fanout_width, 2);
    assert_eq!(d2.candidate_specs.len(), 2);

    let out = execute_cascade(&d2, 0.03, |tier, label, idx| {
        assert_eq!(tier, ModelTier::Frontier);
        // Lane 0 fails CI, lane 1 passes CI -> lane 1 must win via score_candidate.
        make_attempt(tier, label, idx == 1, 20_000, 40.0 + idx as f64, 0.45)
    });
    assert!(out.passed);
    assert_eq!(out.winning_lane, "frontier-secondary");
    assert_eq!(out.candidate_scores.len(), 2);
    assert!(
        out.candidate_scores[1].score.composite_score
            > out.candidate_scores[0].score.composite_score
    );

    // Wide blast (12+ files or 4+ modules) -> N=3.
    let n3_features = BlastFeatures {
        impacted_files: 13,
        impacted_modules: 4,
        ..n2_features
    };
    let d3 = decide_route(&n3_features, &thresholds, true);
    assert_eq!(d3.fanout_width, 3);
    assert_eq!(d3.candidate_specs.len(), 3);
}

#[test]
fn offline_replay_harness_meets_task_count_and_emits_valid_summaries() {
    let tasks = study003_manvibench_tasks();
    assert!(
        tasks.len() >= 20,
        "expected >= 20 real tasks, got {}",
        tasks.len()
    );

    let thresholds = RoutingThresholds::default();
    let mut exec = OfflineReplayExecutor::new(tasks.clone());
    let (rows_by_arm, aggregates) = run_paired_evaluation(&tasks, 5, &thresholds, &mut exec);
    assert_eq!(rows_by_arm.len(), 5);
    assert_eq!(aggregates.len(), 5);

    let frontier = aggregates
        .iter()
        .find(|a| a.arm == BenchmarkArm::AlwaysFrontier.as_str())
        .unwrap();
    let router = aggregates
        .iter()
        .find(|a| a.arm == BenchmarkArm::VerifierCascadeRouter.as_str())
        .unwrap();

    // Median token reduction >= 30% vs always-frontier.
    let median_reduction = 1.0 - (router.median_tokens / frontier.median_tokens);
    assert!(
        median_reduction >= 0.30,
        "expected >= 30% median token reduction, got {:.1}%",
        median_reduction * 100.0
    );
    // Pass rate within 2 percentage points of always-frontier.
    assert!(
        router.pass_rate_pct >= frontier.pass_rate_pct - 2.0,
        "router pass rate {:.2}% dropped >2pp below frontier {:.2}%",
        router.pass_rate_pct,
        frontier.pass_rate_pct
    );

    // Control arm must have zero DevMap invocations; router must have > 0.
    assert!(rows_by_arm[&BenchmarkArm::AlwaysFrontier]
        .iter()
        .all(|r| r.devmap_invocations == 0));
    assert!(rows_by_arm[&BenchmarkArm::VerifierCascadeRouter]
        .iter()
        .all(|r| r.devmap_invocations > 0));

    let tmp_dir = std::env::temp_dir().join("waylode_study003_unit_test_summaries");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let (written, _) = write_study003_summaries(&tmp_dir).unwrap();
    assert_eq!(written.len(), 8);
    for path in &written {
        assert!(path.is_file(), "missing summary.json at {}", path.display());
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
