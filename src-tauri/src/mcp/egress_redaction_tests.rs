//! Regression tests for centralized MCP egress redaction and `.env` proposal blob omission.

use super::{handle_tool_call, redact_mcp_egress, resources};
use crate::engine::agent_bus::{post_thread_message, MessageOrigin};
use crate::engine::land_proposals::{create_proposal, CreateProposalRequest, ProposedFileInput};
use crate::test_support::git_in;
use serde_json::{json, Value};

fn synthetic_pat() -> String {
    format!("{}{}", "ghp_", "a1B2c3D4e5F6".repeat(3))
}

fn synthetic_gpst() -> String {
    format!("gpst_{}", "feedface".repeat(8))
}

fn init_test_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    git_in(dir.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    git_in(dir.path(), &["add", "."]);
    git_in(dir.path(), &["commit", "-q", "-m", "initial"]);
    crate::test_support::trust_repo(dir.path());
    let repo = dir.path().to_string_lossy().into_owned();
    (dir, repo)
}

#[test]
fn redact_mcp_egress_masks_credentials_and_gpst_tokens_recursively() {
    let pat = synthetic_pat();
    let gpst = synthetic_gpst();
    let input = json!({
        "ok": true,
        "count": 2,
        "nested": {
            "body": format!("Authorization: Bearer {pat} session={gpst}"),
            "items": [format!("token={pat}"), format!("cap={gpst}"), "safe text"],
        }
    });
    let out = redact_mcp_egress(input);
    let rendered = serde_json::to_string(&out).unwrap();
    assert!(!rendered.contains(&pat), "PAT leaked: {rendered}");
    assert!(!rendered.contains(&gpst), "gpst_ leaked: {rendered}");
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["count"], json!(2));
    assert_eq!(out["nested"]["items"][2], json!("safe text"));
}

#[test]
fn waylode_land_proposals_redacts_blobs_and_omits_env_files() {
    let (dir, repo) = init_test_repo();
    let pat = synthetic_pat();
    let gpst = synthetic_gpst();
    let head = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
        .expect("rev-parse")
        .trim()
        .to_string();

    let created = create_proposal(
        dir.path(),
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: head.clone(),
            source_commit_oid: head,
            resolver: format!("resolver-{pat}"),
            requested_by: format!("agent-{gpst}"),
            files: vec![
                ProposedFileInput {
                    path: ".env".to_string(),
                    mode: "100644".to_string(),
                    bytes: format!("SECRET_KEY={pat}\n").into_bytes(),
                },
                ProposedFileInput {
                    path: "config/.env.production".to_string(),
                    mode: "100644".to_string(),
                    bytes: format!("PROD_TOKEN={gpst}\n").into_bytes(),
                },
                ProposedFileInput {
                    path: "src/config.rs".to_string(),
                    mode: "100644".to_string(),
                    bytes: format!("// token={pat}\n// cap={gpst}\nfn ok() {{}}\n").into_bytes(),
                },
            ],
            expected_old_oid: None,
        },
    )
    .expect("create proposal");

    let out = handle_tool_call(
        "waylode_land_proposals",
        &json!({
            "repo_path": repo,
            "action": "read",
            "ref_name": created.ref_name,
            "include_blobs": true,
        }),
    )
    .expect("read proposal");

    let rendered = serde_json::to_string(&out).unwrap();
    assert!(
        !rendered.contains(&pat),
        "PAT leaked in proposal: {rendered}"
    );
    assert!(
        !rendered.contains(&gpst),
        "gpst_ leaked in proposal: {rendered}"
    );

    let files = out["proposal"]["files"].as_array().expect("files array");
    let env_file = files
        .iter()
        .find(|f| f["path"] == ".env")
        .expect(".env entry");
    assert!(
        env_file.get("content").is_none(),
        ".env content must be omitted"
    );
    assert_eq!(env_file["omitted"], json!(true));

    let prod_env = files
        .iter()
        .find(|f| f["path"] == "config/.env.production")
        .expect(".env.production entry");
    assert!(
        prod_env.get("content").is_none(),
        ".env.production content must be omitted"
    );
    assert_eq!(prod_env["omitted"], json!(true));

    let src_file = files
        .iter()
        .find(|f| f["path"] == "src/config.rs")
        .expect("src/config.rs entry");
    let content = src_file["content"]
        .as_str()
        .expect("non-env content present");
    assert!(
        content.contains("fn ok()"),
        "non-secret code preserved: {content}"
    );
}

