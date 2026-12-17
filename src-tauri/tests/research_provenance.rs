//! Integration tests for Study 004: feature-gated DSSE `in-toto` + Sigstore
//! Rekor provenance attestations and rewrite-resilient hunk attribution.
//!
//! Compiled only when `--features research-code-provenance` is enabled.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::engine::provenance::VerificationNote;
use waylode_lib::engine::research_provenance::attribution::{
    project_commit_attribution, write_attribution_note, ActorKind,
};
use waylode_lib::engine::research_provenance::dsse::{
    build_verification_statement, encode_ed25519_spki_pem, hex_encode, sha256_hex, sign_statement,
    verify_dsse_in_toto, OidcIdentity, SigningMode,
};
use waylode_lib::engine::research_provenance::rekor::{
    build_hashedrekord_request, canonical_dsse_bytes, rfc6962_leaf_hash, rfc6962_node_hash,
    verify_attestation_bundle, verify_rfc6962_inclusion_proof, AttestationStatus, RekorConfig,
    VerificationOutcome, DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
};
use waylode_lib::engine::research_provenance::{
    attest_commit, attribute_commit, read_attestation_bundle, verify_commit,
    RESEARCH_PROVENANCE_ENV,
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
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/study004-tests");
    std::fs::create_dir_all(&base).expect("create target/study004-tests");
    let dir = tempfile::tempdir_in(&base).expect("tempdir");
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
/// inclusion proof over a 5-leaf Merkle tree containing the submitted entry.
fn spawn_mock_rekor_server(integrated_time: i64) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock rekor");
    let addr = listener.local_addr().unwrap();
    let captured_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_clone = Arc::clone(&captured_bodies);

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
            let (root, hashes) = build_rfc6962_tree_and_proof(&leaves, leaf_idx);
            let root_hex = hex_encode(&root);
            let root_b64 = B64.encode(root);
            let checkpoint = format!(
                "rekor.mock.local - 1\n{}\n{}\n\n— rekor.mock.local AAAA\n",
                leaves.len(),
                root_b64
            );
            let resp_json = serde_json::json!({
                "24296fb24b8ad77a000000000000000000000000000000000000000000000003": {
                    "body": B64.encode(body.as_bytes()),
                    "integratedTime": integrated_time,
                    "logID": "c0d23d6ad406973f9559f3ba2d1ca01f84147d8ffc5b8445c224f98b9591801d",
                    "logIndex": leaf_idx as u64,
                    "verification": {
                        "signedEntryTimestamp": B64.encode(b"mock-set"),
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

    (format!("http://{addr}"), captured_bodies)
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

    let (mock_url, captured) = spawn_mock_rekor_server(ts);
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

    // Offline verification with require_rekor = true must pass.
    let outcome = verify_commit(repo_str, &head, true).expect("verify");
    assert!(matches!(
        outcome,
        VerificationOutcome::VerifiedAnchored { log_index: 3, .. }
    ));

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
