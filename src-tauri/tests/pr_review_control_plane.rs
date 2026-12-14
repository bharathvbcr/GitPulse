//! Headless integration tests for the PR Gate & Manvi `work.review.pr` control plane.
//! Runs under `--no-default-features` so every security & verification invariant
//! is exercised on headless Linux CI without requiring GTK/WebKit.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use waylode_lib::github::pr_gate::{is_sha40, run_pr_gate_local};
use waylode_lib::github::pr_review::{
    build_pr_review_params, evaluate_pr_review_result, load_review_signers,
    review_record_signing_bytes, validate_external_manvi_path, validate_review_budget_and_personas,
    verify_review_record, DcReviewFinding, DcReviewIsolation, DcReviewRecord, DcReviewRubric,
    DcReviewerRun, PrAutoFixResult, PrDevMapSlice, PrReviewBudgetEnvelope, PrReviewBudgetSummary,
    PrReviewLocalRequest, PrReviewPersona, PrReviewResult,
};

const BASE_SHA: &str = "1111111111111111111111111111111111111111";
const HEAD_SHA: &str = "2222222222222222222222222222222222222222";
const PREV_SHA: &str = "3333333333333333333333333333333333333333";

struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "waylode-test-{}-{}-{}",
            prefix,
            std::process::id(),
            n
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_signed_record(key_id: &str, sk: &SigningKey, isolation_probe: &str) -> DcReviewRecord {
    let mut rec = DcReviewRecord {
        schema: 1,
        task_id: "pr-99".to_string(),
        acceptance_criterion_id: "pr-multi-persona-review".to_string(),
        subject_hash: "commit-sha256:0123456789abcdef".to_string(),
        criterion_sha256: "a".repeat(64),
        harness: "manvi-serve".to_string(),
        rubric: DcReviewRubric {
            path: ".devcouncil/pr_review_rubric.md".to_string(),
            sha256: "b".repeat(64),
        },
        isolation: DcReviewIsolation {
            probe: isolation_probe.to_string(),
            detail: "fresh single-turn read-only context".to_string(),
        },
        reviewers: vec![
            DcReviewerRun {
                id: "sec-1".to_string(),
                persona: "security-auditor".to_string(),
                model: "claude-sonnet".to_string(),
                status: "completed".to_string(),
                error: String::new(),
            },
            DcReviewerRun {
                id: "cor-1".to_string(),
                persona: "correctness-reviewer".to_string(),
                model: "claude-sonnet".to_string(),
                status: "completed".to_string(),
                error: String::new(),
            },
        ],
        findings: Some(vec![DcReviewFinding {
            id: "f-1".to_string(),
            severity: "major".to_string(),
            summary: "Unchecked boundary: x < 0 & y > 1".to_string(),
            location: "src/lib.rs:10".to_string(),
            resolution: "open".to_string(),
            note: String::new(),
        }]),
        key_id: key_id.to_string(),
        signature: String::new(),
    };
    let bytes = review_record_signing_bytes(&rec).expect("signing bytes");
    let sig = sk.sign(&bytes);
    rec.signature = BASE64_STANDARD.encode(sig.to_bytes());
    rec
}

#[test]
fn sidecar_binary_path_isolation_refuses_repo_local_binary_and_symlinks() {
    let dir = TestDir::new("iso-repo");
    let repo = std::fs::canonicalize(dir.path()).unwrap();
    let inside = repo.join(".git").join("manvi");
    std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
    std::fs::write(&inside, "#!/bin/sh\n").unwrap();

    let err = validate_external_manvi_path(&inside, &repo).unwrap_err();
    assert_eq!(err.0, "binary_inside_repo");

    let outside_dir = TestDir::new("iso-out");
    let outside_bin = outside_dir.path().join("manvi");
    std::fs::write(&outside_bin, "#!/bin/sh\n").unwrap();
    assert!(validate_external_manvi_path(&outside_bin, &repo).is_ok());

    #[cfg(unix)]
    {
        let symlink_outside_pointing_in = outside_dir.path().join("manvi-link");
        std::os::unix::fs::symlink(&inside, &symlink_outside_pointing_in).unwrap();
        let sym_err = validate_external_manvi_path(&symlink_outside_pointing_in, &repo).unwrap_err();
        assert_eq!(sym_err.0, "binary_inside_repo");
    }
}

#[test]
fn positive_budget_envelope_and_flex_tier_are_strictly_enforced() {
    assert!(validate_review_budget_and_personas(
        &PrReviewBudgetEnvelope {
            max_spend_nano_usd: 0,
            ..Default::default()
        },
        &[]
    )
    .is_err());

    assert!(validate_review_budget_and_personas(
        &PrReviewBudgetEnvelope {
            max_spend_nano_usd: -1,
            ..Default::default()
        },
        &[]
    )
    .is_err());

    let valid_budget = PrReviewBudgetEnvelope {
        max_spend_nano_usd: 100_000_000,
        ..Default::default()
    };
    assert!(validate_review_budget_and_personas(
        &valid_budget,
        &[PrReviewPersona {
            id: "p1".to_string(),
            persona: "auditor".to_string(),
            inference_tier: "priority".to_string(),
            ..Default::default()
        }]
    )
    .is_err());

    assert!(validate_review_budget_and_personas(
        &valid_budget,
        &[PrReviewPersona {
            id: "p1".to_string(),
            persona: "auditor".to_string(),
            inference_tier: "flex".to_string(),
            ..Default::default()
        }]
    )
    .is_ok());
}

