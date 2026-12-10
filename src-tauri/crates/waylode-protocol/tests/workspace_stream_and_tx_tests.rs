//! Tests for `FrameClass::Workspace` resumable chunked streaming, `SubagentSummary.attention_observed`,
//! canonical workspace transaction plan hashing, and P-256 `SignedWorkspaceTxCommit` verification.

use p256::ecdsa::SigningKey as P256SigningKey;
use waylode_protocol::canonical::{workspace_tx_plan_sha256_hex, workspace_tx_signing_bytes};
use waylode_protocol::crypto::{
    ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
    sign_workspace_tx_commit_software, verify_workspace_tx_commit, x25519_public_from_secret,
    NoiseHandshake, RevocationPolicy, MAX_TUNNEL_PLAINTEXT_BYTES,
};
use waylode_protocol::wire::{
    BlastRadiusSummary, ControlPlaneEvent, DeviceKind, DiffHunkFile, FrameClass,
    SignedWorkspaceTxCommit, SubagentSummary, WorkspaceInspectionPayload, WorkspacePlannedStep,
    WorkspaceRecipeKind, WorkspaceStepKind, WorkspaceStreamKind, MAX_WORKSPACE_FRAME_BYTES,
};
use waylode_protocol::workspace_stream::{chunk_workspace_payload, WorkspaceStreamAssembler};
use waylode_protocol::ProtocolError;

fn p256_keypair(scalar: [u8; 32]) -> ([u8; 32], Vec<u8>) {
    let sk = P256SigningKey::from_bytes((&scalar).into()).unwrap();
    let vk = sk.verifying_key().to_sec1_point(true);
    (scalar, vk.as_bytes().to_vec())
}

