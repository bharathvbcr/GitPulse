// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-compatible integration tests for Study 007 (`research-patch-fusion`).
//!
//! Runs with `cargo test --no-default-features --features research-patch-fusion --test research_patch_fusion`.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use waylode_lib::ci_local::{CiLocalReport, CiStepResult, CiTestScope};
use waylode_lib::engine::best_of_n::{
    BestOfNCandidateSpec, BestOfNCoordinator, CandidateMetrics, CiVerdictSummary, DiffMetrics,
    FusionMaterializationPath,
};
use waylode_lib::engine::research_patch_fusion::{
    apply_atoms_to_content, extract_test_atoms, fuse_candidates,
    materialize_fused_atoms_quarantined, merge_candidates_quarantined, parse_unified_diff,
    require_runtime_flag, require_runtime_flag_value, run_cross_verification,
    run_distinguishing_comparison, CandidateEvidence, CandidatePatch, DistinguishingTest,
    FusionConfig, FusionError, FusionOutcome, ScratchWorktreeGuard, TrustPolicy, ENV_FLAG,
};
use waylode_lib::procguard::LockedSpawn;

/// Runs `f` with the Study 007 flag set, through the environment owner so the
/// change is serialized with every other test's and restored afterwards.
fn with_env_enabled<F: FnOnce()>(f: F) {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _flag = common::env::bind_env(&serial).set(ENV_FLAG, "1");
    f();
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_temp_repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "Waylode Test"]);
    git(dir.path(), &["config", "user.email", "test@waylode.dev"]);
    dir
}

fn metrics_with_ci(all_passed: bool, failed: usize, churn: usize) -> CandidateMetrics {
    CandidateMetrics {
        ci: Some(CiVerdictSummary {
            own_checks: None,
            all_passed,
            narrowed: false,
            passed: usize::from(all_passed),
            failed,
            skipped: 0,
            duration_ms: 100,
            summary: if all_passed {
                "passed".to_string()
            } else {
                "failed".to_string()
            },
        }),
        diff: DiffMetrics {
            files_changed: 1,
            insertions: churn,
            deletions: 0,
        },
        dirty_files: 0,
        dirty_unknown: false,
        duration_ms: 1000,
        cost_usd: 0.01,
    }
}