#[test]
fn agent_inbox_peek_handoff_and_resources_redact_secrets_and_gpst_tokens() {
    let (_dir, repo) = init_test_repo();
    let pat = synthetic_pat();
    let gpst = synthetic_gpst();

    handle_tool_call(
        "waylode_agent_register",
        &json!({
            "repo_path": repo,
            "provider": "agy",
            "surface": "terminal",
            "provider_session_id": "22222222-3333-4444-8555-666666666666",
            "terminal_session_id": "term-redact-1",
            "role": "redact-worker",
            "wake_mode": "boundary",
            "pid": std::process::id(),
        }),
    )
    .expect("register peer");

    post_thread_message(
        &repo,
        MessageOrigin::Agent,
        "claude:lead",
        Some("agy:22222222-3333-4444-8555-666666666666"),
        Some("thread-secret"),
        "note",
        &format!("Use Authorization: Bearer {pat} and {gpst} please"),
        None,
    )
    .expect("post message");

    let inbox = handle_tool_call(
        "waylode_agent_inbox",
        &json!({
            "repo_path": repo,
            "for_peer": "redact-worker",
        }),
    )
    .expect("agent_inbox");
    let inbox_json = serde_json::to_string(&inbox).unwrap();
    assert!(
        !inbox_json.contains(&pat),
        "PAT leaked in agent_inbox: {inbox_json}"
    );
    assert!(
        !inbox_json.contains(&gpst),
        "gpst_ leaked in agent_inbox: {inbox_json}"
    );

    let peek = handle_tool_call(
        "waylode_agent_peek",
        &json!({
            "repo_path": repo,
            "for_peer": "redact-worker",
        }),
    )
    .expect("agent_peek");
    let peek_json = serde_json::to_string(&peek).unwrap();
    assert!(
        !peek_json.contains(&pat),
        "PAT leaked in agent_peek: {peek_json}"
    );
    assert!(
        !peek_json.contains(&gpst),
        "gpst_ leaked in agent_peek: {peek_json}"
    );

    let offered = handle_tool_call(
        "waylode_agent_handoff",
        &json!({
            "repo_path": repo,
            "action": "offer",
            "from_peer": "claude:lead",
            "to_peer": "redact-worker",
            "title": "Handoff with secret",
            "summary": format!("summary token={pat}"),
            "notes": format!("session={gpst}"),
            "acceptance": ["tests pass"],
        }),
    )
    .expect("offer_handoff");
    let offered_json = serde_json::to_string(&offered).unwrap();
    assert!(
        !offered_json.contains(&pat),
        "PAT leaked in offer_handoff: {offered_json}"
    );
    assert!(
        !offered_json.contains(&gpst),
        "gpst_ leaked in offer_handoff: {offered_json}"
    );

    let threads_val: Value = resources::repo_facet("threads", &repo).expect("threads resource");
    let threads_json = serde_json::to_string(&threads_val).unwrap();
    assert!(
        !threads_json.contains(&pat),
        "PAT leaked in waylode://threads: {threads_json}"
    );
    assert!(
        !threads_json.contains(&gpst),
        "gpst_ leaked in waylode://threads: {threads_json}"
    );

    let handoffs_val: Value = resources::repo_facet("handoffs", &repo).expect("handoffs resource");
    let handoffs_json = serde_json::to_string(&handoffs_val).unwrap();
    assert!(
        !handoffs_json.contains(&pat),
        "PAT leaked in waylode://handoffs: {handoffs_json}"
    );
    assert!(
        !handoffs_json.contains(&gpst),
        "gpst_ leaked in waylode://handoffs: {handoffs_json}"
    );
}
