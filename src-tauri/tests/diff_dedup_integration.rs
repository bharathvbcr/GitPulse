// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests and local benchmark for the shared delta-scoped
//! AST deduplication engine (`engine::diff_dedup`) across `ast_dedup`,
//! `ledger::land_identity`, `engine::land_queue`, `engine::best_of_n`, and
//! `lappi::pr_triage`.

mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

use waylode_lib::engine::best_of_n::{BestOfNCandidateSpec, BestOfNCoordinator};
use waylode_lib::engine::diff_dedup::{
    cluster_diff_candidates, compare_diff_fingerprints, compute_diff_fingerprint, AstMatchKind,
    DedupMatchKind, DiffCandidate, DEFAULT_TYPE3_THRESHOLD,
};
use waylode_lib::engine::land_queue::{LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::github::ast_dedup;
use waylode_lib::lappi::pr_triage::{triage_pr_batch, PrTriageBatchItemInput};
use waylode_lib::ledger::land_identity::{
    check_already_landed_by_fingerprint, record_land_identity_with_fingerprint,
    LandIdentityFingerprint,
};

fn git(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo_with_file(rel_path: &str, content: &str) -> (TempDir, String) {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    common::trust_repo(dir.path());
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "user.name", "Test User"]);
    let full = dir.path().join(rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&full, content).expect("write base file");
    git(dir.path(), &["add", rel_path]);
    git(dir.path(), &["commit", "-m", "base"]);
    let base_sha = git(dir.path(), &["rev-parse", "HEAD"]);
    (dir, base_sha)
}

fn commit_variant(
    repo: &Path,
    base_sha: &str,
    branch: &str,
    rel_path: &str,
    content: &str,
) -> String {
    git(repo, &["checkout", "-q", "-B", branch, base_sha]);
    let full = repo.join(rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&full, content).expect("write variant");
    git(repo, &["add", rel_path]);
    git(repo, &["commit", "-q", "-m", branch]);
    let sha = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    sha
}

#[test]
fn drifted_base_formatting_and_comment_edits_match_type1_exact() {
    let base1 = r#"pub fn unrelated(v: i64) -> i64 {
    v + 1
}

pub fn target(x: i64) -> i64 {
    x + 1
}
"#;
    let (dir, base1_sha) = init_repo_with_file("src/lib.rs", base1);
    let repo = dir.path();

    // Advance main with an unrelated symbol edit (base drift).
    let base2 = r#"pub fn unrelated(v: i64) -> i64 {
    v * 10 + 42
}

pub fn target(x: i64) -> i64 {
    x + 1
}
"#;
    fs::write(repo.join("src/lib.rs"), base2).unwrap();
    git(repo, &["add", "src/lib.rs"]);
    git(repo, &["commit", "-q", "-m", "unrelated drift on main"]);
    let base2_sha = git(repo, &["rev-parse", "HEAD"]);

    let branch_a_src = r#"pub fn unrelated(v: i64) -> i64 {
    v + 1
}

pub fn target(x: i64) -> i64 {
    x * 2 + 1
}
"#;
    let branch_b_src = r#"pub fn unrelated(v: i64) -> i64 {
    v * 10 + 42
}

// Comment-only and formatting variant on drifted base
pub fn target(
    x: i64
) -> i64 {
    x * 2 /* double */ + 1
}
"#;

    let head_a = commit_variant(repo, &base1_sha, "branch-a", "src/lib.rs", branch_a_src);
    let head_b = commit_variant(repo, &base2_sha, "branch-b", "src/lib.rs", branch_b_src);

    let fp_a = ast_dedup::compute_diff_fingerprint(repo, &base1_sha, &head_a).expect("fp_a");
    let fp_b = ast_dedup::compute_diff_fingerprint(repo, &base2_sha, &head_b).expect("fp_b");

    assert!(fp_a.complete && fp_b.complete);
    assert_eq!(fp_a.type1_hash, fp_b.type1_hash);
    assert_eq!(fp_a.non_ast_digest, fp_b.non_ast_digest);
    let cmp = ast_dedup::compare_diff_fingerprints(&fp_a, &fp_b, DEFAULT_TYPE3_THRESHOLD);
    assert_eq!(cmp.kind, AstMatchKind::Type1Exact);
}