#[test]
fn env_flag_gating_blocks_when_unset_and_allows_when_one() {
    assert_eq!(
        require_runtime_flag_value(None),
        Err(FusionError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert!(require_runtime_flag_value(Some("0")).is_err());
    assert!(require_runtime_flag_value(Some("1")).is_ok());

    let serial = common::env::env_serial();
    {
        let _unset = common::env::bind_env(&serial).remove(ENV_FLAG);
        assert!(matches!(
            require_runtime_flag(),
            Err(FusionError::RuntimeFlagDisabled { .. })
        ));
    }
    let _set = common::env::bind_env(&serial).set(ENV_FLAG, "1");
    assert!(require_runtime_flag().is_ok());
}

#[test]
fn edit_atom_parsing_and_deterministic_consensus_and_conflict_pruning() {
    with_env_enabled(|| {
        let base_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let diff_a = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,3 +1,3 @@
 fn alpha() -> i32 {
-    1
+    10
 }
";
        let diff_b = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -5,3 +5,3 @@
 fn beta() -> i32 {
-    2
+    20
 }
diff --git a/tests/math_test.rs b/tests/math_test.rs
new file mode 100644
--- /dev/null
+++ b/tests/math_test.rs
@@ -0,0 +1,2 @@
+#[test]
+fn checks_both() {}
";
        let diff_bad = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,3 +1,3 @@
 fn alpha() -> i32 {
-    1
+    999
 }
";

        let atoms_b = parse_unified_diff(diff_b).expect("parse b");
        assert_eq!(atoms_b.len(), 2);
        assert_eq!(extract_test_atoms(&atoms_b).len(), 1);

        let cand_a = CandidatePatch::from_diff(
            "cand-a",
            base_oid,
            None,
            diff_a,
            metrics_with_ci(true, 0, 2),
        )
        .expect("cand a");
        let cand_b = CandidatePatch::from_diff(
            "cand-b",
            base_oid,
            None,
            diff_b,
            metrics_with_ci(true, 0, 4),
        )
        .expect("cand b");
        let cand_bad = CandidatePatch::from_diff(
            "cand-bad",
            base_oid,
            None,
            diff_bad,
            metrics_with_ci(false, 2, 2),
        )
        .expect("cand bad");

        let mut evidence = BTreeMap::new();
        evidence.insert(
            "cand-a".to_string(),
            CandidateEvidence {
                base_tests_passed: Some(true),
                cross_verify_score: 3.0,
                peer_tests_passed: 1,
                distinguishing_passed: 0,
            },
        );
        evidence.insert(
            "cand-b".to_string(),
            CandidateEvidence {
                base_tests_passed: Some(true),
                cross_verify_score: 3.0,
                peer_tests_passed: 1,
                distinguishing_passed: 0,
            },
        );
        evidence.insert(
            "cand-bad".to_string(),
            CandidateEvidence {
                base_tests_passed: Some(false),
                cross_verify_score: 0.0,
                peer_tests_passed: 0,
                distinguishing_passed: 0,
            },
        );

        let decision = fuse_candidates(
            &[cand_a.clone(), cand_b.clone(), cand_bad.clone()],
            &evidence,
            &FusionConfig::default(),
        )
        .expect("fuse");
        let decision_reordered = fuse_candidates(
            &[cand_bad, cand_b, cand_a],
            &evidence,
            &FusionConfig::default(),
        )
        .expect("fuse reordered");
        assert_eq!(decision.plan.outcome, FusionOutcome::Fused);
        assert_eq!(decision.plan.selected_atoms.len(), 3);
        assert_eq!(decision.plan.pruned_atoms, 1);
        assert_eq!(
            decision.plan.selected_atoms,
            decision_reordered.plan.selected_atoms
        );

        // Unverified exact tie must fall back deterministically to the single winner.
        let tie_a =
            CandidatePatch::from_diff("tie-1", base_oid, None, diff_a, CandidateMetrics::default())
                .expect("tie a");
        let tie_b = CandidatePatch::from_diff(
            "tie-2",
            base_oid,
            None,
            diff_bad,
            CandidateMetrics::default(),
        )
        .expect("tie b");
        let tie_decision =
            fuse_candidates(&[tie_a, tie_b], &BTreeMap::new(), &FusionConfig::default())
                .expect("tie fallback");
        assert!(matches!(
            tie_decision.plan.outcome,
            FusionOutcome::FallbackToSingle {
                ref winner_candidate_id,
                ..
            } if winner_candidate_id == "tie-1"
        ));
        assert_eq!(tie_decision.plan.conflict_paths, vec!["src/math.rs"]);

        let base_math = "fn alpha() -> i32 {\n    1\n}\n\nfn beta() -> i32 {\n    2\n}\n";
        let reconstructed = apply_atoms_to_content(
            "src/math.rs",
            Some(base_math),
            decision.selected_by_path.get("src/math.rs").expect("math"),
        )
        .expect("apply")
        .expect("present");
        assert_eq!(
            reconstructed,
            "fn alpha() -> i32 {\n    10\n}\n\nfn beta() -> i32 {\n    20\n}\n"
        );
    });
}

#[test]
fn quarantined_materialization_and_cross_verify_and_distinguish() {
    with_env_enabled(|| {
        let dir = init_temp_repo();
        let repo = dir.path();

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
        std::fs::create_dir_all(repo.join("tests")).expect("mkdir tests");
        std::fs::write(repo.join("src/a.txt"), "base-a\n").expect("a");
        std::fs::write(repo.join("src/b.txt"), "base-b\n").expect("b");
        std::fs::write(repo.join("tests/spec.txt"), "base-test\n").expect("test");
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "base"]);
        let base_oid = git(repo, &["rev-parse", "HEAD"]);

        git(repo, &["checkout", "-b", "cand-a"]);
        std::fs::write(repo.join("src/a.txt"), "fixed-a\n").expect("fix a");
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "cand a"]);
        let oid_a = git(repo, &["rev-parse", "HEAD"]);
        let diff_a = git(repo, &["diff", &base_oid, &oid_a]);

        git(repo, &["checkout", "-b", "cand-b", &base_oid]);
        std::fs::write(repo.join("src/b.txt"), "fixed-b\n").expect("fix b");
        std::fs::write(repo.join("tests/spec.txt"), "require-both\n").expect("peer test");
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "cand b"]);
        let oid_b = git(repo, &["rev-parse", "HEAD"]);
        let diff_b = git(repo, &["diff", &base_oid, &oid_b]);

        git(repo, &["checkout", "main"]);

        let merged = merge_candidates_quarantined(
            repo,
            &base_oid,
            &[oid_a.clone(), oid_b.clone()],
            Duration::from_secs(10),
        )
        .expect("quarantined merge");
        assert!(merged.clean);

        let cand_a = CandidatePatch::from_diff(
            "cand-a",
            &base_oid,
            Some(oid_a.clone()),
            diff_a,
            CandidateMetrics::default(),
        )
        .expect("cand a");
        let cand_b = CandidatePatch::from_diff(
            "cand-b",
            &base_oid,
            Some(oid_b.clone()),
            diff_b,
            CandidateMetrics::default(),
        )
        .expect("cand b");

        let decision = fuse_candidates(
            &[cand_a.clone(), cand_b.clone()],
            &BTreeMap::new(),
            &FusionConfig::default(),
        )
        .expect("fuse");
        let fused_mat =
            materialize_fused_atoms_quarantined(repo, &base_oid, &decision.selected_by_path)
                .expect("materialize");
        assert_eq!(Some(fused_mat.tree_oid.clone()), merged.tree_oid);

        let solutions = vec![
            ("cand-a".to_string(), oid_a.clone(), None),
            ("cand-b".to_string(), oid_b.clone(), None),
            (
                "fused".to_string(),
                fused_mat.tree_oid.clone(),
                Some(fused_mat.quarantine_dir().to_path_buf()),
            ),
        ];

        // Untrusted repo must fail closed.
        let mut noop = |_p: &Path, _id: &str| Ok(());
        assert!(matches!(
            run_cross_verification(
                repo,
                TrustPolicy::default(),
                &[cand_a.clone(), cand_b.clone()],
                &solutions,
                &mut noop,
            ),
            Err(FusionError::UntrustedRepository(_))
        ));

        let trust = TrustPolicy {
            explicitly_trusted: true,
            allow_test_execution: true,
        };
        let mut verifier = |worktree: &Path, _label: &str| -> Result<(), String> {
            let a = std::fs::read_to_string(worktree.join("src/a.txt")).unwrap_or_default();
            let b = std::fs::read_to_string(worktree.join("src/b.txt")).unwrap_or_default();
            let spec = std::fs::read_to_string(worktree.join("tests/spec.txt")).unwrap_or_default();
            if spec.contains("require-both") {
                if a.contains("fixed-a") && b.contains("fixed-b") {
                    Ok(())
                } else {
                    Err("missing complementary fix".to_string())
                }
            } else {
                Ok(())
            }
        };

        let matrix =
            run_cross_verification(repo, trust, &[cand_a, cand_b], &solutions, &mut verifier)
                .expect("cross verify");
        assert_eq!(matrix.top_ranked_solution_id.as_deref(), Some("fused"));

        let dist = run_distinguishing_comparison(
            repo,
            trust,
            &[
                ("cand-a".to_string(), oid_a, None),
                (
                    "fused".to_string(),
                    fused_mat.tree_oid.clone(),
                    Some(fused_mat.quarantine_dir().to_path_buf()),
                ),
            ],
            &[DistinguishingTest {
                id: "both-fixed".to_string(),
                description: "requires both fixes".to_string(),
                test_atoms: Vec::new(),
            }],
            &mut |worktree: &Path, _label: &str| {
                let a = std::fs::read_to_string(worktree.join("src/a.txt")).unwrap_or_default();
                let b = std::fs::read_to_string(worktree.join("src/b.txt")).unwrap_or_default();
                if a.contains("fixed-a") && b.contains("fixed-b") {
                    Ok(())
                } else {
                    Err("incomplete".to_string())
                }
            },
        )
        .expect("distinguish");
        assert!(dist.tie_broken);
        assert_eq!(dist.winner_id.as_deref(), Some("fused"));

        let scratch_path = {
            let g = ScratchWorktreeGuard::checkout(repo, &base_oid, None).expect("scratch");
            assert!(g.path().join("src/a.txt").is_file());
            g.path().to_path_buf()
        };
        assert!(!scratch_path.exists());
    });
}

