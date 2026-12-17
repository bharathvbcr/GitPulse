//! Integration tests for Study 004: feature-gated DSSE `in-toto` + Sigstore
//! Rekor provenance attestations and rewrite-resilient hunk attribution.
//!
//! Compiled only when `--features research-code-provenance` is enabled.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::engine::provenance::VerificationNote;
use waylode_lib::engine::research_provenance::attribution::{
    project_commit_attribution, write_attribution_note, ActorKind, FileAttribution,
    HunkAttribution, HunkAttributionNote,
};
use waylode_lib::engine::research_provenance::dsse::{
    build_verification_statement, encode_ed25519_spki_pem, hex_encode, sha256_hex, sign_statement,
    verify_dsse_in_toto, OidcIdentity, SigningMode,
};
use waylode_lib::engine::research_provenance::rekor::{
    build_hashedrekord_request, canonical_dsse_bytes, canonical_rekor_set_payload,
    rfc6962_leaf_hash, rfc6962_node_hash, validate_and_sanitize_rekor_url,
    verify_attestation_bundle, verify_attestation_bundle_with_log_key,
    verify_rfc6962_inclusion_proof, AttestationStatus, RekorConfig, RekorEntryBundle,
    RekorInclusionProof, VerificationOutcome, DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
};
use waylode_lib::engine::research_provenance::{
    attest_commit, attribute_commit, enrich_blame_lines, read_attestation_bundle, verify_commit,
    BlameOrigin, RESEARCH_PROVENANCE_ENV,
};
use waylode_lib::procguard::LockedSpawn;

/// Serialize env-var mutations across tests in this integration binary.
fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    prev: Option<String>,
}