#[test]
fn safety_invariants_top_level_js_parse_fail_closed_and_python_indent() {
    // 1. Top-level declarations, attributes, modifiers must not match Type-1.
    let (dir, base) = init_repo_with_file("src/lib.rs", "pub fn f() -> i32 { 1 }\n");
    let sha_attr = commit_variant(
        dir.path(),
        &base,
        "b-attr",
        "src/lib.rs",
        "#[inline]\npub fn f() -> i32 { 1 }\n",
    );
    let sha_plain = commit_variant(
        dir.path(),
        &base,
        "b-plain",
        "src/lib.rs",
        "// comment\npub fn f() -> i32 { 1 }\n",
    );
    let fp_attr = compute_diff_fingerprint(dir.path(), &base, &sha_attr).unwrap();
    let fp_plain = compute_diff_fingerprint(dir.path(), &base, &sha_plain).unwrap();
    assert_ne!(fp_attr.type1_hash, fp_plain.type1_hash);

    // 2. JS top-level imports differ; comments match; syntax error fails closed.
    let (dir_js, base_js) = init_repo_with_file(
        "src/app.js",
        "import { a } from './a';\nexport const f = (x) => x + 1;\n",
    );
    let js_imp = commit_variant(
        dir_js.path(),
        &base_js,
        "js-imp",
        "src/app.js",
        "import { b } from './b';\nexport const f = (x) => x + 2;\n",
    );
    let js_orig = commit_variant(
        dir_js.path(),
        &base_js,
        "js-orig",
        "src/app.js",
        "import { a } from './a';\nexport const f = (x) => x + 2;\n",
    );
    let js_comment = commit_variant(
        dir_js.path(),
        &base_js,
        "js-comment",
        "src/app.js",
        "import { a } from './a';\n// comment\nexport const f = (x) => x + 2;\n",
    );
    let js_err = commit_variant(
        dir_js.path(),
        &base_js,
        "js-err",
        "src/app.js",
        "import { a } from './a';\nexport const f = (x => {\n",
    );
    let fp_imp = compute_diff_fingerprint(dir_js.path(), &base_js, &js_imp).unwrap();
    let fp_orig = compute_diff_fingerprint(dir_js.path(), &base_js, &js_orig).unwrap();
    let fp_comment = compute_diff_fingerprint(dir_js.path(), &base_js, &js_comment).unwrap();
    let fp_err = compute_diff_fingerprint(dir_js.path(), &base_js, &js_err).unwrap();
    assert_ne!(fp_imp.type1_hash, fp_orig.type1_hash);
    assert_eq!(fp_orig.type1_hash, fp_comment.type1_hash);
    assert!(
        !fp_err.complete,
        "JS parse error must fail closed (complete = false)"
    );

    // 3. Python indentation scoping is preserved.
    let (dir_py, base_py) = init_repo_with_file("app.py", "def f(flag):\n    return 0\n");
    let py_in = commit_variant(
        dir_py.path(),
        &base_py,
        "py-in",
        "app.py",
        "def f(flag):\n    if flag:\n        x = 1\n        return x // 2\n    return 0\n",
    );
    let py_out = commit_variant(
        dir_py.path(),
        &base_py,
        "py-out",
        "app.py",
        "def f(flag):\n    if flag:\n        x = 1\n    return x // 2\n    return 0\n",
    );
    let fp_in = compute_diff_fingerprint(dir_py.path(), &base_py, &py_in).unwrap();
    let fp_out = compute_diff_fingerprint(dir_py.path(), &base_py, &py_out).unwrap();
    assert!(fp_in.complete && fp_out.complete);
    assert_ne!(fp_in.type1_hash, fp_out.type1_hash);
    assert_ne!(
        compare_diff_fingerprints(&fp_in, &fp_out, DEFAULT_TYPE3_THRESHOLD).kind,
        AstMatchKind::Type1Exact
    );
}