fn ci_report_stub(passed: usize, failed: usize) -> CiLocalReport {
    CiLocalReport {
        steps: vec![CiStepResult {
            name: "test".into(),
            command: "cargo test".into(),
            status: if failed == 0 { "passed" } else { "failed" }.into(),
            detail: String::new(),
            duration_ms: 50,
        }],
        passed,
        failed,
        skipped: 0,
        total_duration_ms: 50,
        recorded_commit: String::new(),
        not_recorded_reason: String::new(),
        signal_error: String::new(),
        test_scope: CiTestScope::default(),
    }
}

#[test]
fn race_fusion_hook_refuses_without_runtime_flag_and_fast_paths_clean_commits() {
    let dir = init_temp_repo();
    let repo = dir.path();
    common::trust_repo(repo);
    let repo_str = repo.to_string_lossy().into_owned();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/a.txt"), "alpha\n").unwrap();
    std::fs::write(repo.join("src/b.txt"), "beta\n").unwrap();
    git(repo, &["add", "."]);
    git(
        repo,
        &["-c", "commit.gpgsign=false", "commit", "-m", "base"],
    );

    let coordinator = BestOfNCoordinator::new();
    let race = coordinator
        .create_race(
            &repo_str,
            "Study 007b fast path",
            "Fix alpha and beta independently",
            &[
                BestOfNCandidateSpec {
                    label: "Claude".into(),
                    provider: "claude".into(),
                    model: None,
                },
                BestOfNCandidateSpec {
                    label: "Codex".into(),
                    provider: "codex".into(),
                    model: None,
                },
            ],
            None,
        )
        .expect("create race");

    // Candidate 1 modifies src/a.txt; Candidate 2 modifies src/b.txt (non-conflicting).
    let wt1 = Path::new(&race.candidates[0].worktree_path);
    std::fs::write(wt1.join("src/a.txt"), "alpha-fixed\n").unwrap();
    git(wt1, &["add", "."]);
    git(
        wt1,
        &["-c", "commit.gpgsign=false", "commit", "-m", "fix a"],
    );

    let wt2 = Path::new(&race.candidates[1].worktree_path);
    std::fs::write(wt2.join("src/b.txt"), "beta-fixed\n").unwrap();
    git(wt2, &["add", "."]);
    git(
        wt2,
        &["-c", "commit.gpgsign=false", "commit", "-m", "fix b"],
    );

    let head_before = git(repo, &["rev-parse", "HEAD"]);
    let status_before = git(repo, &["status", "--porcelain"]);
    let refs_before = git(repo, &["show-ref"]);

    // 1. Without WAYLODE_RESEARCH_PATCH_FUSION=1, evaluation must be refused.
    {
        let serial = common::env::env_serial();
        let _unset = common::env::bind_env(&serial).remove(ENV_FLAG);
        let refused =
            coordinator.evaluate_race_fusion(&race.id, &FusionConfig::default(), None, None);
        assert!(
            refused.is_err(),
            "fusion must refuse when runtime flag is unset"
        );
    }

    // 2. With WAYLODE_RESEARCH_PATCH_FUSION=1, non-conflicting candidates must take
    //    the ObjectQuarantine::open_stream fast path without atom-level index synthesis.
    with_env_enabled(|| {
        let trust = TrustPolicy {
            explicitly_trusted: true,
            allow_test_execution: true,
        };
        let mut verifier_calls = 0usize;
        let mut verifier = |worktree: &Path, _label: &str| -> Result<(), String> {
            verifier_calls += 1;
            let a = std::fs::read_to_string(worktree.join("src/a.txt")).unwrap_or_default();
            let b = std::fs::read_to_string(worktree.join("src/b.txt")).unwrap_or_default();
            if a.contains("alpha-fixed") && b.contains("beta-fixed") {
                Ok(())
            } else {
                Err("missing one fix".to_string())
            }
        };

        let eval = coordinator
            .evaluate_race_fusion(
                &race.id,
                &FusionConfig::default(),
                Some(trust),
                Some(&mut verifier),
            )
            .expect("fast-path fusion evaluation");

        assert_eq!(
            eval.materialization_path,
            FusionMaterializationPath::MergeTreeStreamFastPath
        );
        assert!(
            eval.ecf_plan.is_none(),
            "fast path must not invoke ECF atom synthesis"
        );
        assert!(eval.merge_tree_conflict_paths.is_empty());
        assert_eq!(eval.merge_tree_steps, 1);
        assert!(eval.fused_tree_oid.is_some());
        assert!(eval.fused_differs_from_top_single);
        // Fused tree differs from top single candidate -> triggers cross-verification.
        assert!(eval.cross_verification_triggered);
        assert!(verifier_calls > 0);
        assert_eq!(
            eval.cross_verification
                .as_ref()
                .and_then(|m| m.top_ranked_solution_id.as_deref()),
            Some("fused")
        );
    });

    // Main repository HEAD, refs, and working tree must remain untouched.
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(repo, &["status", "--porcelain"]), status_before);
    assert_eq!(git(repo, &["show-ref"]), refs_before);
}

