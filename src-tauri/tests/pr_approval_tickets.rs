// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for single-use Ed25519 PR write approval tickets:
//! - Cross-language parity with Go (`ComputePlanDigest` and `CanonicalSigningMessage`)
//!   across all 5 action types (`create`, `review`, `api_mutation`, `merge`, `close`).
//! - Mandatory `head_oid` pinning on `merge` and `close`.
//! - End-to-end Rust -> `manvi serve --posture host --approval-public-key` verification
//!   against the Manvi under test, from the day the pinned contract takes tickets.

mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use ed25519_dalek::{Signature, SigningKey, Verifier as _};
use waylode_lib::harness::approval_ticket::{
    compute_plan_digest, key_id_for_public_key, sign_approval_ticket, ApprovalTicket, BulkPlanItem,
    APPROVAL_TICKET_VERSION, DEFAULT_DESKTOP_TICKET_TTL, DESKTOP_ISSUER,
};
use waylode_lib::harness::protocol::CONTRACT_TAKES_TICKETS;
use waylode_lib::procguard::LockedSpawn as _;

/// The Manvi the other suites use, or `None`, said aloud, when there is none or
/// the contract it is pinned to has no tickets yet.
fn manvi_that_takes_tickets() -> Option<String> {
    if !CONTRACT_TAKES_TICKETS {
        eprintln!("SKIPPED: the pinned Manvi contract has no approval tickets");
        return None;
    }
    let manvi = waylode_lib::harness::sidecar::resolve_binary();
    if manvi.is_none() {
        assert_ne!(
            std::env::var("GITPULSE_REQUIRE_MANVI").as_deref(),
            Ok("1"),
            "this check needs a Manvi and none was found"
        );
        eprintln!("SKIPPED: no Manvi was found");
    }
    manvi
}

#[test]
fn cross_language_parity_matches_go_golden_vectors_for_all_five_actions() {
    let repo = "acme/gitpulse";
    let oid = "0123456789abcdef0123456789abcdef01234567";
    let other_oid = "fedcba9876543210fedcba9876543210fedcba98";
    let items = vec![
        BulkPlanItem {
            number: 0,
            action: "create".into(),
            head_oid: String::new(),
            method: String::new(),
            delete_branch: false,
            comment: String::new(),
        },
        BulkPlanItem {
            number: 7,
            action: "review".into(),
            head_oid: String::new(),
            method: String::new(),
            delete_branch: false,
            comment: String::new(),
        },
        BulkPlanItem {
            number: 7,
            action: "api_mutation".into(),
            head_oid: oid.into(),
            method: String::new(),
            delete_branch: false,
            comment: String::new(),
        },
        BulkPlanItem {
            number: 42,
            action: "merge".into(),
            head_oid: oid.into(),
            method: "squash".into(),
            delete_branch: true,
            comment: String::new(),
        },
        BulkPlanItem {
            number: 43,
            action: "close".into(),
            head_oid: other_oid.into(),
            method: String::new(),
            delete_branch: false,
            comment: String::new(),
        },
    ];

    let digest = compute_plan_digest(repo, &items).expect("compute_plan_digest");
    // Exact SHA-256 hex digest verified in DevCouncil's TestApprovalTicketGoldenParityVectors.
    assert_eq!(
        digest,
        "2756d572654802f68690a5891386de1b327a8e4c53b4df1b3cba74952d3a4da3"
    );

    let ticket = ApprovalTicket {
        version: APPROVAL_TICKET_VERSION,
        ticket_id: "tkt_0102030405060708".into(),
        nonce: "00112233445566778899aabbccddeeff".into(),
        repo: repo.into(),
        plan_digest: digest.clone(),
        items,
        issued_at: "2026-12-27T12:00:00Z".into(),
        expires_at: "2026-12-27T12:05:00Z".into(),
        issued_by: DESKTOP_ISSUER.into(),
        key_id: "0123456789abcdef".into(),
        signature: String::new(),
    };
    let want_msg = format!(
        "waylode-approval-ticket-v1\n\
version=1\n\
ticket_id=tkt_0102030405060708\n\
nonce=00112233445566778899aabbccddeeff\n\
repo=acme/gitpulse\n\
plan_digest={digest}\n\
issued_at=2026-12-27T12:00:00Z\n\
expires_at=2026-12-27T12:05:00Z\n\
issued_by=human:waylode-desktop\n\
key_id=0123456789abcdef\n"
    );
    assert_eq!(
        String::from_utf8(ticket.canonical_signing_message()).unwrap(),
        want_msg
    );
}

