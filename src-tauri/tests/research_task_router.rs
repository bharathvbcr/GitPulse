//! Headless-compatible integration tests for Study 003 (`research-task-router`).
//!
//! Waylode's `--lib` unit test target requires the `gui` feature (see
//! `scripts/check-headless-tests.mjs`), so this integration test target allows
//! `cargo test --no-default-features --features research-task-router --test research_task_router`
//! to verify all Study 003 contracts without pulling Tauri/GTK into the graph.

use std::sync::Mutex;
use waylode_lib::codeintel::blast::{
    CodeintelBlastFile, CodeintelBlastModule, CodeintelBlastPayload, CodeintelBlastScope,
    CodeintelBlastTest,
};
use waylode_lib::codeintel::CodeintelResponse;
use waylode_lib::engine::best_of_n::{CiVerdictSummary, DiffMetrics};
use waylode_lib::research_task_router::cascade::{
    execute_cascade, AttemptMetrics, MAX_ESCALATION_STEPS,
};
use waylode_lib::research_task_router::features::{
    aggregate_blast_payloads, extract_blast_features, BlastFeatures,
};
use waylode_lib::research_task_router::harness::{
    run_paired_evaluation, study003_manvibench_tasks, write_study003_summaries, BenchmarkArm,
    OfflineReplayExecutor,
};
use waylode_lib::research_task_router::policy::{decide_route, ModelTier, RoutingThresholds};
use waylode_lib::research_task_router::{
    is_enabled_from_value, plan_task_dispatch, RESEARCH_TASK_ROUTER_ENV,
};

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
fn runtime_env_gate_disables_routing_when_unset_or_zero() {
    assert!(!is_enabled_from_value(None));
    assert!(!is_enabled_from_value(Some("0")));
    assert!(!is_enabled_from_value(Some("")));
    assert!(is_enabled_from_value(Some("1")));

    let _guard = ENV_LOCK.lock().unwrap();
    let prev = std::env::var(RESEARCH_TASK_ROUTER_ENV).ok();

    std::env::remove_var(RESEARCH_TASK_ROUTER_ENV);
    let thresholds = RoutingThresholds::default();
    let (f_unset, d_unset) =
        plan_task_dispatch("/nonexistent", &["src/lib.rs".into()], None, &thresholds);
    assert!(!d_unset.enabled);
    assert_eq!(d_unset.initial_tier, ModelTier::Frontier);
    assert_eq!(d_unset.fanout_width, 1);
    assert_eq!(f_unset.devmap_invocations, 0);

    std::env::set_var(RESEARCH_TASK_ROUTER_ENV, "0");
    let (f_zero, d_zero) =
        plan_task_dispatch("/nonexistent", &["src/lib.rs".into()], None, &thresholds);
    assert!(!d_zero.enabled);
    assert_eq!(d_zero.initial_tier, ModelTier::Frontier);
    assert_eq!(d_zero.fanout_width, 1);
    assert_eq!(f_zero.devmap_invocations, 0);

    match prev {
        Some(v) => std::env::set_var(RESEARCH_TASK_ROUTER_ENV, v),
        None => std::env::remove_var(RESEARCH_TASK_ROUTER_ENV),
    }
}

