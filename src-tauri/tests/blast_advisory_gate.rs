//! Integration tests for the experimental `PreToolUse` cross-file blast-cone
//! advisory gate (`--features research-semantic-collision`).

#![cfg(feature = "research-semantic-collision")]

use std::path::Path;
use std::time::Duration;

use waylode_lib::codeintel::blast::{
    CodeintelBlastFile, CodeintelBlastImpactedSymbol, CodeintelBlastPayload,
};
use waylode_lib::codeintel::CodeintelResponse;
use waylode_lib::hooks::blast_advisory::{
    advisory_hook_output, evaluate_blast_advisory_with, intersect_blast_with_peer_claims,
    BlastAdvisoryOutcome, BlastCollisionHit,
};
use waylode_lib::hooks::{
    collision_decision_with_claims, ClaimNotices, CollisionFacts, CollisionOther,
    PermissionDecision,
};
use waylode_lib::insights::claims::{self, ClaimSource, FileClaim};

fn make_payload(
    available: bool,
    complete: bool,
    walk_incomplete: Option<&str>,
    files: Vec<CodeintelBlastFile>,
    impacted: Vec<CodeintelBlastImpactedSymbol>,
) -> CodeintelBlastPayload {
    let mut response = if available {
        let total = impacted.len() as u32;
        CodeintelResponse::ok(impacted.clone(), total, total, false)
    } else {
        CodeintelResponse::unavailable(
            walk_incomplete.unwrap_or("DevMap index is stale or missing"),
        )
    };
    if available {
        response.walk_incomplete = walk_incomplete.map(str::to_string);
    }
    CodeintelBlastPayload {
        response,
        change: "src/api.rs".to_string(),
        complete,
        seeds: Vec::new(),
        unattributed: Vec::new(),
        impacted,
        files,
        modules: Vec::new(),
        affected_tests: Vec::new(),
        owners: Vec::new(),
        scope: None,
    }
}

fn peer_claim(worktree: &str, path: &str, source: ClaimSource, id: &str, ts_ms: u64) -> FileClaim {
    FileClaim {
        source,
        session_id: (source == ClaimSource::Observed).then(|| id.to_string()),
        run_id: (source == ClaimSource::Declared).then(|| id.to_string()),
        path: path.to_string(),
        worktree: worktree.to_string(),
        ts_ms,
        cwd: Some(worktree.to_string()),
    }
}

fn is_non_blocking(output: &waylode_lib::hooks::HookOutput) -> bool {
    output
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.permission_decision)
        .is_none()
}

#[test]
fn one_hop_intersection_emits_non_blocking_advisory_notice() {
    let own = Path::new("/repo/wt-a");
    let claims = vec![
        peer_claim(
            "/repo/wt-b",
            "src/consumer.rs",
            ClaimSource::Observed,
            "sess-b",
            1_000,
        ),
        peer_claim(
            "/repo/wt-c",
            "src/handler.rs",
            ClaimSource::Declared,
            "run-c",
            1_100,
        ),
    ];
    let payload = make_payload(
        true,
        true,
        None,
        vec![
            CodeintelBlastFile {
                path: "src/api.rs".into(),
                symbols: 1,
                nearest_distance: 0,
                changed: true,
            },
            CodeintelBlastFile {
                path: "src/consumer.rs".into(),
                symbols: 1,
                nearest_distance: 1,
                changed: false,
            },
        ],
        vec![CodeintelBlastImpactedSymbol {
            qualified_name: "src/consumer.rs::call_api".into(),
            file_path: "src/consumer.rs".into(),
            distance: 1,
        }],
    );

    let outcome = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &payload);
    let BlastAdvisoryOutcome::Hits {
        hits,
        incomplete_reason,
    } = &outcome
    else {
        panic!("expected Hits, got {outcome:?}");
    };
    assert!(incomplete_reason.is_none());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].peer_worktree, "/repo/wt-b");
    assert_eq!(hits[0].claim_path, "src/consumer.rs");
    assert_eq!(hits[0].symbols, vec!["src/consumer.rs::call_api"]);

    let output = advisory_hook_output("src/api.rs", &outcome);
    assert!(is_non_blocking(&output));
    let ctx = output
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.additional_context.as_deref())
        .unwrap_or("");
    assert!(ctx.contains("/repo/wt-b"), "{ctx}");
    assert!(ctx.contains("src/consumer.rs"), "{ctx}");
    assert!(ctx.contains("src/consumer.rs::call_api"), "{ctx}");
}