#[test]
fn large_diff_and_blast_radius_streams_over_workspace_chunks_and_noise_ik() {
    // Build a >128 KiB multi-file unified diff payload (well above 64 KiB single control frame).
    let mut diff_files = Vec::new();
    for idx in 0..24 {
        let mut unified = String::new();
        unified.push_str(&format!(
            "--- a/src/module_{idx}.rs\n+++ b/src/module_{idx}.rs\n@@ -1,60 +1,60 @@\n"
        ));
        for line in 0..80 {
            unified.push_str(&format!(
                "-let old_value_{line} = compute_legacy_state({idx}, {line});\n"
            ));
            unified.push_str(&format!(
                "+let new_value_{line} = compute_transactional_state({idx}, {line});\n"
            ));
        }
        diff_files.push(DiffHunkFile {
            path: format!("src/module_{idx}.rs"),
            additions: 80,
            deletions: 80,
            unified_diff: unified,
            truncated: false,
        });
    }

    let payload = WorkspaceInspectionPayload {
        session_key: "sess_large_diff".to_string(),
        repo_path: "/Users/dev/repos/gitpulse".to_string(),
        branch: Some("feat/tx-broker".to_string()),
        dirty_files: diff_files.len() as u32,
        diff_files,
        blast_radius: Some(BlastRadiusSummary {
            target_symbol: "WorkspaceTransactionBroker::execute_signed_plan".to_string(),
            impacted_files: vec![
                "src-tauri/src/remote/workspace_broker.rs".to_string(),
                "src-tauri/src/remote/tunnel.rs".to_string(),
            ],
            direct_callers: 4,
            affected_tests: vec!["workspace_stream_and_tx_tests".to_string()],
            unattributed_count: 0,
            walk_incomplete: false,
            truncated: false,
        }),
        generated_at_ms: 1_800_000_000_000,
    };

    let raw_size = serde_json::to_vec(&payload).unwrap().len();
    assert!(
        raw_size > 128 * 1024,
        "test fixture should exceed 128 KiB, got {raw_size}"
    );

    let chunks = chunk_workspace_payload(
        "ws_stream_1",
        "req_inspect_1",
        WorkspaceStreamKind::WorkspaceBundle,
        &payload,
        None,
    )
    .unwrap();
    assert!(chunks.len() >= 4, "expected multiple chunks");
    assert_eq!(
        FrameClass::Workspace,
        serde_json::from_str("\"workspace\"").unwrap()
    );

    // Pair a Noise IK tunnel and verify every encrypted chunk fits MAX_WORKSPACE_FRAME_BYTES
    // and enforces replay protection.
    let now = 1_800_000_000;
    let id_seed = [0x11u8; 32];
    let id_pub = ed25519_public_from_secret(&id_seed);
    let host_x_secret = [0x22u8; 32];
    let host_x_pub = x25519_public_from_secret(&host_x_secret);
    let mob_x_secret = [0x33u8; 32];
    let mob_x_pub = x25519_public_from_secret(&mob_x_secret);
    let mob_ed_pub = ed25519_public_from_secret(&[0x44u8; 32]);
    let mob_cert = issue_device_certificate(
        &id_seed,
        "mob_1",
        DeviceKind::Mobile,
        "iPhone",
        &mob_ed_pub,
        &mob_x_pub,
        None,
        now - 60,
        now + 3600,
    )
    .unwrap();
    let rev = issue_revocation_list(&id_seed, 1, now - 60, now + 3600, vec![]).unwrap();
    let stream_id = "host_1:1";
    let mut init =
        NoiseHandshake::new_initiator_pinned(&mob_x_secret, &host_x_pub, stream_id, 1).unwrap();
    let mut resp = NoiseHandshake::new_responder(
        &host_x_secret,
        &mob_cert,
        &id_pub,
        RevocationPolicy::Enforced {
            list: &rev,
            min_version: 1,
        },
        now,
        stream_id,
        1,
    )
    .unwrap();
    let msg1 = init.write_message(&[]).unwrap();
    let _ = resp.read_message(&msg1).unwrap();
    let msg2 = resp.write_message(&[]).unwrap();
    let _ = init.read_message(&msg2).unwrap();
    let mut host_tx = resp.into_transport().unwrap();
    let mut mob_rx = init.into_transport().unwrap();

    // Simulate interruption after chunk 1, then resume from chunk 2 onward.
    let mut assembler: Option<WorkspaceStreamAssembler> = None;
    for chunk in chunks.iter().take(2) {
        let ev = ControlPlaneEvent::WorkspaceStreamChunk {
            chunk: chunk.clone(),
        };
        let plain = serde_json::to_vec(&ev).unwrap();
        assert!(plain.len() <= MAX_TUNNEL_PLAINTEXT_BYTES);
        let wire_ct = host_tx.encrypt(&plain).unwrap();
        assert!(wire_ct.len() <= MAX_WORKSPACE_FRAME_BYTES);
        let decrypted = mob_rx.decrypt(&wire_ct).unwrap();
        // Replay of the exact Noise transport ciphertext MUST fail.
        assert!(matches!(
            mob_rx.decrypt(&wire_ct),
            Err(ProtocolError::ReplayDetected { .. })
        ));
        let ControlPlaneEvent::WorkspaceStreamChunk { chunk: decoded } =
            serde_json::from_slice(&decrypted).unwrap()
        else {
            panic!("expected WorkspaceStreamChunk");
        };
        match &mut assembler {
            None => assembler = Some(WorkspaceStreamAssembler::from_first_chunk(&decoded).unwrap()),
            Some(a) => a.push_chunk(&decoded).unwrap(),
        }
    }

    let asm = assembler.as_mut().unwrap();
    assert!(!asm.is_complete());
    let resume_after = asm.highest_contiguous_chunk().unwrap();
    assert_eq!(resume_after, 1);

    // Duplicate chunk push MUST fail with ReplayDetected.
    assert!(matches!(
        asm.push_chunk(&chunks[1]),
        Err(ProtocolError::ReplayDetected { .. })
    ));

    // Request remaining chunks via resume_after_chunk.
    let resumed = chunk_workspace_payload(
        "ws_stream_1",
        "req_inspect_2",
        WorkspaceStreamKind::WorkspaceBundle,
        &payload,
        Some(resume_after),
    )
    .unwrap();
    assert_eq!(resumed[0].chunk_index, 2);
    for chunk in resumed {
        asm.push_chunk(&chunk).unwrap();
    }

    assert!(asm.is_complete());
    let reassembled = asm.finish_payload().unwrap();
    assert_eq!(reassembled, payload);
}