impl EnvGuard {
    fn set(val: Option<&str>) -> Self {
        let prev = std::env::var(RESEARCH_PROVENANCE_ENV).ok();
        match val {
            Some(v) => std::env::set_var(RESEARCH_PROVENANCE_ENV, v),
            None => std::env::remove_var(RESEARCH_PROVENANCE_ENV),
        }
        Self { prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(RESEARCH_PROVENANCE_ENV, v),
            None => std::env::remove_var(RESEARCH_PROVENANCE_ENV),
        }
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_temp_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Test User"]);
    run_git(dir.path(), &["config", "user.email", "test@waylode.dev"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn base() -> i32 { 1 }\n").unwrap();
    run_git(dir.path(), &["add", "lib.rs"]);
    run_git(
        dir.path(),
        &["-c", "commit.gpgsign=false", "commit", "-m", "initial"],
    );
    dir
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Computes an RFC 6962 Merkle root and inclusion proof for `leaf_index` in
/// `leaves` (where each element is raw leaf data).
fn build_rfc6962_tree_and_proof(leaves: &[Vec<u8>], leaf_index: usize) -> ([u8; 32], Vec<String>) {
    fn mth(hashes: &[[u8; 32]]) -> [u8; 32] {
        assert!(!hashes.is_empty());
        if hashes.len() == 1 {
            return hashes[0];
        }
        let k = (hashes.len() - 1).next_power_of_two() >> 1;
        let k = if k == 0 { 1 } else { k };
        // Largest power of 2 strictly less than hashes.len()
        let split = largest_power_of_two_less_than(hashes.len());
        let _ = k;
        let left = mth(&hashes[..split]);
        let right = mth(&hashes[split..]);
        rfc6962_node_hash(&left, &right)
    }

    fn proof(m: usize, hashes: &[[u8; 32]], out: &mut Vec<[u8; 32]>) {
        if hashes.len() <= 1 {
            return;
        }
        let split = largest_power_of_two_less_than(hashes.len());
        if m < split {
            proof(m, &hashes[..split], out);
            out.push(mth(&hashes[split..]));
        } else {
            proof(m - split, &hashes[split..], out);
            out.push(mth(&hashes[..split]));
        }
    }

    let leaf_hashes: Vec<[u8; 32]> = leaves.iter().map(|l| rfc6962_leaf_hash(l)).collect();
    let root = mth(&leaf_hashes);
    let mut path = Vec::new();
    proof(leaf_index, &leaf_hashes, &mut path);
    (root, path.iter().map(|h| hex_encode(h)).collect())
}

fn largest_power_of_two_less_than(n: usize) -> usize {
    assert!(n > 1);
    let mut k = 1usize;
    while (k << 1) < n {
        k <<= 1;
    }
    k
}

/// Starts a single-shot local mock Rekor server that returns a genuine RFC 6962
/// inclusion proof over a 5-leaf Merkle tree containing the submitted entry,
/// signed with an Ed25519 log key (both checkpoint signature and SET).
fn spawn_mock_rekor_server(
    integrated_time: i64,
    corrupt_proof: bool,
) -> (String, Arc<Mutex<Vec<String>>>, VerifyingKey) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock rekor");
    let addr = listener.local_addr().unwrap();
    let captured_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_clone = Arc::clone(&captured_bodies);
    let log_signing_key = SigningKey::from_bytes(&[0x77; 32]);
    let log_verifying_key = log_signing_key.verifying_key();

    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = vec![0u8; 32_768];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = req
                .split("\r\n\r\n")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            captured_clone.lock().unwrap().push(body.clone());

            let leaves = vec![
                b"{\"dummy\":0}".to_vec(),
                b"{\"dummy\":1}".to_vec(),
                b"{\"dummy\":2}".to_vec(),
                body.as_bytes().to_vec(),
                b"{\"dummy\":4}".to_vec(),
            ];
            let leaf_idx = 3usize;
            let (root, mut hashes) = build_rfc6962_tree_and_proof(&leaves, leaf_idx);
            if corrupt_proof && !hashes.is_empty() {
                hashes[0] = "f".repeat(64);
            }
            let root_hex = hex_encode(&root);
            let root_b64 = B64.encode(root);
            let note_body = format!("rekor.mock.local - 1\n{}\n{}\n", leaves.len(), root_b64);
            let cp_sig = log_signing_key.sign(note_body.as_bytes());
            let mut cp_sig_payload = vec![0x01, 0x02, 0x03, 0x04];
            cp_sig_payload.extend_from_slice(&cp_sig.to_bytes());
            let checkpoint = format!(
                "{note_body}\n— rekor.mock.local {}\n",
                B64.encode(&cp_sig_payload)
            );
            let log_id = "c0d23d6ad406973f9559f3ba2d1ca01f84147d8ffc5b8445c224f98b9591801d";
            let body_b64 = B64.encode(body.as_bytes());
            let set_bundle_stub = RekorEntryBundle {
                rekor_url: "http://127.0.0.1".to_string(),
                entry_uuid: String::new(),
                log_id: log_id.to_string(),
                log_index: leaf_idx as u64,
                integrated_time,
                body_b64: body_b64.clone(),
                signed_entry_timestamp_b64: None,
                inclusion_proof: RekorInclusionProof {
                    log_index: leaf_idx as u64,
                    root_hash: root_hex.clone(),
                    tree_size: leaves.len() as u64,
                    hashes: hashes.clone(),
                    checkpoint: checkpoint.clone(),
                },
            };
            let set_payload = canonical_rekor_set_payload(&set_bundle_stub).expect("set payload");
            let set_sig = log_signing_key.sign(&set_payload);
            let resp_json = serde_json::json!({
                "24296fb24b8ad77a000000000000000000000000000000000000000000000003": {
                    "body": body_b64,
                    "integratedTime": integrated_time,
                    "logID": log_id,
                    "logIndex": leaf_idx as u64,
                    "verification": {
                        "signedEntryTimestamp": B64.encode(set_sig.to_bytes()),
                        "inclusionProof": {
                            "logIndex": leaf_idx as u64,
                            "rootHash": root_hex,
                            "treeSize": leaves.len() as u64,
                            "hashes": hashes,
                            "checkpoint": checkpoint
                        }
                    }
                }
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_json.len(),
                resp_json
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });

    (format!("http://{addr}"), captured_bodies, log_verifying_key)
}

#[test]
fn double_gate_blocks_all_operations_when_env_unset() {
    let _lock = env_lock().lock().unwrap();
    let _guard = EnvGuard::set(None);

    let dir = init_temp_repo();
    let repo_str = dir.path().to_str().unwrap();
    let head = run_git(dir.path(), &["rev-parse", "HEAD"]);

    assert!(attribute_commit(repo_str, &head).is_err());

    let note = VerificationNote {
        verdict: "passed".into(),
        verified_at: now_secs(),
        checked_by: "test".into(),
        task_id: None,
        details: None,
        tree_oid: None,
    };
    let cfg = RekorConfig {
        offline: true,
        ..RekorConfig::default()
    };
    assert!(attest_commit(
        repo_str,
        &head,
        &note,
        SigningMode::EphemeralEd25519,
        None,
        None,
        &cfg
    )
    .is_err());
    assert!(verify_commit(repo_str, &head, false).is_err());

    // Blame overlay must remain completely inert when runtime gate is off.
    let blame = GitReader::get_file_blame(repo_str, "lib.rs", None).expect("blame");
    assert_eq!(blame.len(), 1);
    assert!(blame[0].provenance_actor.is_none());
    assert!(blame[0].provenance_session_id.is_none());
    assert!(blame[0].attestation_status.is_none());
    assert!(blame[0].rekor_log_index.is_none());
}

#[test]
fn privacy_protection_rekor_payload_contains_only_opaque_digest_and_sig() {
    let signing_key = SigningKey::from_bytes(&[0x11; 32]);
    let secret_code = "const SUPER_SECRET_PROPRIETARY_ALGO = 42;";
    let secret_path = "src/secret/customer_billing.rs";
    let secret_prompt = "Fix the secret payroll formula";

    let note = VerificationNote {
        verdict: "passed".into(),
        verified_at: 1_750_000_000,
        checked_by: "waylode".into(),
        task_id: Some(secret_path.into()),
        details: Some(format!("{secret_code} {secret_prompt}")),
        tree_oid: None,
    };
    let stmt = build_verification_statement(
        &note,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        SigningMode::OidcEphemeralEd25519,
        Some(OidcIdentity {
            issuer: "https://token.actions.githubusercontent.com".into(),
            subject: "repo:org/private:ref:refs/heads/main".into(),
        }),
        None,
    );
    let (env, _pem) = sign_statement(&stmt, &signing_key).expect("sign");
    let env_bytes = canonical_dsse_bytes(&env).expect("canonical");
    let req = build_hashedrekord_request(&env_bytes, &signing_key);
    let wire_json = serde_json::to_string(&req).expect("serialize");

    assert!(!wire_json.contains(secret_code));
    assert!(!wire_json.contains(secret_path));
    assert!(!wire_json.contains(secret_prompt));
    assert!(!wire_json.contains("customer_billing"));
    assert_eq!(req.kind, "dsse");
    assert!(req.spec.proposed_content.envelope.contains(
        &B64.encode(format!("{{\"sha256\":\"{}\"}}", sha256_hex(&env_bytes)).as_bytes())
    ));
}

#[test]
fn rfc6962_merkle_inclusion_proof_verifies_across_tree_sizes_and_rejects_tampering() {
    for tree_size in [1usize, 2, 3, 5, 8] {
        let leaves: Vec<Vec<u8>> = (0..tree_size)
            .map(|i| format!("leaf-payload-{i}").into_bytes())
            .collect();
        for idx in 0..tree_size {
            let (root, proof) = build_rfc6962_tree_and_proof(&leaves, idx);
            let root_hex = hex_encode(&root);
            verify_rfc6962_inclusion_proof(
                &leaves[idx],
                idx as u64,
                tree_size as u64,
                &proof,
                &root_hex,
            )
            .expect("valid proof must verify");

            // Tampered leaf data must fail.
            let mut bad_leaf = leaves[idx].clone();
            bad_leaf.push(b'!');
            assert!(verify_rfc6962_inclusion_proof(
                &bad_leaf,
                idx as u64,
                tree_size as u64,
                &proof,
                &root_hex
            )
            .is_err());

            // Tampered root must fail.
            assert!(verify_rfc6962_inclusion_proof(
                &leaves[idx],
                idx as u64,
                tree_size as u64,
                &proof,
                &"0".repeat(64)
            )
            .is_err());
        }
    }
}

#[test]
fn end_to_end_dsse_rekor_anchoring_tamper_detection_and_offline_fallback() {
    let _lock = env_lock().lock().unwrap();
    let _guard = EnvGuard::set(Some("1"));

    let dir = init_temp_repo();
    let repo_str = dir.path().to_str().unwrap();
    let head = run_git(dir.path(), &["rev-parse", "HEAD"]);
    let tree_oid = run_git(dir.path(), &["rev-parse", "HEAD^{tree}"]);
    let ts = now_secs();

    let (mock_url, captured, mock_log_vk) = spawn_mock_rekor_server(ts, false);
    let cfg = RekorConfig {
        base_url: mock_url,
        connect_timeout: Duration::from_secs(2),
        request_timeout: Duration::from_secs(2),
        offline: false,
        allow_loopback_http: true,
    };
    let note = VerificationNote {
        verdict: "passed".into(),
        verified_at: ts,
        checked_by: "ci-verifier".into(),
        task_id: Some("task-42".into()),
        details: Some("all suites green".into()),
        tree_oid: None,
    };

    let bundle = attest_commit(
        repo_str,
        &head,
        &note,
        SigningMode::EphemeralEd25519,
        None,
        None,
        &cfg,
    )
    .expect("attest commit");
    assert_eq!(bundle.status, AttestationStatus::Anchored);
    assert!(bundle.rekor.is_some());
    assert_eq!(captured.lock().unwrap().len(), 1);

    // Without a pinned trusted log key: non-strict reports UnauthenticatedRekorProof,
    // and strict (require_rekor = true) fails closed.
    let unpinned_non_strict = verify_commit(repo_str, &head, false).expect("verify");
    assert!(matches!(
        unpinned_non_strict,
        VerificationOutcome::UnauthenticatedRekorProof {
            unverified_log_index: 3,
            ..
        }
    ));
    let unpinned_strict = verify_commit(repo_str, &head, true).expect("verify strict");
    assert!(!unpinned_strict.is_valid());

    // With the pinned trusted log key: strict verification authenticates checkpoint + SET
    // and returns VerifiedAnchored.
    let pinned_outcome = verify_attestation_bundle_with_log_key(
        &bundle,
        &tree_oid,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
        Some(&mock_log_vk),
    );
    assert!(matches!(
        pinned_outcome,
        VerificationOutcome::VerifiedAnchored { log_index: 3, .. }
    ));

    // Tamper: modifying integrated_time by even +1s (within skew) must fail SET auth!
    let mut shifted_time = bundle.clone();
    shifted_time.rekor.as_mut().unwrap().integrated_time += 1;
    assert!(!verify_attestation_bundle_with_log_key(
        &shifted_time,
        &tree_oid,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
        Some(&mock_log_vk),
    )
    .is_valid());

    // Tamper: wrong trusted log key must fail checkpoint/SET authentication!
    let wrong_log_vk = SigningKey::from_bytes(&[0x88; 32]).verifying_key();
    assert!(!verify_attestation_bundle_with_log_key(
        &bundle,
        &tree_oid,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
        Some(&wrong_log_vk),
    )
    .is_valid());

    // Tamper: virtual log_index < shard inclusion_proof.log_index must fail even without a log key,
    // and forged virtual log_index > shard inclusion_proof.log_index must fail SET verification with a pinned key.
    let mut bad_locator = bundle.clone();
    bad_locator.rekor.as_mut().unwrap().log_index = 1;
    assert!(!verify_attestation_bundle(
        &bad_locator,
        &tree_oid,
        false,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
    )
    .is_valid());
    let mut forged_virtual_locator = bundle.clone();
    forged_virtual_locator.rekor.as_mut().unwrap().log_index = 999;
    assert!(!verify_attestation_bundle_with_log_key(
        &forged_virtual_locator,
        &tree_oid,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
        Some(&mock_log_vk),
    )
    .is_valid());

    // Rekor URL containing credentials (userinfo) must be rejected.
    assert!(validate_and_sanitize_rekor_url("https://user:secret@rekor.sigstage.dev").is_err());

    // Rekor server returning a corrupt inclusion proof must NOT be stored as Anchored;
    // it must degrade to UnanchoredLocalOnly with a validation error.
    let (bad_rekor_url, _, _) = spawn_mock_rekor_server(ts, true);
    let bad_rekor_cfg = RekorConfig {
        base_url: bad_rekor_url,
        connect_timeout: Duration::from_secs(2),
        request_timeout: Duration::from_secs(2),
        offline: false,
        allow_loopback_http: true,
    };
    let degraded = attest_commit(
        repo_str,
        &head,
        &note,
        SigningMode::EphemeralEd25519,
        None,
        None,
        &bad_rekor_cfg,
    )
    .expect("corrupt proof must degrade gracefully");
    assert_eq!(degraded.status, AttestationStatus::UnanchoredLocalOnly);
    assert!(degraded.rekor.is_none());
    assert!(degraded
        .anchor_error
        .as_deref()
        .unwrap_or("")
        .contains("failed validation"));

    // Tamper 1: wrong tree_oid (owner decision 10).
    let wrong_tree = "f".repeat(tree_oid.len());
    assert!(!verify_attestation_bundle(
        &bundle,
        &wrong_tree,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS
    )
    .is_valid());

    // Tamper 2: altered verdict.
    let mut bad_verdict = bundle.clone();
    let raw = B64.decode(&bad_verdict.dsse.payload).unwrap();
    let altered = String::from_utf8_lossy(&raw).replace("passed", "failed");
    bad_verdict.dsse.payload = B64.encode(altered.as_bytes());
    assert!(!verify_attestation_bundle(
        &bad_verdict,
        &tree_oid,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS
    )
    .is_valid());

    // Tamper 3: forged public key.
    let mut bad_key = bundle.clone();
    let rogue = SigningKey::from_bytes(&[0x55; 32]);
    bad_key.public_key_pem = encode_ed25519_spki_pem(&rogue.verifying_key());
    assert!(
        !verify_attestation_bundle(&bad_key, &tree_oid, true, DEFAULT_MAX_TIMESTAMP_SKEW_SECS)
            .is_valid()
    );

    // Tamper 4: backdated timestamp.
    let mut backdated = bundle.clone();
    backdated.rekor.as_mut().unwrap().integrated_time = ts + 10_000;
    assert!(!verify_attestation_bundle(
        &backdated,
        &tree_oid,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS
    )
    .is_valid());

    // Tamper 5: corrupted Merkle inclusion proof.
    let mut bad_proof = bundle.clone();
    bad_proof.rekor.as_mut().unwrap().inclusion_proof.hashes[0] = "a".repeat(64);
    assert!(!verify_attestation_bundle(
        &bad_proof,
        &tree_oid,
        true,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS
    )
    .is_valid());

    // Offline fallback: closed port must NOT fail attest_commit; degrades to unanchored_local_only.
    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let unreachable_cfg = RekorConfig {
        base_url: format!("http://127.0.0.1:{closed_port}"),
        connect_timeout: Duration::from_millis(500),
        request_timeout: Duration::from_millis(1000),
        offline: false,
        allow_loopback_http: true,
    };
    let offline_bundle = attest_commit(
        repo_str,
        &head,
        &note,
        SigningMode::EphemeralEd25519,
        None,
        None,
        &unreachable_cfg,
    )
    .expect("offline fallback must not fail commit");
    assert_eq!(
        offline_bundle.status,
        AttestationStatus::UnanchoredLocalOnly
    );
    assert!(offline_bundle.rekor.is_none());
    assert!(offline_bundle.anchor_error.is_some());

    // Fail-closed when require_rekor = true; allowed as UnanchoredLocalOnly when require_rekor = false.
    let stored = read_attestation_bundle(dir.path(), &head).unwrap().unwrap();
    assert!(
        !verify_attestation_bundle(&stored, &tree_oid, true, DEFAULT_MAX_TIMESTAMP_SKEW_SECS)
            .is_valid()
    );
    assert!(matches!(
        verify_attestation_bundle(&stored, &tree_oid, false, DEFAULT_MAX_TIMESTAMP_SKEW_SECS),
        VerificationOutcome::UnanchoredLocalOnly { .. }
    ));

    // Direct DSSE verification still passes for local-only bundle.
    verify_dsse_in_toto(&stored.dsse, &stored.public_key_pem, &tree_oid).expect("valid dsse");
}

#[test]
fn rewrite_resilient_hunk_attribution_and_blame_overlay() {
    let _lock = env_lock().lock().unwrap();
    let _guard = EnvGuard::set(Some("1"));

    let dir = init_temp_repo();
    let repo_str = dir.path().to_str().unwrap();
    let seed = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Turn checkpoint with agent-authored hunks.
    std::fs::write(
        dir.path().join("lib.rs"),
        "pub fn base() -> i32 { 1 }\npub fn agent_one() -> i32 { 10 }\npub fn agent_two() -> i32 { 20 }\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "lib.rs"]);
    let cp_tree = run_git(dir.path(), &["write-tree"]);
    let cp_commit = run_git(
        dir.path(),
        &[
            "commit-tree",
            &cp_tree,
            "-p",
            &seed,
            "-m",
            "turn checkpoint\n\nWaylode-Session: sess-agent-42\n",
        ],
    );
    run_git(
        dir.path(),
        &[
            "update-ref",
            "refs/gitpulse/turns/test/0000000000000001",
            &cp_commit,
        ],
    );

    // Human appends a human hunk before committing (mixed commit).
    std::fs::write(
        dir.path().join("lib.rs"),
        "pub fn base() -> i32 { 1 }\npub fn agent_one() -> i32 { 10 }\npub fn agent_two() -> i32 { 20 }\n// spacer\npub fn human_three() -> i32 { 30 }\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "lib.rs"]);
    run_git(dir.path(), &["commit", "-m", "mixed commit"]);
    let mixed_sha = run_git(dir.path(), &["rev-parse", "HEAD"]);

    let attr_note = attribute_commit(repo_str, &mixed_sha).expect("attribute");
    assert!(!attr_note.files.is_empty());

    // Also attach an offline attestation so blame overlay shows both attribution & attestation.
    let note = VerificationNote {
        verdict: "passed".into(),
        verified_at: now_secs(),
        checked_by: "test".into(),
        task_id: None,
        details: None,
        tree_oid: None,
    };
    let offline_cfg = RekorConfig {
        offline: true,
        ..RekorConfig::default()
    };
    attest_commit(
        repo_str,
        &mixed_sha,
        &note,
        SigningMode::EphemeralEd25519,
        None,
        None,
        &offline_cfg,
    )
    .expect("attest");

    let blame = GitReader::get_file_blame(repo_str, "lib.rs", None).expect("blame");
    assert_eq!(blame.len(), 5);
    assert_eq!(
        blame[1].provenance_actor.as_deref(),
        Some(ActorKind::Agent.as_str())
    );
    assert_eq!(
        blame[1].provenance_session_id.as_deref(),
        Some("sess-agent-42")
    );
    assert_eq!(
        blame[1].attestation_status.as_deref(),
        Some("unanchored_local_only")
    );

    // Delete turn checkpoint ref and cherry-pick onto another branch: attribution still survives!
    run_git(
        dir.path(),
        &[
            "update-ref",
            "-d",
            "refs/gitpulse/turns/test/0000000000000001",
        ],
    );
    run_git(dir.path(), &["checkout", "-b", "other", &seed]);
    std::fs::write(dir.path().join("other.txt"), "unrelated\n").unwrap();
    run_git(dir.path(), &["add", "other.txt"]);
    run_git(dir.path(), &["commit", "-m", "other"]);
    run_git(dir.path(), &["cherry-pick", &mixed_sha]);
    let cherry_sha = run_git(dir.path(), &["rev-parse", "HEAD"]);
    let cherry_note = project_commit_attribution(dir.path(), &cherry_sha).expect("project cherry");
    write_attribution_note(dir.path(), &cherry_sha, &cherry_note).expect("write cherry");

    let cherry_blame =
        GitReader::get_file_blame(repo_str, "lib.rs", Some(&cherry_sha)).expect("cherry blame");
    assert_eq!(cherry_blame[1].provenance_actor.as_deref(), Some("agent"));
    assert_eq!(
        cherry_blame[1].provenance_session_id.as_deref(),
        Some("sess-agent-42")
    );
    // Owner decision 10: rewritten commit has NO attestation carried over!
    assert_eq!(
        cherry_blame[1].attestation_status.as_deref(),
        Some("absent")
    );
}

#[test]
fn blame_overlay_uses_origin_coordinates_after_line_shift_and_rename() {
    let _lock = env_lock().lock().unwrap();
    let _guard = EnvGuard::set(Some("1"));

    let dir = init_temp_repo();
    let repo_str = dir.path().to_str().unwrap();
    let seed = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Commit 1: agent authors lines 2-3 in orig.rs via turn checkpoint.
    std::fs::write(
        dir.path().join("orig.rs"),
        "pub fn header() {}\npub fn agent_alpha() -> i32 { 101 }\npub fn agent_beta() -> i32 { 202 }\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "orig.rs"]);
    let cp_tree = run_git(dir.path(), &["write-tree"]);
    let cp_commit = run_git(
        dir.path(),
        &[
            "commit-tree",
            &cp_tree,
            "-p",
            &seed,
            "-m",
            "turn checkpoint\n\nWaylode-Session: sess-origin\n",
        ],
    );
    run_git(
        dir.path(),
        &[
            "update-ref",
            "refs/gitpulse/turns/test/0000000000000001",
            &cp_commit,
        ],
    );
    run_git(dir.path(), &["commit", "-m", "agent adds orig.rs"]);
    let commit1 = run_git(dir.path(), &["rev-parse", "HEAD"]);
    attribute_commit(repo_str, &commit1).expect("attribute commit1");

    // Commit 2: human renames orig.rs -> renamed.rs AND inserts 3 human lines at the top,
    // shifting agent_alpha from line 2 -> line 5 and agent_beta from line 3 -> line 6.
    run_git(dir.path(), &["mv", "orig.rs", "renamed.rs"]);
    std::fs::write(
        dir.path().join("renamed.rs"),
        "// top 1\n// top 2\n// top 3\npub fn header() {}\npub fn agent_alpha() -> i32 { 101 }\npub fn agent_beta() -> i32 { 202 }\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "renamed.rs"]);
    run_git(dir.path(), &["commit", "-m", "human renames and shifts"]);
    let commit2 = run_git(dir.path(), &["rev-parse", "HEAD"]);
    attribute_commit(repo_str, &commit2).expect("attribute commit2");

    // Blame on renamed.rs at HEAD must map shifted lines 5 and 6 back to orig.rs:2-3 -> Agent / sess-origin,
    // and top lines 1-3 -> Human (not misattributed to orig.rs:2-3!).
    let blame = GitReader::get_file_blame(repo_str, "renamed.rs", None).expect("blame renamed.rs");
    assert_eq!(blame.len(), 6);
    assert_eq!(
        blame[0].provenance_actor.as_deref(),
        Some(ActorKind::Human.as_str())
    );
    assert_eq!(
        blame[1].provenance_actor.as_deref(),
        Some(ActorKind::Human.as_str())
    );
    assert_eq!(
        blame[2].provenance_actor.as_deref(),
        Some(ActorKind::Human.as_str())
    );
    assert_eq!(
        blame[4].provenance_actor.as_deref(),
        Some(ActorKind::Agent.as_str())
    );
    assert_eq!(
        blame[4].provenance_session_id.as_deref(),
        Some("sess-origin")
    );
    assert_eq!(
        blame[5].provenance_actor.as_deref(),
        Some(ActorKind::Agent.as_str())
    );
    assert_eq!(
        blame[5].provenance_session_id.as_deref(),
        Some("sess-origin")
    );
}

#[test]
fn enrich_blame_lines_enforces_budget_before_cloning_session_ids() {
    let _lock = env_lock().lock().unwrap();
    let _guard = EnvGuard::set(Some("1"));

    let dir = init_temp_repo();
    let repo_str = dir.path().to_str().unwrap();
    std::fs::write(dir.path().join("budget.rs"), "line1\nline2\nline3\n").unwrap();
    run_git(dir.path(), &["add", "budget.rs"]);
    run_git(dir.path(), &["commit", "-m", "add budget.rs"]);
    let sha = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Write an attribution note with a very large session_id.
    let huge_session = "s".repeat(2048);
    let note = HunkAttributionNote {
        schema_version: 1,
        commit_sha: sha.clone(),
        tree_oid: run_git(dir.path(), &["rev-parse", "HEAD^{tree}"]),
        files: vec![FileAttribution {
            path: "budget.rs".into(),
            hunks: vec![HunkAttribution {
                start_line: 1,
                end_line: 3,
                actor: ActorKind::Agent,
                session_id: Some(huge_session),
                checkpoint_ref: None,
                hunk_fingerprint: "0".repeat(64),
                line_fingerprints: vec![],
                match_ratio_bps: 10_000,
            }],
        }],
    };
    write_attribution_note(dir.path(), &sha, &note).expect("write note");

    // Get real BlameLine entries (with env enabled, normal budget succeeds).
    let mut blame = GitReader::get_file_blame(repo_str, "budget.rs", None).expect("normal blame");
    assert_eq!(blame.len(), 3);
    let origins: Vec<BlameOrigin> = (1..=3)
        .map(|line_no| BlameOrigin {
            path: "budget.rs".into(),
            line_no,
        })
        .collect();

    // Clear provenance fields and re-run enrichment with a tight budget that cannot fit 3 x 2048 bytes.
    for line in &mut blame {
        line.provenance_actor = None;
        line.provenance_session_id = None;
        line.attestation_status = None;
    }
    let err = enrich_blame_lines(dir.path(), "budget.rs", Some(&origins), &mut blame, 1024)
        .expect_err("enrichment must fail when session_id cloning exceeds budget");
    let err_dbg = format!("{err:?}");
    assert!(
        err_dbg.contains("budget") || err_dbg.contains("Budget"),
        "expected budget error, got: {err_dbg}"
    );
}

#[test]
fn multi_session_turn_checkpoints_same_parent_do_not_steal_credit() {
    let _lock = env_lock().lock().unwrap();
    let _guard = EnvGuard::set(Some("1"));

    let dir = init_temp_repo();
    let repo_str = dir.path().to_str().unwrap();
    let seed = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Session A edits file_a.rs at t = 1_700_000_100 (parent = seed).
    std::fs::write(
        dir.path().join("file_a.rs"),
        "pub fn from_a() -> i32 { 1 }\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "file_a.rs"]);
    let tree_a = run_git(dir.path(), &["write-tree"]);
    let cp_a = {
        let out = Command::new("git")
            .args([
                "commit-tree",
                &tree_a,
                "-p",
                &seed,
                "-m",
                "turn A\n\nWaylode-Session: sess-A\n",
            ])
            .current_dir(dir.path())
            .env("GIT_COMMITTER_DATE", "1700000100 +0000")
            .env("GIT_AUTHOR_DATE", "1700000100 +0000")
            .output_locked()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    run_git(
        dir.path(),
        &[
            "update-ref",
            "refs/gitpulse/turns/sess-a/0000000000000001",
            &cp_a,
        ],
    );

    // Session B later edits file_b.rs at t = 1_700_000_200 while file_a.rs is still in the working tree
    // (same parent = seed). Session B's snapshot contains both file_a.rs and file_b.rs,
    // but Session B must NOT steal credit for file_a.rs from Session A.
    std::fs::write(
        dir.path().join("file_b.rs"),
        "pub fn from_b() -> i32 { 2 }\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "file_b.rs"]);
    let tree_b = run_git(dir.path(), &["write-tree"]);
    let cp_b = {
        let out = Command::new("git")
            .args([
                "commit-tree",
                &tree_b,
                "-p",
                &seed,
                "-m",
                "turn B\n\nWaylode-Session: sess-B\n",
            ])
            .current_dir(dir.path())
            .env("GIT_COMMITTER_DATE", "1700000200 +0000")
            .env("GIT_AUTHOR_DATE", "1700000200 +0000")
            .output_locked()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    run_git(
        dir.path(),
        &[
            "update-ref",
            "refs/gitpulse/turns/sess-b/0000000000000001",
            &cp_b,
        ],
    );

    run_git(
        dir.path(),
        &["commit", "-m", "combined multi-session commit"],
    );
    let head = run_git(dir.path(), &["rev-parse", "HEAD"]);

    let note = attribute_commit(repo_str, &head).expect("attribute multi-session commit");
    let file_a = note
        .files
        .iter()
        .find(|f| f.path == "file_a.rs")
        .expect("file_a.rs attributed");
    let file_b = note
        .files
        .iter()
        .find(|f| f.path == "file_b.rs")
        .expect("file_b.rs attributed");

    assert_eq!(file_a.hunks[0].actor, ActorKind::Agent);
    assert_eq!(file_a.hunks[0].session_id.as_deref(), Some("sess-A"));
    assert_eq!(file_b.hunks[0].actor, ActorKind::Agent);
    assert_eq!(file_b.hunks[0].session_id.as_deref(), Some("sess-B"));
}

#[test]
fn cross_file_single_line_brace_is_not_misattributed_to_agent() {
    let _lock = env_lock().lock().unwrap();
    let _guard = EnvGuard::set(Some("1"));

    let dir = init_temp_repo();
    let repo_str = dir.path().to_str().unwrap();
    let seed = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Turn checkpoint from an agent creates agent_file.rs containing a common closing brace `}`.
    std::fs::write(
        dir.path().join("agent_file.rs"),
        "pub fn helper() {\n    let x = 1;\n}\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "agent_file.rs"]);
    let cp_tree = run_git(dir.path(), &["write-tree"]);
    let cp_commit = run_git(
        dir.path(),
        &[
            "commit-tree",
            &cp_tree,
            "-p",
            &seed,
            "-m",
            "turn\n\nWaylode-Session: sess-agent\n",
        ],
    );
    run_git(
        dir.path(),
        &[
            "update-ref",
            "refs/gitpulse/turns/test/0000000000000001",
            &cp_commit,
        ],
    );

    // Human creates an unrelated file that happens to contain `}` on its own line.
    std::fs::write(
        dir.path().join("human_file.rs"),
        "pub fn human_only() {\n    let y = 99;\n}\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "human_file.rs"]);
    run_git(
        dir.path(),
        &["commit", "-m", "agent + human unrelated file"],
    );
    let head = run_git(dir.path(), &["rev-parse", "HEAD"]);

    let note = attribute_commit(repo_str, &head).expect("attribute");
    let human_file = note
        .files
        .iter()
        .find(|f| f.path == "human_file.rs")
        .expect("human_file.rs present");
    for hunk in &human_file.hunks {
        assert_eq!(
            hunk.actor,
            ActorKind::Human,
            "human_file.rs hunk {}-{} must remain Human, not misattributed to Agent",
            hunk.start_line,
            hunk.end_line
        );
    }
}