#[test]
fn ed25519_verification_accepts_valid_and_rejects_tampered_or_failed_isolation() {
    let dir = TestDir::new("ed25519");
    let repo = std::fs::canonicalize(dir.path()).unwrap();
    let sk = SigningKey::from_bytes(&[42u8; 32]);
    let pub_b64 = BASE64_STANDARD.encode(sk.verifying_key().to_bytes());

    let dc_dir = repo.join(".devcouncil");
    std::fs::create_dir_all(&dc_dir).unwrap();
    std::fs::write(
        dc_dir.join("review_signers.json"),
        format!(r#"{{"signers":[{{"key_id":"manvi-primary","public_key":"{pub_b64}"}}]}}"#),
    )
    .unwrap();

    let signers = load_review_signers(&repo).expect("load signers");
    assert_eq!(signers.count(), 1);

    let valid_record = make_signed_record("manvi-primary", &sk, "passed");
    let v_ok = verify_review_record(&valid_record, &signers);
    assert!(v_ok.verified);
    assert!(v_ok.signature_valid);
    assert!(v_ok.isolation_passed);

    // Tampered record MUST fail closed
    let mut tampered = valid_record.clone();
    tampered.subject_hash = "commit-sha256:ffffffffffffffff".to_string();
    let v_tampered = verify_review_record(&tampered, &signers);
    assert!(!v_tampered.verified);
    assert!(!v_tampered.signature_valid);

    // Failed isolation probe MUST fail closed even with valid signature
    let failed_iso = make_signed_record("manvi-primary", &sk, "failed");
    let v_iso = verify_review_record(&failed_iso, &signers);
    assert!(!v_iso.verified);
    assert!(v_iso.signature_valid);
    assert!(!v_iso.isolation_passed);

    // Full evaluation preserves read-only auto-fix preview & fails closed on tamper
    let eval_ok = evaluate_pr_review_result(
        &repo,
        PrReviewResult {
            ok: true,
            review_record: valid_record,
            reviewed_head_sha: HEAD_SHA.to_string(),
            incremental_from_sha: PREV_SHA.to_string(),
            files_reviewed: vec!["src/lib.rs".to_string()],
            files_skipped: vec!["Cargo.toml".to_string()],
            budget: PrReviewBudgetSummary {
                ceiling_nano_usd: 100_000_000,
                settled_nano_usd: 8_000_000,
                settled_calls: 2,
                input_tokens: 1200,
                output_tokens: 300,
                inference_tier: "flex".to_string(),
                ..Default::default()
            },
            auto_fix: Some(PrAutoFixResult {
                requested: true,
                verified: true,
                patch_diff: "--- a/src/lib.rs\n+++ b/src/lib.rs\n".to_string(),
                files_changed: vec!["src/lib.rs".to_string()],
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    assert!(eval_ok.ok);
    assert!(!eval_ok.degraded);
    assert!(eval_ok.verification.verified);

    let eval_tampered = evaluate_pr_review_result(
        &repo,
        PrReviewResult {
            ok: true,
            review_record: tampered,
            reviewed_head_sha: HEAD_SHA.to_string(),
            ..Default::default()
        },
    );
    assert!(!eval_tampered.ok);
    assert!(eval_tampered.degraded);
    assert_eq!(eval_tampered.error_code, "signature_unverified");
}

#[test]
fn pr_gate_and_review_params_validate_shas_and_devmap_slices() {
    assert!(is_sha40(BASE_SHA));
    assert!(run_pr_gate_local("/nonexistent", "--bad", HEAD_SHA).is_err());

    let dir = TestDir::new("params");
    let req = PrReviewLocalRequest {
        repo_path: dir.path().to_string_lossy().into_owned(),
        base_sha: BASE_SHA.to_string(),
        head_sha: HEAD_SHA.to_string(),
        last_reviewed_sha: Some(PREV_SHA.to_string()),
        repository: Some("bharathvbcr/GitPulse".to_string()),
        pull_number: Some(12),
        devmap_slices: vec![PrDevMapSlice {
            path: "src/lib.rs".to_string(),
            impacted_symbols: vec!["run".to_string()],
            callers: vec!["src/main.rs:main".to_string()],
            affected_tests: vec!["tests/lib_test.rs".to_string()],
            snippet: String::new(),
        }],
        max_spend_nano_usd: 50_000_000,
        auto_fix_enabled: false,
        is_fork: false,
    };
    let params = build_pr_review_params(dir.path(), &req).expect("params");
    assert_eq!(params.last_reviewed_sha, PREV_SHA);
    assert_eq!(params.devmap_slices.len(), 1);
}