#[test]
fn land_identity_type1_lookup_preserves_reverted_by() {
    let (dir, base_oid) = init_repo_with_file("init.txt", "init\n");
    let repo = dir.path();

    let source_oid = commit_variant(
        repo,
        &base_oid,
        "lane-fp",
        "calc.rs",
        "pub fn calc(x: i64) -> i64 { x + 1 }\n",
    );
    fs::write(
        repo.join("calc.rs"),
        "pub fn calc(x: i64) -> i64 { x + 1 }\n",
    )
    .unwrap();
    git(repo, &["add", "calc.rs"]);
    git(repo, &["commit", "-q", "-m", "land lane fp"]);
    let landed_oid = git(repo, &["rev-parse", "HEAD"]);

    let fp = LandIdentityFingerprint {
        patch_id: Some("patch-id-aaa".to_string()),
        type1_hash: Some("type1-hash-bbb".to_string()),
        non_ast_digest: Some("non-ast-ccc".to_string()),
    };
    record_land_identity_with_fingerprint(repo, "main", &source_oid, &landed_oid, &fp).unwrap();

    let hit = check_already_landed_by_fingerprint(
        repo,
        "main",
        Some("other-patch"),
        Some("type1-hash-bbb"),
        Some("non-ast-ccc"),
        &landed_oid,
    )
    .unwrap()
    .expect("type1 match");
    assert_eq!(hit.landed_oid, landed_oid);
    assert_eq!(hit.reverted_by, None);

    // Mismatched non_ast_digest must not match.
    assert!(check_already_landed_by_fingerprint(
        repo,
        "main",
        None,
        Some("type1-hash-bbb"),
        Some("different-non-ast"),
        &landed_oid,
    )
    .unwrap()
    .is_none());

    // Revert the landed commit -> reverted_by populated.
    git(repo, &["revert", "--no-edit", &landed_oid]);
    let revert_oid = git(repo, &["rev-parse", "HEAD"]);
    let reverted = check_already_landed_by_fingerprint(
        repo,
        "main",
        None,
        Some("type1-hash-bbb"),
        Some("non-ast-ccc"),
        &revert_oid,
    )
    .unwrap()
    .expect("reverted match");
    assert_eq!(reverted.landed_oid, landed_oid);
    assert_eq!(reverted.reverted_by.as_deref(), Some(revert_oid.as_str()));
}

#[test]
fn land_queue_deduplicates_equivalent_worktrees_in_batch_and_across_batches() {
    let source = |note: &str, sum: &str| {
        format!("pub fn compute(x: i64) -> i64 {{\n    // {note}\n    let y = x;\n    {sum}\n}}\n")
    };
    let (dir, old_base) = init_repo_with_file("calc.rs", &source("adds", "y + 1"));
    let repo = dir.path();
    fs::write(repo.join("calc.rs"), source("adds one", "y + 1")).unwrap();
    git(repo, &["commit", "-q", "-a", "-m", "reword the comment"]);
    let base = git(repo, &["rev-parse", "HEAD"]);

    // The same change three times. The third starts where the comment beside it
    // was another, so its patch-id differs and only Type-1 matches.
    let changed = source("adds one", "y * 2 + 1");
    let lane_a = commit_variant(repo, &base, "lane-dup-a", "calc.rs", &changed);
    let lane_b = commit_variant(repo, &base, "lane-dup-b", "calc.rs", &changed);
    let lane_c = commit_variant(
        repo,
        &old_base,
        "lane-dup-c",
        "calc.rs",
        &source("adds", "y * 2 + 1"),
    );

    git(repo, &["checkout", "-q", "-b", "integration"]);
    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(80),
        ..Default::default()
    }));

    // 1) In-batch deduplication.
    let reg_a = Arc::clone(&registry);
    let reg_b = Arc::clone(&registry);
    let mut req_a = LandRequest::new(repo, "lane-dup-a", "integration", &lane_a);
    req_a.squash = true;
    req_a.verify_in_scratch = false;
    let mut req_b = LandRequest::new(repo, "lane-dup-b", "integration", &lane_b);
    req_b.squash = true;
    req_b.verify_in_scratch = false;

    let h_a = std::thread::spawn(move || reg_a.submit(req_a).unwrap());
    let h_b = std::thread::spawn(move || reg_b.submit(req_b).unwrap());
    let res_a = h_a.join().unwrap();
    let res_b = h_b.join().unwrap();

    assert_ne!(
        res_a.already_landed, res_b.already_landed,
        "expected one fresh land and one AlreadyLanded: res_a={res_a:?}, res_b={res_b:?}"
    );
    assert_eq!(res_a.landed_oid, res_b.landed_oid);
    let landed_oid = res_a.landed_oid.clone();

    // 2) Cross-batch deduplication via persisted land_identities.
    let mut req_c = LandRequest::new(repo, "lane-dup-c", "integration", &lane_c);
    req_c.verify_in_scratch = false;
    let res_c = registry.submit(req_c).unwrap();
    assert!(
        res_c.already_landed,
        "sequential duplicate must return AlreadyLanded: {res_c:?}"
    );
    assert_eq!(res_c.landed_oid, landed_oid);
    assert_eq!(res_c.reverted_by, None);
}

