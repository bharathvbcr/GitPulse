//! Integration tests for headless `wayloded github-sync` and `wayloded outbox`
//! subcommands, verifying `github_sync.link`, `github_sync.poll`, `outbox.preview`,
//! and `outbox.deliver` with opt-in confirmation guards.

mod common;

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use waylode_lib::procguard::LockedSpawn;

fn run_wayloded(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_wayloded"))
        .args(args)
        .output_locked()
        .expect("spawn wayloded");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn seed_profile(profile_path: &Path) {
    let store = dc_store::Store::open(profile_path).expect("open profile store");
    store
        .workbench_request(
            "repositories.put",
            &json!({
                "id": "repo-1",
                "request_id": "seed-repo-1",
                "expected_revision": 0,
                "name": "widgets",
                "identity_key": "local:/tmp/widgets",
            })
            .to_string(),
        )
        .expect("seed repo");
    store
        .workbench_request(
            "items.put",
            &json!({
                "id": "task-1",
                "request_id": "seed-task-1",
                "expected_revision": 0,
                "title": "CLI sync task",
                "description": "Synced from headless wayloded",
                "status": "ready",
                "labels": ["cli"],
                "repository_ids": ["repo-1"],
                "primary_repository_id": "repo-1",
            })
            .to_string(),
        )
        .expect("seed task");
}

#[test]
fn wayloded_github_sync_link_poll_and_outbox_preview_and_deliver_guards() {
    let dir = tempfile::tempdir().expect("tempdir");
    let profile = dir.path().join("profile.sqlite");
    let profile_str = profile.to_str().expect("utf8 profile path");
    seed_profile(&profile);

    // 1. github_sync.link (opt-in disabled by default)
    let link_input = json!({
        "id": "sync-1",
        "request_id": "cli-link-1",
        "expected_revision": 0,
        "task_id": "task-1",
        "repo_slug": "acme/widgets",
        "issue_number": 42,
        "issue_url": "https://github.com/acme/widgets/issues/42",
        "outbound_opt_in": false,
        "last_seen": {
            "title": "CLI sync task",
            "body": "Synced from headless wayloded",
            "state": "open",
            "labels": ["cli"],
        }
    })
    .to_string();
    let (code, stdout, stderr) = run_wayloded(&[
        "github-sync",
        "link",
        "--profile",
        profile_str,
        "--input",
        &link_input,
    ]);
    assert_eq!(code, 0, "github-sync link failed: stderr={stderr}");
    let linked: Value = serde_json::from_str(stdout.trim()).expect("link JSON");
    assert_eq!(linked["item"]["id"], "sync-1");
    assert_eq!(linked["item"]["repo_slug"], "acme/widgets");
    assert_eq!(linked["item"]["outbound_opt_in"], false);

    // 2. github_sync.poll reaches host coordinator (fails closed on non-git repo_path)
    let poll_input = json!({
        "id": "sync-1",
        "repo_path": dir.path(),
        "request_id": "cli-poll-1",
    })
    .to_string();
    let (code, stdout, _stderr) = run_wayloded(&[
        "github-sync",
        "poll",
        "--profile",
        profile_str,
        "--input",
        &poll_input,
    ]);
    assert_eq!(code, 1, "poll on non-git dir must fail closed");
    let poll_err: Value = serde_json::from_str(stdout.trim()).expect("poll error JSON");
    assert_eq!(poll_err["ok"], false);
    assert!(
        matches!(
            poll_err["code"].as_str(),
            Some("github_unavailable" | "not_github_remote")
        ),
        "unexpected poll error: {poll_err}"
    );

    // 3. outbox.preview succeeds and returns preview.payload_digest
    let preview_input = json!({
        "task_id": "task-1",
        "op": "update_issue",
        "repo_slug": "acme/widgets",
        "fields": ["title", "body"],
    })
    .to_string();
    let (code, stdout, stderr) = run_wayloded(&[
        "outbox",
        "preview",
        "--profile",
        profile_str,
        "--input",
        &preview_input,
    ]);
    assert_eq!(
        code, 0,
        "outbox preview failed: stdout={stdout} stderr={stderr}"
    );
    let preview: Value = serde_json::from_str(stdout.trim()).expect("preview JSON");
    let digest = preview["preview"]["payload_digest"]
        .as_str()
        .expect("payload_digest in preview");
    assert!(!digest.is_empty());

    // 4. outbox.enqueue without confirmed=true is refused
    let unconfirmed_enq = json!({
        "id": "ob-unconfirmed",
        "request_id": "cli-enq-unconfirmed",
        "expected_revision": 0,
        "task_id": "task-1",
        "op": "update_issue",
        "repo_slug": "acme/widgets",
        "fields": ["title", "body"],
        "outbound_opt_in": true,
        "confirmed": false,
        "confirm_payload_digest": digest,
        "idempotency_key": "cli-task1-update-unconfirmed",
    })
    .to_string();
    let (code, stdout, _stderr) = run_wayloded(&[
        "outbox",
        "enqueue",
        "--profile",
        profile_str,
        "--input",
        &unconfirmed_enq,
    ]);
    assert_eq!(code, 1, "unconfirmed enqueue must be refused");
    let enq_err: Value = serde_json::from_str(stdout.trim()).expect("enqueue error JSON");
    assert_eq!(enq_err["code"], "confirmation_required");

    // 5. Enqueue on a link with outbound_opt_in=false is refused with outbound_disabled
    let disabled_enq = json!({
        "id": "ob-disabled",
        "request_id": "cli-enq-disabled",
        "expected_revision": 0,
        "task_id": "task-1",
        "op": "update_issue",
        "repo_slug": "acme/widgets",
        "fields": ["title", "body"],
        "outbound_opt_in": false,
        "confirmed": true,
        "confirm_payload_digest": digest,
        "idempotency_key": "cli-task1-update-disabled",
    })
    .to_string();
    let (code, stdout, _stderr) = run_wayloded(&[
        "outbox",
        "enqueue",
        "--profile",
        profile_str,
        "--input",
        &disabled_enq,
    ]);
    assert_eq!(
        code, 1,
        "enqueue must refuse when link outbound_opt_in is false"
    );
    let disabled_err: Value = serde_json::from_str(stdout.trim()).expect("disabled error JSON");
    assert_eq!(disabled_err["code"], "outbound_disabled");

    // 6. Opt in on the link, enqueue with confirmed=true, then verify
    //    outbox.deliver requires --confirm before reaching the host coordinator
    let opt_in_link = json!({
        "id": "sync-1",
        "request_id": "cli-link-opt-in",
        "expected_revision": 1,
        "task_id": "task-1",
        "repo_slug": "acme/widgets",
        "issue_number": 42,
        "issue_url": "https://github.com/acme/widgets/issues/42",
        "outbound_opt_in": true,
        "last_seen": {
            "title": "CLI sync task",
            "body": "Synced from headless wayloded",
            "state": "open",
            "labels": ["cli"],
        }
    })
    .to_string();
    let (code, _stdout, stderr) = run_wayloded(&[
        "github-sync",
        "link",
        "--profile",
        profile_str,
        "--input",
        &opt_in_link,
    ]);
    assert_eq!(code, 0, "opt-in link update failed: stderr={stderr}");

    let confirmed_enq = json!({
        "id": "ob-1",
        "request_id": "cli-enq-1",
        "expected_revision": 0,
        "task_id": "task-1",
        "op": "update_issue",
        "repo_slug": "acme/widgets",
        "fields": ["title", "body"],
        "outbound_opt_in": true,
        "confirmed": true,
        "confirm_payload_digest": digest,
        "idempotency_key": "cli-task1-update-1",
    })
    .to_string();
    let (code, stdout, stderr) = run_wayloded(&[
        "outbox",
        "enqueue",
        "--profile",
        profile_str,
        "--input",
        &confirmed_enq,
    ]);
    assert_eq!(
        code, 0,
        "confirmed enqueue failed: stdout={stdout} stderr={stderr}"
    );
    let enqueued: Value = serde_json::from_str(stdout.trim()).expect("enqueue JSON");
    assert_eq!(enqueued["item"]["id"], "ob-1");
    assert_eq!(enqueued["item"]["confirmed"], true);

    let deliver_input = json!({
        "id": "ob-1",
        "repo_path": dir.path(),
        "request_id": "cli-deliver-1",
    })
    .to_string();
    let (code, _stdout, _stderr) = run_wayloded(&[
        "outbox",
        "deliver",
        "--profile",
        profile_str,
        "--input",
        &deliver_input,
    ]);
    assert_eq!(code, 2, "outbox deliver without --confirm must exit 2");

    // With --confirm and outbound_opt_in=true, deliver passes opt-in and
    // confirmation guards and reaches the GitHub remote check.
    let (code, stdout, _stderr) = run_wayloded(&[
        "outbox",
        "deliver",
        "--confirm",
        "--profile",
        profile_str,
        "--input",
        &deliver_input,
    ]);
    assert_eq!(
        code, 1,
        "outbox deliver on non-git dir must fail closed at remote check"
    );
    let deliver_err: Value = serde_json::from_str(stdout.trim()).expect("deliver error JSON");
    assert!(
        matches!(
            deliver_err["code"].as_str(),
            Some("github_unavailable" | "not_github_remote")
        ),
        "unexpected deliver error: {deliver_err}"
    );
}