#[test]
fn compute_plan_digest_requires_head_oid_for_merge_and_close_and_verifies_signature() {
    let key = SigningKey::from_bytes(&[7u8; 32]);
    assert_eq!(
        key_id_for_public_key(&key.verifying_key().to_bytes()).len(),
        16
    );

    assert!(compute_plan_digest(
        "acme/gitpulse",
        &[BulkPlanItem {
            number: 42,
            action: "merge".into(),
            head_oid: String::new(),
            method: "squash".into(),
            delete_branch: false,
            comment: String::new(),
        }]
    )
    .is_err());

    assert!(compute_plan_digest(
        "acme/gitpulse",
        &[BulkPlanItem {
            number: 43,
            action: "close".into(),
            head_oid: String::new(),
            method: String::new(),
            delete_branch: false,
            comment: String::new(),
        }]
    )
    .is_err());

    let ticket = sign_approval_ticket(
        &key,
        "acme/gitpulse",
        vec![BulkPlanItem {
            number: 42,
            action: "merge".into(),
            head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
            method: "squash".into(),
            delete_branch: false,
            comment: String::new(),
        }],
        DESKTOP_ISSUER,
        SystemTime::now(),
        DEFAULT_DESKTOP_TICKET_TTL,
    )
    .expect("sign_approval_ticket");

    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(&ticket.signature)
        .expect("decode base64 signature");
    let sig = Signature::from_slice(&sig_bytes).expect("Ed25519 signature");
    key.verifying_key()
        .verify(&ticket.canonical_signing_message(), &sig)
        .expect("Ed25519 signature must verify");
}