#[test]
fn best_of_n_and_pr_triage_report_duplicate_clusters() {
    let base_src = "pub fn compute(values: &[i64]) -> i64 {\n    0\n}\n";
    let (dir, base) = init_repo_with_file("calc.rs", base_src);
    let root = dir.path();

    let body_a = r#"pub fn compute(values: &[i64]) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2;
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
    let body_a_commented = r#"// Equivalent with comments and whitespace
pub fn compute(
    values: &[i64]
) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2; // double
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
    let body_renamed = r#"pub fn compute(items: &[i64]) -> i64 {
    let mut acc = 0;
    for &elem in items {
        if elem > 99 {
            acc += elem * 3;
        } else if elem > 0 {
            acc += elem + 5;
        } else {
            acc -= elem;
        }
    }
    acc
}
"#;

    // 1) Best-of-N comparison matrix
    let coordinator = BestOfNCoordinator::new();
    let wt_parent = root.join(".gitpulse").join("races");
    let race = coordinator
        .create_race(
            &root.to_string_lossy(),
            "Dedup matrix",
            "Implement compute",
            &[
                BestOfNCandidateSpec {
                    label: "Cand 1".into(),
                    provider: "claude".into(),
                    model: None,
                },
                BestOfNCandidateSpec {
                    label: "Cand 2".into(),
                    provider: "codex".into(),
                    model: None,
                },
                BestOfNCandidateSpec {
                    label: "Cand 3".into(),
                    provider: "gemini".into(),
                    model: None,
                },
                BestOfNCandidateSpec {
                    label: "Cand 4".into(),
                    provider: "custom".into(),
                    model: None,
                },
            ],
            Some(&wt_parent),
        )
        .expect("create race");

    for (cand, src, msg) in [
        (&race.candidates[0], body_a, "cand 1"),
        (&race.candidates[1], body_a, "cand 2"),
        (&race.candidates[2], body_a_commented, "cand 3"),
        (&race.candidates[3], body_renamed, "cand 4"),
    ] {
        let wt = Path::new(&cand.worktree_path);
        fs::write(wt.join("calc.rs"), src).unwrap();
        git(wt, &["add", "calc.rs"]);
        git(wt, &["commit", "-q", "-m", msg]);
    }

    let matrix = coordinator
        .comparison_matrix(&race.id)
        .expect("comparison matrix");
    let det = matrix
        .duplicate_clusters
        .iter()
        .find(|c| c.deterministic)
        .expect("deterministic cluster in best_of_n");
    assert_eq!(det.match_kind, DedupMatchKind::Type1Exact);
    assert_eq!(det.member_ids.len(), 3);
    let adv = matrix
        .duplicate_clusters
        .iter()
        .find(|c| !c.deterministic)
        .expect("advisory cluster in best_of_n");
    assert_eq!(adv.match_kind, DedupMatchKind::Type2Structural);

    // 2) triage_pr_batch
    let sha10 = commit_variant(root, &base, "pr-10", "calc.rs", body_a);
    let sha11 = commit_variant(root, &base, "pr-11", "calc.rs", body_a);
    let sha12 = commit_variant(root, &base, "pr-12", "calc.rs", body_a_commented);
    let sha13 = commit_variant(root, &base, "pr-13", "calc.rs", body_renamed);

    let report = triage_pr_batch(
        &root.to_string_lossy(),
        &[
            PrTriageBatchItemInput {
                number: 10,
                base_ref: Some(base.clone()),
                head_ref: None,
                head_oid: Some(sha10),
            },
            PrTriageBatchItemInput {
                number: 11,
                base_ref: Some(base.clone()),
                head_ref: None,
                head_oid: Some(sha11),
            },
            PrTriageBatchItemInput {
                number: 12,
                base_ref: Some(base.clone()),
                head_ref: None,
                head_oid: Some(sha12),
            },
            PrTriageBatchItemInput {
                number: 13,
                base_ref: Some(base),
                head_ref: None,
                head_oid: Some(sha13),
            },
        ],
    )
    .expect("triage_pr_batch");

    let det_pr = report
        .duplicate_clusters
        .iter()
        .find(|c| c.deterministic)
        .expect("deterministic PR cluster");
    assert_eq!(det_pr.match_kind, DedupMatchKind::Type1Exact);
    assert_eq!(det_pr.member_ids, vec!["10", "11", "12"]);

    let adv_pr = report
        .duplicate_clusters
        .iter()
        .find(|c| !c.deterministic)
        .expect("advisory PR cluster");
    assert_eq!(adv_pr.match_kind, DedupMatchKind::Type2Structural);
    assert_eq!(adv_pr.member_ids, vec!["10", "13"]);
}