#[test]
fn disjoint_blast_cone_is_silent() {
    let own = Path::new("/repo/wt-a");
    let claims = vec![peer_claim(
        "/repo/wt-b",
        "src/unrelated.rs",
        ClaimSource::Declared,
        "run-b",
        1_000,
    )];
    let payload = make_payload(
        true,
        true,
        None,
        vec![CodeintelBlastFile {
            path: "src/consumer.rs".into(),
            symbols: 1,
            nearest_distance: 1,
            changed: false,
        }],
        vec![CodeintelBlastImpactedSymbol {
            qualified_name: "src/consumer.rs::call_api".into(),
            file_path: "src/consumer.rs".into(),
            distance: 1,
        }],
    );

    let outcome = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &payload);
    assert_eq!(outcome, BlastAdvisoryOutcome::Clean);
    assert!(advisory_hook_output("src/api.rs", &outcome).is_silent());
}

#[test]
fn stale_index_and_incomplete_walk_emit_non_blocking_incomplete_notice() {
    let own = Path::new("/repo/wt-a");
    let claims = vec![peer_claim(
        "/repo/wt-b",
        "src/consumer.rs",
        ClaimSource::Observed,
        "sess-b",
        1_000,
    )];

    let unavailable = make_payload(false, false, Some("map is stale"), Vec::new(), Vec::new());
    let outcome = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &unavailable);
    let out = advisory_hook_output("src/api.rs", &outcome);
    assert!(is_non_blocking(&out));
    assert!(out
        .system_message
        .as_deref()
        .is_some_and(|m| m.contains("INCOMPLETE") && m.contains("not blocked")));

    let partial = make_payload(
        true,
        false,
        Some("unattributed top-level change"),
        Vec::new(),
        Vec::new(),
    );
    let outcome2 = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &partial);
    let out2 = advisory_hook_output("src/api.rs", &outcome2);
    assert!(is_non_blocking(&out2));
    assert!(out2
        .system_message
        .as_deref()
        .is_some_and(|m| m.contains("INCOMPLETE") && m.contains("unattributed")));
}

#[test]
fn sub_budget_timeout_emits_non_blocking_incomplete_notice() {
    use waylode_lib::procguard::LockedSpawn;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .status_locked()
        .unwrap();
    assert!(status.success());

    let now = claims::now_ms();
    let claims_dir = root.join(".git").join("gitpulse");
    std::fs::create_dir_all(&claims_dir).unwrap();
    let row = serde_json::json!({
        "v": 1,
        "source": "declared",
        "run_id": "run-peer",
        "path": "src/consumer.rs",
        "worktree": "/tmp/peer-wt",
        "ts_ms": now,
    });
    std::fs::write(claims_dir.join("file-claims.jsonl"), format!("{row}\n")).unwrap();

    let outcome = evaluate_blast_advisory_with(
        &root,
        &root,
        "src/api.rs",
        Duration::from_millis(25),
        now,
        || {
            std::thread::sleep(Duration::from_millis(120));
            make_payload(true, true, None, Vec::new(), Vec::new())
        },
    );
    assert!(
        matches!(outcome, BlastAdvisoryOutcome::Incomplete { ref reason } if reason.contains("sub-budget")),
        "expected timeout incomplete outcome, got {outcome:?}"
    );
    let out = advisory_hook_output("src/api.rs", &outcome);
    assert!(is_non_blocking(&out));
    assert!(out
        .system_message
        .as_deref()
        .is_some_and(|m| m.contains("INCOMPLETE") && m.contains("sub-budget")));
}

#[test]
fn collision_decision_with_claims_preserves_same_file_ask_and_advises_when_empty() {
    let hit = BlastAdvisoryOutcome::Hits {
        hits: vec![BlastCollisionHit {
            peer_worktree: "/repo/wt-b".into(),
            claim_path: "src/consumer.rs".into(),
            claim_source: ClaimSource::Observed,
            holder: "session sess-b".into(),
            symbols: vec!["src/consumer.rs::use_api".into()],
            distance: 1,
        }],
        incomplete_reason: None,
    };

    let clean_facts = CollisionFacts {
        ok: true,
        error: String::new(),
        target: "src/api.rs".into(),
        others: Vec::new(),
        partial: String::new(),
        entity: None,
    };
    let notices = ClaimNotices {
        blast_advisory: Some(hit),
        ..ClaimNotices::default()
    };
    let out = collision_decision_with_claims(&clean_facts, &notices);
    assert!(is_non_blocking(&out));
    assert!(out
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.additional_context.as_deref())
        .is_some_and(|c| c.contains("src/consumer.rs::use_api")));

    let contended = CollisionFacts {
        others: vec![CollisionOther {
            worktree: "/repo/wt-b".into(),
            branch: "feat".into(),
            session: "sess-b".into(),
            agent_kind: "claude".into(),
        }],
        ..clean_facts
    };
    let contended_out = collision_decision_with_claims(&contended, &notices);
    assert_eq!(
        contended_out
            .hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Ask)
    );
}