#[test]
fn rust_signed_tickets_verify_end_to_end_against_manvi_serve_binary() {
    let Some(manvi_bin) = manvi_that_takes_tickets() else {
        return;
    };

    let dir = tempfile::TempDir::new().expect("tempdir");
    let repo_dir = dir.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).expect("mkdir state");

    let key = SigningKey::from_bytes(&[0x42u8; 32]);
    let pub_b64 = base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes());

    let mut child = Command::new(&manvi_bin)
        .args([
            "serve",
            "--posture",
            "host",
            "--approval-public-key",
            &pub_b64,
        ])
        .current_dir(dir.path())
        .env("MANVI_HARNESS_INIT_ENABLED", "false")
        .env("MANVI_STATE_DIR", &state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("spawn manvi serve");

    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let mut req_id = 0u64;
    let mut call = |op: &str, params: serde_json::Value| -> serde_json::Value {
        req_id += 1;
        let frame = serde_json::json!({
            "id": format!("req-{req_id}"),
            "op": op,
            "params": params,
        });
        writeln!(stdin, "{frame}").expect("write frame");
        stdin.flush().expect("flush");
        let mut line = String::new();
        stdout.read_line(&mut line).expect("read response");
        serde_json::from_str(&line).expect("parse response json")
    };

    let hello = call("hello", serde_json::json!({ "protocol": 1 }));
    assert_eq!(hello["ok"], true, "hello failed: {hello}");

    let head_a = "0123456789abcdef0123456789abcdef01234567";
    let head_b = "fedcba9876543210fedcba9876543210fedcba98";
    let repo_root = repo_dir.to_string_lossy().to_string();

    // 1. All 5 PR write operations succeed across repeated runs with fresh signed tickets,
    //    and remain hard-blocked without a ticket or on nonce replay.
    let single_cases = [
        (
            "create",
            "gh pr create --title 'Fix' --body 'Body' --base main --head feat -R acme/gitpulse",
            vec![BulkPlanItem {
                number: 0,
                action: "create".into(),
                head_oid: String::new(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            }],
        ),
        (
            "review",
            "gh pr review 7 --approve --body 'LGTM' -R acme/gitpulse",
            vec![BulkPlanItem {
                number: 7,
                action: "review".into(),
                head_oid: head_a.into(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            }],
        ),
        (
            "api_mutation",
            "gh api --method POST repos/acme/gitpulse/pulls/7/reviews --input -",
            vec![BulkPlanItem {
                number: 7,
                action: "api_mutation".into(),
                head_oid: head_a.into(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            }],
        ),
        (
            "merge",
            "gh pr merge 42 --squash --match-head-commit 0123456789abcdef0123456789abcdef01234567 -R acme/gitpulse",
            vec![BulkPlanItem {
                number: 42,
                action: "merge".into(),
                head_oid: head_a.into(),
                method: "squash".into(),
                delete_branch: false,
                comment: String::new(),
            }],
        ),
        (
            "close",
            "gh pr close 43 --comment 'Superseded by #42' -R acme/gitpulse",
            vec![BulkPlanItem {
                number: 43,
                action: "close".into(),
                head_oid: head_b.into(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            }],
        ),
    ];

    for run in 0..3 {
        for (label, cmd, items) in &single_cases {
            let denied = call(
                "policy.check.command",
                serde_json::json!({ "root": repo_root, "command": cmd }),
            );
            assert_eq!(
                denied["result"]["action"], "deny",
                "run {run} {label} ticketless must deny"
            );
            assert_eq!(
                denied["result"]["severity"], "hard",
                "run {run} {label} ticketless must be hard"
            );

            let ticket = sign_approval_ticket(
                &key,
                "acme/gitpulse",
                items.clone(),
                DESKTOP_ISSUER,
                SystemTime::now(),
                DEFAULT_DESKTOP_TICKET_TTL,
            )
            .expect("sign ticket");
            let allowed = call(
                "policy.check.command",
                serde_json::json!({
                    "root": repo_root,
                    "command": cmd,
                    "approval_ticket": ticket,
                }),
            );
            assert_eq!(
                allowed["result"]["action"], "allow",
                "run {run} {label} signed must allow: {allowed}"
            );
            assert_eq!(allowed["result"]["ticket_id"], ticket.ticket_id);
            assert_eq!(allowed["result"]["key_id"], ticket.key_id);

            let replay = call(
                "policy.check.command",
                serde_json::json!({
                    "root": repo_root,
                    "command": cmd,
                    "approval_ticket": ticket,
                }),
            );
            assert_eq!(
                replay["result"]["action"], "deny",
                "run {run} {label} replay must deny"
            );
            assert_eq!(
                replay["result"]["severity"], "hard",
                "run {run} {label} replay must be hard"
            );
        }
    }

    // 2. Multi-item bulk execute_plan ticket authorizes merge + close once each.
    let bulk_ticket = sign_approval_ticket(
        &key,
        "acme/gitpulse",
        vec![
            BulkPlanItem {
                number: 42,
                action: "merge".into(),
                head_oid: head_a.into(),
                method: "squash".into(),
                delete_branch: true,
                comment: String::new(),
            },
            BulkPlanItem {
                number: 43,
                action: "close".into(),
                head_oid: head_b.into(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            },
        ],
        DESKTOP_ISSUER,
        SystemTime::now(),
        DEFAULT_DESKTOP_TICKET_TTL,
    )
    .expect("bulk ticket");

    let bulk_merge_cmd = "gh pr merge 42 --squash --delete-branch --match-head-commit 0123456789abcdef0123456789abcdef01234567 -R acme/gitpulse";
    let bulk_close_cmd = "gh pr close 43 --comment 'Superseded by #42' -R acme/gitpulse";
    for cmd in [bulk_merge_cmd, bulk_close_cmd] {
        let res = call(
            "policy.check.command",
            serde_json::json!({
                "root": repo_root,
                "command": cmd,
                "approval_ticket": bulk_ticket,
            }),
        );
        assert_eq!(
            res["result"]["action"], "allow",
            "bulk item must allow: {res}"
        );
        assert_eq!(res["result"]["ticket_id"], bulk_ticket.ticket_id);
    }
    let bulk_replay = call(
        "policy.check.command",
        serde_json::json!({
            "root": repo_root,
            "command": bulk_merge_cmd,
            "approval_ticket": bulk_ticket,
        }),
    );
    assert_eq!(
        bulk_replay["result"]["action"], "deny",
        "bulk replay must deny"
    );
    assert_eq!(bulk_replay["result"]["severity"], "hard");

    // 3. Negative security cases: expired, wrong head_oid, wrong PR number, unknown key, branch-pinned auto-fix.
    let expired_ticket = sign_approval_ticket(
        &key,
        "acme/gitpulse",
        single_cases[3].2.clone(),
        DESKTOP_ISSUER,
        SystemTime::now() - Duration::from_secs(600),
        Duration::from_secs(60),
    )
    .expect("expired ticket");
    let exp_res = call(
        "policy.check.command",
        serde_json::json!({
            "root": repo_root,
            "command": single_cases[3].1,
            "approval_ticket": expired_ticket,
        }),
    );
    assert_eq!(
        exp_res["result"]["action"], "deny",
        "expired ticket must deny"
    );
    assert_eq!(exp_res["result"]["severity"], "hard");

    let wrong_head_ticket = sign_approval_ticket(
        &key,
        "acme/gitpulse",
        vec![BulkPlanItem {
            number: 42,
            action: "merge".into(),
            head_oid: head_b.into(),
            method: "squash".into(),
            delete_branch: false,
            comment: String::new(),
        }],
        DESKTOP_ISSUER,
        SystemTime::now(),
        DEFAULT_DESKTOP_TICKET_TTL,
    )
    .expect("wrong head ticket");
    let wh_res = call(
        "policy.check.command",
        serde_json::json!({
            "root": repo_root,
            "command": single_cases[3].1,
            "approval_ticket": wrong_head_ticket,
        }),
    );
    assert_eq!(
        wh_res["result"]["action"], "deny",
        "wrong head_oid must deny"
    );
    assert_eq!(wh_res["result"]["severity"], "hard");

    let wrong_pr_ticket = sign_approval_ticket(
        &key,
        "acme/gitpulse",
        vec![BulkPlanItem {
            number: 99,
            action: "merge".into(),
            head_oid: head_a.into(),
            method: "squash".into(),
            delete_branch: false,
            comment: String::new(),
        }],
        DESKTOP_ISSUER,
        SystemTime::now(),
        DEFAULT_DESKTOP_TICKET_TTL,
    )
    .expect("wrong PR ticket");
    let wp_res = call(
        "policy.check.command",
        serde_json::json!({
            "root": repo_root,
            "command": single_cases[3].1,
            "approval_ticket": wrong_pr_ticket,
        }),
    );
    assert_eq!(
        wp_res["result"]["action"], "deny",
        "wrong PR number must deny"
    );
    assert_eq!(wp_res["result"]["severity"], "hard");

    let rogue_key = SigningKey::from_bytes(&[0x99u8; 32]);
    let rogue_ticket = sign_approval_ticket(
        &rogue_key,
        "acme/gitpulse",
        single_cases[3].2.clone(),
        DESKTOP_ISSUER,
        SystemTime::now(),
        DEFAULT_DESKTOP_TICKET_TTL,
    )
    .expect("rogue ticket");
    let rogue_res = call(
        "policy.check.command",
        serde_json::json!({
            "root": repo_root,
            "command": single_cases[3].1,
            "approval_ticket": rogue_ticket,
        }),
    );
    assert_eq!(
        rogue_res["result"]["action"], "deny",
        "unknown signing key must deny"
    );
    assert_eq!(rogue_res["result"]["severity"], "hard");

    let valid_merge_ticket = sign_approval_ticket(
        &key,
        "acme/gitpulse",
        single_cases[3].2.clone(),
        DESKTOP_ISSUER,
        SystemTime::now(),
        DEFAULT_DESKTOP_TICKET_TTL,
    )
    .expect("valid merge ticket");
    let autofix_res = call(
        "policy.check.command",
        serde_json::json!({
            "root": repo_root,
            "command": single_cases[3].1,
            "allowed_push_branch": "fix/autofix-1",
            "approval_ticket": valid_merge_ticket,
        }),
    );
    assert_eq!(
        autofix_res["result"]["action"], "deny",
        "branch-pinned auto-fix must stay hard-denied even with valid ticket"
    );
    assert_eq!(autofix_res["result"]["severity"], "hard");

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
}