#[test]
fn devmap_blast_feature_extraction_and_failsafe_handling() {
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
        aggregate_blast_payloads(&[p1, p2], vec!["src/a.rs".into(), "src/b.rs".into()], 10);
    assert!(features.is_trustworthy());
    assert_eq!(features.impacted_files, 3);
    assert_eq!(features.impacted_modules, 2);
    assert_eq!(features.affected_tests, 2);

    let thresholds = RoutingThresholds::default();
    let missing =
        extract_blast_features("/nonexistent-repo-study003", &["src/lib.rs".into()], None);
    assert!(!missing.available);
    assert!(!missing.complete);
    let d_missing = decide_route(&missing, &thresholds, true);
    assert!(d_missing.fail_safe_fallback);
    assert_eq!(d_missing.initial_tier, ModelTier::Frontier);
    assert_eq!(d_missing.fanout_width, 1);

    let refused_payload = make_payload(
        &["src/a.rs"],
        &["src"],
        &["tests/a_test.rs"],
        false,
        &["walk incomplete"],
    );
    let incomplete = aggregate_blast_payloads(&[refused_payload], vec!["src/a.rs".into()], 5);
    let d_inc = decide_route(&incomplete, &thresholds, true);
    assert!(d_inc.fail_safe_fallback);
    assert_eq!(d_inc.initial_tier, ModelTier::Frontier);
    assert_eq!(d_inc.fanout_width, 1);
}

#[test]
fn cheap_first_cascade_and_selective_best_of_n_gating() {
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

    // Cheap passes -> 1 call, no escalation.
    let pass_out = execute_cascade(&decision, 0.01, |tier, label, _| {
        make_attempt(tier, label, true, 5_000, 12.0, 0.01)
    });
    assert!(pass_out.passed);
    assert!(!pass_out.escalated);
    assert_eq!(pass_out.attempts.len(), 1);

    // Cheap fails -> escalates at most once.
    let fail_out = execute_cascade(&decision, 0.01, |tier, label, _| {
        make_attempt(tier, label, false, 10_000, 20.0, 0.10)
    });
    assert!(!fail_out.passed);
    assert!(fail_out.escalated);
    assert_eq!(fail_out.escalation_count, MAX_ESCALATION_STEPS);
    assert_eq!(fail_out.attempts.len(), 2);

    // High blast -> selective Best-of-N (N=2..3).
    let high_blast = BlastFeatures {
        impacted_files: 9,
        impacted_modules: 3,
        ..low_blast.clone()
    };
    let d2 = decide_route(&high_blast, &thresholds, true);
    assert_eq!(d2.fanout_width, 2);
    assert_eq!(d2.candidate_specs.len(), 2);

    let bon_out = execute_cascade(&d2, 0.02, |tier, label, idx| {
        make_attempt(tier, label, idx == 1, 20_000, 40.0, 0.40)
    });
    assert!(bon_out.passed);
    assert_eq!(bon_out.winning_lane, "frontier-secondary");

    let wide_blast = BlastFeatures {
        impacted_files: 13,
        impacted_modules: 4,
        ..low_blast
    };
    let d3 = decide_route(&wide_blast, &thresholds, true);
    assert_eq!(d3.fanout_width, 3);
    assert_eq!(d3.candidate_specs.len(), 3);
}

#[test]
fn study003_offline_replay_harness_writes_compare_compatible_summaries() {
    let tasks = study003_manvibench_tasks();
    assert!(tasks.len() >= 20);
    let thresholds = RoutingThresholds::default();
    let mut exec = OfflineReplayExecutor::new(tasks.clone());
    let (rows_by_arm, aggregates) = run_paired_evaluation(&tasks, 5, &thresholds, &mut exec);
    assert_eq!(rows_by_arm.len(), 5);

    let frontier = aggregates
        .iter()
        .find(|a| a.arm == BenchmarkArm::AlwaysFrontier.as_str())
        .unwrap();
    let router = aggregates
        .iter()
        .find(|a| a.arm == BenchmarkArm::VerifierCascadeRouter.as_str())
        .unwrap();
    assert!(1.0 - (router.median_tokens / frontier.median_tokens) >= 0.30);
    assert!(router.pass_rate_pct >= frontier.pass_rate_pct - 2.0);

    let out_dir = std::env::temp_dir().join("waylode_study003_it_summaries");
    let _ = std::fs::remove_dir_all(&out_dir);
    let (written, _) = write_study003_summaries(&out_dir).unwrap();
    assert_eq!(written.len(), 8);
    let _ = std::fs::remove_dir_all(&out_dir);
}
