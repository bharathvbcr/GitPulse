// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::atoms::{
    apply_atoms_to_content, extract_test_atoms, parse_unified_diff, CandidatePatch,
};
use super::consensus::{fuse_candidates_unchecked, CandidateEvidence, FusionConfig, FusionOutcome};
use super::cross_verify::{run_cross_verification_unchecked, ScratchWorktreeGuard, TrustPolicy};
use super::distinguish::{run_distinguishing_comparison_unchecked, DistinguishingTest};
use super::quarantine::{
    materialize_fused_atoms_quarantined_unchecked, merge_candidates_quarantined_unchecked,
    resolve_tree_oid,
};
use super::{require_runtime_flag_value, FusionError, ENV_FLAG};
use crate::engine::best_of_n::{CandidateMetrics, CiVerdictSummary, DiffMetrics};
use crate::procguard::LockedSpawn;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.current_dir(repo).args(args);
    crate::test_support::pin_git(&mut command);
    let output = command.output_locked().expect("spawn git in test");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_temp_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create temp dir");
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
fn env_flag_gating_requires_exact_one() {
    assert_eq!(
        require_runtime_flag_value(None),
        Err(FusionError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert!(require_runtime_flag_value(Some("")).is_err());
    assert!(require_runtime_flag_value(Some("0")).is_err());
    assert!(require_runtime_flag_value(Some("true")).is_err());
    assert!(require_runtime_flag_value(Some("1")).is_ok());
}

#[test]
fn parse_unified_diff_splits_hunks_and_classifies_test_paths() {
    let diff = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,7 +1,7 @@
 fn alpha() -> i32 {
-    1
+    10
 }
 fn mid() -> i32 { 0 }
 fn beta() -> i32 {
-    2
+    20
 }
diff --git a/tests/math_test.rs b/tests/math_test.rs
new file mode 100644
--- /dev/null
+++ b/tests/math_test.rs
@@ -0,0 +1,3 @@
+#[test]
+fn checks_alpha_and_beta() {
+}
";
    let atoms = parse_unified_diff(diff).expect("parse diff");
    assert_eq!(
        atoms.len(),
        3,
        "two context-separated edits + one new test file"
    );

    assert_eq!(atoms[0].path, "src/math.rs");
    assert_eq!(atoms[0].base_start, 2);
    assert_eq!(atoms[0].base_len, 1);
    assert_eq!(atoms[0].removed_lines, vec!["    1"]);
    assert_eq!(atoms[0].added_lines, vec!["    10"]);
    assert!(!atoms[0].is_test_path);

    assert_eq!(atoms[1].path, "src/math.rs");
    assert_eq!(atoms[1].base_start, 6);
    assert_eq!(atoms[1].base_len, 1);
    assert_eq!(atoms[1].removed_lines, vec!["    2"]);
    assert_eq!(atoms[1].added_lines, vec!["    20"]);
    assert!(!atoms[1].is_test_path);

    assert_eq!(atoms[2].path, "tests/math_test.rs");
    assert!(atoms[2].is_new_file);
    assert!(atoms[2].is_test_path);

    let test_only = extract_test_atoms(&atoms);
    assert_eq!(test_only.len(), 1);
    assert_eq!(test_only[0].path, "tests/math_test.rs");
}

#[test]
fn complementary_multi_hunk_fusion_combines_disjoint_atoms_deterministically() {
    let base_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let diff_a = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn a() -> i32 {
-    1
+    10
 }
";
    let diff_b = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -5,3 +5,3 @@
 fn b() -> i32 {
-    2
+    20
 }
diff --git a/tests/lib_test.rs b/tests/lib_test.rs
new file mode 100644
--- /dev/null
+++ b/tests/lib_test.rs
@@ -0,0 +1,2 @@
+#[test]
+fn verifies_both() {}
";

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

    let evidence = BTreeMap::new();
    let cfg = FusionConfig::default();

    let d1 = fuse_candidates_unchecked(&[cand_a.clone(), cand_b.clone()], &evidence, &cfg)
        .expect("fuse AB");
    let d2 = fuse_candidates_unchecked(&[cand_b, cand_a], &evidence, &cfg).expect("fuse BA");

    assert_eq!(d1.plan.outcome, FusionOutcome::Fused);
    assert_eq!(d1.plan.selected_atoms.len(), 3);
    assert!(d1.plan.conflicts.is_empty());
    // Bit-for-bit deterministic regardless of input candidate order.
    assert_eq!(d1.plan.selected_atoms, d2.plan.selected_atoms);
    assert_eq!(d1.plan.baseline_winner_id, "cand-a");

    let base_file = "fn a() -> i32 {\n    1\n}\n\nfn b() -> i32 {\n    2\n}\n";
    let fused_lib = apply_atoms_to_content(
        "src/lib.rs",
        Some(base_file),
        d1.selected_by_path.get("src/lib.rs").expect("src/lib.rs"),
    )
    .expect("apply")
    .expect("file present");
    assert_eq!(
        fused_lib,
        "fn a() -> i32 {\n    10\n}\n\nfn b() -> i32 {\n    20\n}\n"
    );
}

#[test]
fn ecf_conflict_pruning_prefers_verified_evidence_and_falls_back_on_unverified_tie() {
    let base_oid = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let diff_good = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn answer() -> i32 {
-    0
+    42
 }
";
    let diff_bad = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn answer() -> i32 {
-    0
+    99
 }
";

    let cand_good = CandidatePatch::from_diff(
        "cand-good",
        base_oid,
        None,
        diff_good,
        metrics_with_ci(true, 0, 2),
    )
    .expect("good");
    let cand_bad = CandidatePatch::from_diff(
        "cand-bad",
        base_oid,
        None,
        diff_bad,
        metrics_with_ci(false, 2, 2),
    )
    .expect("bad");

    let mut evidence = BTreeMap::new();
    evidence.insert(
        "cand-good".to_string(),
        CandidateEvidence {
            base_tests_passed: Some(true),
            cross_verify_score: 4.0,
            peer_tests_passed: 2,
            distinguishing_passed: 1,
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

    // Failed-only atom is pruned when a verified candidate exists.
    let decision = fuse_candidates_unchecked(
        &[cand_good.clone(), cand_bad.clone()],
        &evidence,
        &FusionConfig::default(),
    )
    .expect("ecf prune");
    assert_eq!(decision.plan.outcome, FusionOutcome::Fused);
    assert_eq!(decision.plan.selected_atoms.len(), 1);
    assert_eq!(decision.plan.selected_atoms[0].added_lines, vec!["    42"]);
    assert_eq!(decision.plan.pruned_atoms, 1);

    // Unverified exact tie triggers deterministic fallback to single winner.
    let unverified_a = CandidatePatch::from_diff(
        "cand-1",
        base_oid,
        None,
        diff_good,
        CandidateMetrics::default(),
    )
    .expect("u1");
    let unverified_b = CandidatePatch::from_diff(
        "cand-2",
        base_oid,
        None,
        diff_bad,
        CandidateMetrics::default(),
    )
    .expect("u2");
    let tie_decision = fuse_candidates_unchecked(
        &[unverified_a, unverified_b],
        &BTreeMap::new(),
        &FusionConfig::default(),
    )
    .expect("tie fallback");
    assert!(matches!(
        tie_decision.plan.outcome,
        FusionOutcome::FallbackToSingle {
            ref winner_candidate_id,
            ..
        } if winner_candidate_id == "cand-1"
    ));
    assert_eq!(tie_decision.plan.conflict_paths, vec!["src/lib.rs"]);
}

#[test]
fn quarantined_materialization_reconstructs_exact_tree_without_mutating_repo() {
    let dir = init_temp_repo();
    let repo = dir.path();

    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::write(
        repo.join("src/calc.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    0\n}\n\npub fn sub(a: i32, b: i32) -> i32 {\n    0\n}\n",
    )
    .expect("write base");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    let base_oid = git(repo, &["rev-parse", "HEAD"]);

    // Ground-truth commit fixing both functions.
    std::fs::write(
        repo.join("src/calc.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn sub(a: i32, b: i32) -> i32 {\n    a - b\n}\n",
    )
    .expect("write target");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "fix both"]);
    let target_tree = resolve_tree_oid(repo, "HEAD").expect("target tree");

    // Reset back to base so we can verify zero repo mutations.
    git(repo, &["reset", "--hard", &base_oid]);
    let objects_before = count_loose_objects(&repo.join(".git/objects"));
    let status_before = git(repo, &["status", "--porcelain"]);

    let diff_a = "\
diff --git a/src/calc.rs b/src/calc.rs
--- a/src/calc.rs
+++ b/src/calc.rs
@@ -1,3 +1,3 @@
 pub fn add(a: i32, b: i32) -> i32 {
-    0
+    a + b
 }
";
    let diff_b = "\
diff --git a/src/calc.rs b/src/calc.rs
--- a/src/calc.rs
+++ b/src/calc.rs
@@ -5,3 +5,3 @@
 pub fn sub(a: i32, b: i32) -> i32 {
-    0
+    a - b
 }
";

    let cand_a =
        CandidatePatch::from_diff("a", &base_oid, None, diff_a, CandidateMetrics::default())
            .expect("cand a");
    let cand_b =
        CandidatePatch::from_diff("b", &base_oid, None, diff_b, CandidateMetrics::default())
            .expect("cand b");

    let decision = fuse_candidates_unchecked(
        &[cand_a, cand_b],
        &BTreeMap::new(),
        &FusionConfig::default(),
    )
    .expect("fuse");
    let mat =
        materialize_fused_atoms_quarantined_unchecked(repo, &base_oid, &decision.selected_by_path)
            .expect("materialize");

    assert_eq!(
        mat.tree_oid, target_tree,
        "fused tree OID must match ground truth"
    );
    assert_eq!(mat.files_written, 1);
    let q_dir = mat.quarantine_dir().to_path_buf();
    assert!(q_dir.exists());
    drop(mat);
    assert!(!q_dir.exists(), "quarantine dir must be removed on drop");

    // Main repo ODB and working tree must be completely untouched.
    assert_eq!(
        count_loose_objects(&repo.join(".git/objects")),
        objects_before
    );
    assert_eq!(git(repo, &["status", "--porcelain"]), status_before);
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), base_oid);
}

#[test]
fn quarantined_merge_stream_and_cross_verify_and_distinguish_work_end_to_end() {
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

    // Branch A modifies src/a.txt
    git(repo, &["checkout", "-b", "cand-a"]);
    std::fs::write(repo.join("src/a.txt"), "fixed-a\n").expect("a fix");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "cand a"]);
    let oid_a = git(repo, &["rev-parse", "HEAD"]);
    let diff_a = git(repo, &["diff", &base_oid, &oid_a]);

    // Branch B modifies src/b.txt and adds a peer test assertion in tests/spec.txt
    git(repo, &["checkout", "-b", "cand-b", &base_oid]);
    std::fs::write(repo.join("src/b.txt"), "fixed-b\n").expect("b fix");
    std::fs::write(repo.join("tests/spec.txt"), "require-both\n").expect("peer test");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "cand b"]);
    let oid_b = git(repo, &["rev-parse", "HEAD"]);
    let diff_b = git(repo, &["diff", &base_oid, &oid_b]);

    git(repo, &["checkout", "main"]);

    // 1. Quarantined merge-tree stream cleanly merges A and B.
    let merged = merge_candidates_quarantined_unchecked(
        repo,
        &base_oid,
        &[oid_a.clone(), oid_b.clone()],
        Duration::from_secs(10),
    )
    .expect("merge stream");
    assert!(merged.clean);
    assert!(merged.tree_oid.is_some());

    // 2. Fuse atoms and materialize in ObjectQuarantine.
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
    let decision = fuse_candidates_unchecked(
        &[cand_a.clone(), cand_b.clone()],
        &BTreeMap::new(),
        &FusionConfig::default(),
    )
    .expect("fuse");
    let fused_mat =
        materialize_fused_atoms_quarantined_unchecked(repo, &base_oid, &decision.selected_by_path)
            .expect("materialize fused");
    assert_eq!(Some(fused_mat.tree_oid.clone()), merged.tree_oid);

    // 3. Untrusted repo must be refused.
    let solutions = vec![
        ("cand-a".to_string(), oid_a.clone(), None),
        ("cand-b".to_string(), oid_b.clone(), None),
        (
            "fused".to_string(),
            fused_mat.tree_oid.clone(),
            Some(fused_mat.quarantine_dir().to_path_buf()),
        ),
    ];
    let mut noop_verifier = |_dir: &Path, _id: &str| Ok(());
    let untrusted_err = run_cross_verification_unchecked(
        repo,
        TrustPolicy::default(),
        &[cand_a.clone(), cand_b.clone()],
        &solutions,
        &mut noop_verifier,
    );
    assert!(matches!(
        untrusted_err,
        Err(FusionError::UntrustedRepository(_))
    ));

    // 4. Trusted cross-verification: verifier passes base if any fix present,
    //    and passes peer test `require-both` ONLY when both src/a.txt and src/b.txt are fixed.
    let trust = TrustPolicy {
        explicitly_trusted: true,
        allow_test_execution: true,
    };
    let mut observed_scratch_dirs = Vec::new();
    let mut verifier = |worktree: &Path, _label: &str| -> Result<(), String> {
        observed_scratch_dirs.push(worktree.to_path_buf());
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
        run_cross_verification_unchecked(repo, trust, &[cand_a, cand_b], &solutions, &mut verifier)
            .expect("cross verify");
    assert_eq!(matrix.top_ranked_solution_id.as_deref(), Some("fused"));
    assert_eq!(matrix.rows[0].solution_id, "fused");
    assert_eq!(matrix.rows[0].peer_tests_passed, 1);

    // Every scratch worktree created during verification must be cleaned up on drop.
    assert!(!observed_scratch_dirs.is_empty());
    for dir in observed_scratch_dirs {
        assert!(
            !dir.exists(),
            "scratch dir {} leaked after drop",
            dir.display()
        );
    }

    // 5. S* distinguishing comparison separates cand-a from fused.
    let dist_tests = vec![DistinguishingTest {
        id: "edge-both-fixed".to_string(),
        description: "requires both a and b fixed".to_string(),
        test_atoms: Vec::new(),
    }];
    let mut dist_verifier = |worktree: &Path, _label: &str| -> Result<(), String> {
        let a = std::fs::read_to_string(worktree.join("src/a.txt")).unwrap_or_default();
        let b = std::fs::read_to_string(worktree.join("src/b.txt")).unwrap_or_default();
        if a.contains("fixed-a") && b.contains("fixed-b") {
            Ok(())
        } else {
            Err("distinguishing check failed".to_string())
        }
    };
    let dist = run_distinguishing_comparison_unchecked(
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
        &dist_tests,
        &mut dist_verifier,
    )
    .expect("distinguish");
    assert!(dist.tie_broken);
    assert_eq!(dist.winner_id.as_deref(), Some("fused"));

    // Verify scratch guard drop directly as well.
    let scratch_path = {
        let g = ScratchWorktreeGuard::checkout(repo, &base_oid, None).expect("checkout");
        assert!(g.path().join("src/a.txt").is_file());
        g.path().to_path_buf()
    };
    assert!(!scratch_path.exists());
}

fn count_loose_objects(objects_dir: &Path) -> usize {
    let mut count = 0usize;
    let Ok(entries) = std::fs::read_dir(objects_dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.len() == 2 && name.chars().all(|c| c.is_ascii_hexdigit()) {
            if let Ok(sub) = std::fs::read_dir(entry.path()) {
                count += sub.count();
            }
        }
    }
    count
}