#[test]
fn workspace_tx_plan_p256_signature_verification_and_deny_unknown_fields() {
    let now = 1_800_000_000;
    let id_seed = [0x55u8; 32];
    let id_pub = ed25519_public_from_secret(&id_seed);
    let mob_ed_pub = ed25519_public_from_secret(&[0x66u8; 32]);
    let mob_x_pub = x25519_public_from_secret(&[0x77u8; 32]);
    let (p256_secret, p256_pub) = p256_keypair([0x88u8; 32]);

    let mob_cert = issue_device_certificate(
        &id_seed,
        "mob_iphone",
        DeviceKind::Mobile,
        "iPhone 16 Pro",
        &mob_ed_pub,
        &mob_x_pub,
        Some(&p256_pub),
        now - 60,
        now + 3600,
    )
    .unwrap();
    let rev_clean = issue_revocation_list(&id_seed, 2, now - 60, now + 3600, vec![]).unwrap();
    let rev_revoked = issue_revocation_list(
        &id_seed,
        3,
        now - 60,
        now + 3600,
        vec!["mob_iphone".to_string()],
    )
    .unwrap();

    let steps = vec![
        WorkspacePlannedStep {
            step_index: 0,
            kind: WorkspaceStepKind::AgentStop,
            label: "Stop coding agent".to_string(),
            command_preview: "runner stop sess_1".to_string(),
            rollback_hint: "Agent remains stopped on rollback".to_string(),
        },
        WorkspacePlannedStep {
            step_index: 1,
            kind: WorkspaceStepKind::GitStashSave,
            label: "Stash uncommitted edits".to_string(),
            command_preview: "git stash push -u -m \"waylode: safe stop\"".to_string(),
            rollback_hint: "git stash pop if a subsequent step fails".to_string(),
        },
        WorkspacePlannedStep {
            step_index: 2,
            kind: WorkspaceStepKind::GitVerifyClean,
            label: "Verify clean worktree".to_string(),
            command_preview: "git status --porcelain".to_string(),
            rollback_hint: "Read-only verification".to_string(),
        },
    ];

    let plan_hash = workspace_tx_plan_sha256_hex(
        "host_mac_1",
        "tx_001",
        "sess_1",
        "/repo",
        "/repo",
        WorkspaceRecipeKind::SafeStopAndStash,
        Some("main"),
        Some("abcdef1234567890"),
        &steps,
    )
    .unwrap();
    assert_eq!(plan_hash.len(), 64);

    let signing_bytes = workspace_tx_signing_bytes(
        "host_mac_1",
        "tx_001",
        "sess_1",
        &plan_hash,
        "nonce_abc",
        now - 5,
        now + 300,
    )
    .unwrap();
    assert!(signing_bytes.starts_with(b"gitpulse-workspace-tx/v1\n"));

    let signed = sign_workspace_tx_commit_software(
        &p256_secret,
        "mob_iphone",
        "host_mac_1",
        "tx_001",
        "sess_1",
        &plan_hash,
        "nonce_abc",
        now - 5,
        now + 300,
    )
    .unwrap();

    // Valid signature passes.
    verify_workspace_tx_commit(
        &signed,
        &mob_cert,
        &id_pub,
        "host_mac_1",
        "tx_001",
        "sess_1",
        &plan_hash,
        RevocationPolicy::Enforced {
            list: &rev_clean,
            min_version: 2,
        },
        now,
    )
    .unwrap();

    // Tampered plan_sha256 fails closed.
    let err = verify_workspace_tx_commit(
        &signed,
        &mob_cert,
        &id_pub,
        "host_mac_1",
        "tx_001",
        "sess_1",
        &"0".repeat(64),
        RevocationPolicy::Enforced {
            list: &rev_clean,
            min_version: 2,
        },
        now,
    )
    .unwrap_err();
    assert!(matches!(err, ProtocolError::BindingMismatch(_)));

    // Revoked device fails closed.
    let err = verify_workspace_tx_commit(
        &signed,
        &mob_cert,
        &id_pub,
        "host_mac_1",
        "tx_001",
        "sess_1",
        &plan_hash,
        RevocationPolicy::Enforced {
            list: &rev_revoked,
            min_version: 3,
        },
        now,
    )
    .unwrap_err();
    assert!(matches!(err, ProtocolError::Revoked(_)));

    // deny_unknown_fields rejects smuggled extra fields.
    let mut json_val = serde_json::to_value(&signed).unwrap();
    json_val["override_steps"] = serde_json::json!(["rm -rf /"]);
    let smuggled: Result<SignedWorkspaceTxCommit, _> = serde_json::from_value(json_val);
    assert!(smuggled.is_err());
}

#[test]
fn subagent_summary_attention_observed_round_trips() {
    let sub = SubagentSummary {
        agent_id: "sub_9".to_string(),
        parent_session_id: "sess_1".to_string(),
        kind: "worker".to_string(),
        status: "running".to_string(),
        label: Some("diff-worker".to_string()),
        started_at_ms: 1000,
        updated_at_ms: 2000,
        attention_observed: Some(false),
    };
    let encoded = serde_json::to_string(&sub).unwrap();
    assert!(encoded.contains("\"attention_observed\":false"));
    let decoded: SubagentSummary = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.attention_observed, Some(false));
}