#[test]
#[ignore = "benchmark: run with --ignored --nocapture"]
fn bench_interleaved_min_of_n_10_50_100_branches() {
    let base =
        "pub fn unrelated(v: i64) -> i64 {\n    v + 1\n}\n\npub fn target(x: i64) -> i64 {\n    x + 1\n}\n";
    let (dir, base_sha) = init_repo_with_file("src/lib.rs", base);
    let repo = dir.path();

    let sizes = [10usize, 50, 100];
    let rounds = 3usize;
    let max_branches = *sizes.iter().max().unwrap();

    let mut all_candidates = Vec::with_capacity(max_branches);
    for i in 0..max_branches {
        let src = match i % 4 {
            0 => "pub fn unrelated(v: i64) -> i64 {\n    v + 1\n}\n\npub fn target(x: i64) -> i64 {\n    x * 2 + 1\n}\n".to_string(),
            1 => format!(
                "// branch {i} comment variant\npub fn unrelated(v: i64) -> i64 {{\n    v + 1\n}}\n\npub fn target(\n    x: i64\n) -> i64 {{\n    x * 2 /* dup */ + 1\n}}\n"
            ),
            _ => format!(
                "pub fn unrelated(v: i64) -> i64 {{\n    v + 1\n}}\n\npub fn target(x: i64) -> i64 {{\n    x + {}\n}}\n",
                i + 10
            ),
        };
        let sha = commit_variant(
            repo,
            &base_sha,
            &format!("bench-{i:03}"),
            "src/lib.rs",
            &src,
        );
        all_candidates.push(DiffCandidate {
            id: format!("bench-{i:03}"),
            base_rev: base_sha.clone(),
            head_rev: sha,
        });
    }

    let mut min_ms = [f64::MAX; 3];
    for _round in 0..rounds {
        for (slot, &n) in sizes.iter().enumerate() {
            let started = Instant::now();
            let report =
                cluster_diff_candidates(repo, &all_candidates[..n], DEFAULT_TYPE3_THRESHOLD)
                    .expect("cluster bench");
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            if elapsed_ms < min_ms[slot] {
                min_ms[slot] = elapsed_ms;
            }
            assert!(
                !report.deterministic_clusters.is_empty(),
                "expected deterministic cluster for n={n}"
            );
        }
    }

    for (slot, &n) in sizes.iter().enumerate() {
        println!(
            "diff_dedup interleaved min-of-{rounds} ({n} branches): {:.2} ms (0 forge API calls)",
            min_ms[slot]
        );
    }
}