#[test]
fn race_fusion_falls_back_to_ecf_on_conflict_and_gates_cross_verification() {
    let dir = init_temp_repo();
    let repo = dir.path();
    common::trust_repo(repo);
    let repo_str = repo.to_string_lossy().into_owned();
    std::fs::write(repo.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(repo, &["add", "."]);
    git(
        repo,
        &["-c", "commit.gpgsign=false", "commit", "-m", "base"],
    );

    let coordinator = BestOfNCoordinator::new();
    let race = coordinator
        .create_race(
            &repo_str,
            "Study 007b ECF fallback",
            "Fix v()",
            &[
                BestOfNCandidateSpec {
                    label: "Passing".into(),
                    provider: "claude".into(),
                    model: None,
                },
                BestOfNCandidateSpec {
                    label: "Failing".into(),
                    provider: "codex".into(),
                    model: None,
                },
            ],
            None,
        )
        .expect("create race");

    // Both candidates edit the exact same line -> merge-tree conflict.
    let wt1 = Path::new(&race.candidates[0].worktree_path);
    std::fs::write(wt1.join("lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
    git(wt1, &["add", "."]);
    git(wt1, &["-c", "commit.gpgsign=false", "commit", "-m", "good"]);

    let wt2 = Path::new(&race.candidates[1].worktree_path);
    std::fs::write(wt2.join("lib.rs"), "pub fn v() -> i32 { 999 }\n").unwrap();
    git(wt2, &["add", "."]);
    git(wt2, &["-c", "commit.gpgsign=false", "commit", "-m", "bad"]);

    // Only cand-1 passes base CI; cand-2 fails base CI.
    coordinator
        .record_candidate_verification(&race.id, "cand-1", &ci_report_stub(3, 0), None)
        .unwrap();
    coordinator
        .record_candidate_verification(&race.id, "cand-2", &ci_report_stub(1, 2), None)
        .unwrap();

    with_env_enabled(|| {
        let trust = TrustPolicy {
            explicitly_trusted: true,
            allow_test_execution: true,
        };
        let mut verifier_calls = 0usize;
        let mut verifier = |_worktree: &Path, _label: &str| -> Result<(), String> {
            verifier_calls += 1;
            Ok(())
        };

        let eval = coordinator
            .evaluate_race_fusion(
                &race.id,
                &FusionConfig::default(),
                Some(trust),
                Some(&mut verifier),
            )
            .expect("ECF fallback evaluation");

        assert_eq!(
            eval.materialization_path,
            FusionMaterializationPath::AtomIndexFallback
        );
        assert!(!eval.merge_tree_conflict_paths.is_empty());
        assert!(eval.ecf_plan.is_some());
        // ECF pruned cand-2's failing hunk, so fused tree == cand-1's tree and only 1 candidate
        // passed base CI -> Requirement 8 skips cross-candidate verification!
        assert!(!eval.fused_differs_from_top_single);
        assert!(!eval.cross_verification_triggered);
        assert_eq!(verifier_calls, 0);
    });
}
