// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end regression tests for deterministic session provenance across
//! every production commit, landing, and promotion path:
//! - MCP `waylode_worktree_commit` (`stage_all: true` and `paths`)
//! - Desktop staging `cmd_commit` and `cmd_quick_commit`
//! - `LandQueue` merge and squash landings (explicit and inherited session notes)
//! - `BestOfNCoordinator::promote_winner` (merge and squash)
//! - Repository-level opt-in plain-Git provenance trailers (`waylode.provenanceTrailers`)

#[path = "../src/test_support/env.rs"]
mod hermetic_env;
#[path = "common/manvi_gate.rs"]
mod manvi_gate;

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use waylode_lib::ci_local::{CiLocalReport, CiStepResult, CiTestScope};
use waylode_lib::engine::best_of_n::{BestOfNCandidateSpec, BestOfNCoordinator};
use waylode_lib::engine::git_writer::{
    CommitSessionContext, GitWriter, SecretPolicy, PROVENANCE_TRAILERS_CONFIG_KEY,
};
use waylode_lib::engine::land_queue::{LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::engine::provenance::{
    freshness_batch, read_session_note, read_verification_note, write_verification_note,
    VerificationNote,
};
use waylode_lib::harness::GateArgv;
use waylode_lib::mcp::{process_request, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn;

fn trust_repo(repo: &Path) {
    let path = repo.to_str().expect("repo path is UTF-8");
    let preview = waylode_lib::repository_trust::inspect(path).expect("inspect repo");
    waylode_lib::repository_trust::grant(path, &preview.identity, cfg!(unix))
        .expect("approve repo");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_trusted_repo() -> (tempfile::TempDir, PathBuf) {
    // Every test that reaches the library's git gate starts here; the
    // tools/list snapshot test spawns nothing.
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::Builder::new()
        .prefix("prov-wiring-")
        .tempdir()
        .expect("tempdir");
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).expect("mkdir repo");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Provenance Tester"]);
    git(&root, &["config", "user.email", "provenance@waylode.dev"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README.md"), "base\n").expect("write README");
    git(&root, &["add", "README.md"]);
    git(&root, &["commit", "-q", "-m", "chore: base"]);
    trust_repo(&root);
    (tmp, root)
}

fn call_mcp_tool(era: &mut Era, id: u32, name: &str, arguments: Value) -> Value {
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(id)),
        method: "tools/call".to_string(),
        params: json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "prov-test", "version": "0" },
                "io.modelcontextprotocol/clientCapabilities": {}
            },
            "name": name,
            "arguments": arguments,
        }),
    };
    let resp = process_request(req, era).expect("MCP response");
    assert!(
        resp.error.is_none(),
        "MCP tool {name} returned JSON-RPC error: {:?}",
        resp.error
    );
    let result = resp.result.expect("MCP result");
    let is_err = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .expect("MCP text content");
    let parsed: Value = serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw": text }));
    if is_err {
        json!({ "isError": true, "payload": parsed })
    } else {
        parsed
    }
}

#[test]
fn mcp_worktree_commit_concurrent_commits_resolve_as_recorded_note() {
    let (tmp, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().to_string();

    let wt_a = tmp.path().join("wt-a");
    let wt_b = tmp.path().join("wt-b");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane/a",
            wt_a.to_str().unwrap(),
            "main",
        ],
    );
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane/b",
            wt_b.to_str().unwrap(),
            "main",
        ],
    );
    trust_repo(&wt_a);
    trust_repo(&wt_b);

    std::fs::write(wt_a.join("a.txt"), "work from agent A\n").expect("write a.txt");
    std::fs::write(wt_b.join("b.txt"), "work from agent B\n").expect("write b.txt");

    let mut era = Era::Modern;

    // Commit A via stage_all: true -> quick_commit_with_session
    let res_a = call_mcp_tool(
        &mut era,
        1,
        "waylode_worktree_commit",
        json!({
            "repo_path": repo_str,
            "worktree_path": wt_a.to_string_lossy(),
            "message": "feat(a): concurrent MCP commit A",
            "stage_all": true,
            "session_id": "mcp-session-alpha",
            "actor_kind": "agent",
            "transcript_path": "/tmp/alpha.jsonl",
            "summary": "Alpha lane implementation",
        }),
    );
    assert_eq!(res_a["ok"], json!(true), "res_a: {res_a}");
    let sha_a = res_a["commit_sha"].as_str().expect("sha_a").to_string();

    // Commit B via explicit paths -> commit_with_session
    let res_b = call_mcp_tool(
        &mut era,
        2,
        "waylode_worktree_commit",
        json!({
            "repo_path": repo_str,
            "worktree_path": wt_b.to_string_lossy(),
            "message": "feat(b): concurrent MCP commit B",
            "paths": ["b.txt"],
            "session_id": "mcp-session-beta",
            "actor_kind": "codex",
            "transcript_path": "/tmp/beta.jsonl",
            "summary": "Beta lane implementation",
        }),
    );
    assert_eq!(res_b["ok"], json!(true), "res_b: {res_b}");
    let sha_b = res_b["commit_sha"].as_str().expect("sha_b").to_string();

    // Verify allow_secrets: true is still refused over MCP.
    std::fs::write(wt_a.join("a2.txt"), "more work\n").expect("write a2.txt");
    let refused = call_mcp_tool(
        &mut era,
        3,
        "waylode_worktree_commit",
        json!({
            "repo_path": repo_str,
            "worktree_path": wt_a.to_string_lossy(),
            "message": "feat(a): attempt override",
            "stage_all": true,
            "allow_secrets": true,
            "session_id": "mcp-session-alpha",
        }),
    );
    assert_eq!(
        refused["isError"],
        json!(true),
        "expected refusal: {refused}"
    );

    // Both concurrent commits resolve immediately as recorded_note with distinct session_ids.
    let rows = freshness_batch(&repo_str, &[sha_a.clone(), sha_b.clone()], Some("main"));
    assert_eq!(rows.len(), 2);

    let row_a = rows.iter().find(|r| r.commit_sha == sha_a).expect("row_a");
    assert_eq!(row_a.session_basis, "recorded_note");
    assert!(!row_a.session_ambiguous);
    let sess_a = row_a.session.as_ref().expect("sess_a");
    assert_eq!(sess_a.session_id, "mcp-session-alpha");
    assert_eq!(sess_a.actor_kind, "agent");
    assert_eq!(sess_a.transcript_path.as_deref(), Some("/tmp/alpha.jsonl"));
    assert_eq!(sess_a.summary.as_deref(), Some("Alpha lane implementation"));
    assert_eq!(sess_a.attribution.as_deref(), Some("recorded"));
    assert_eq!(sess_a.window_ms, None);

    let row_b = rows.iter().find(|r| r.commit_sha == sha_b).expect("row_b");
    assert_eq!(row_b.session_basis, "recorded_note");
    assert!(!row_b.session_ambiguous);
    let sess_b = row_b.session.as_ref().expect("sess_b");
    assert_eq!(sess_b.session_id, "mcp-session-beta");
    assert_eq!(sess_b.actor_kind, "codex");
    assert_eq!(sess_b.transcript_path.as_deref(), Some("/tmp/beta.jsonl"));
    assert_eq!(sess_b.summary.as_deref(), Some("Beta lane implementation"));
    assert_eq!(sess_b.attribution.as_deref(), Some("recorded"));
    assert_eq!(sess_b.window_ms, None);
}

#[test]
fn desktop_cmd_commit_and_quick_commit_record_session_note_and_remain_backward_compatible() {
    let (_tmp, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().to_string();

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 1. cmd_commit with session_context -> recorded_note
        std::fs::write(repo.join("staged_with_session.txt"), "hello\n").expect("write file");
        git(&repo, &["add", "staged_with_session.txt"]);
        let ctx_commit = CommitSessionContext {
            session_id: "desktop-session-commit".to_string(),
            actor_kind: "human".to_string(),
            transcript_path: Some("/tmp/desktop-commit.jsonl".to_string()),
            summary: Some("desktop staged commit".to_string()),
        };
        waylode_lib::commands::cmd_commit(
            repo_str.clone(),
            "feat: desktop commit with session".to_string(),
            false,
            None,
            None,
            Some(ctx_commit),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("cmd_commit with session");
        let sha_commit = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        // 2. cmd_quick_commit with session_context -> recorded_note
        std::fs::write(repo.join("quick_with_session.txt"), "quick\n").expect("write file");
        let ctx_quick = CommitSessionContext {
            session_id: "desktop-session-quick".to_string(),
            actor_kind: "agent".to_string(),
            transcript_path: None,
            summary: Some("desktop quick commit".to_string()),
        };
        waylode_lib::commands::cmd_quick_commit(
            repo_str.clone(),
            "feat: desktop quick commit with session".to_string(),
            None,
            None,
            Some(ctx_quick),
            None,
            None,
        )
        .await
        .expect("cmd_quick_commit with session");
        let sha_quick = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        // 3. cmd_commit and cmd_quick_commit with None -> backward compatible, no session note
        std::fs::write(repo.join("compat_staged.txt"), "compat1\n").expect("write file");
        git(&repo, &["add", "compat_staged.txt"]);
        waylode_lib::commands::cmd_commit(
            repo_str.clone(),
            "chore: compat commit without session".to_string(),
            false,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("cmd_commit without session");
        let sha_compat_commit = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        std::fs::write(repo.join("compat_quick.txt"), "compat2\n").expect("write file");
        waylode_lib::commands::cmd_quick_commit(
            repo_str.clone(),
            "chore: compat quick commit without session".to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("cmd_quick_commit without session");
        let sha_compat_quick = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        let rows = freshness_batch(
            &repo_str,
            &[sha_commit.clone(), sha_quick.clone()],
            Some("main"),
        );
        let r1 = rows
            .iter()
            .find(|r| r.commit_sha == sha_commit)
            .expect("r1");
        assert_eq!(r1.session_basis, "recorded_note");
        assert_eq!(
            r1.session.as_ref().map(|s| s.session_id.as_str()),
            Some("desktop-session-commit")
        );
        assert_eq!(
            r1.session.as_ref().map(|s| s.actor_kind.as_str()),
            Some("human")
        );

        let r2 = rows.iter().find(|r| r.commit_sha == sha_quick).expect("r2");
        assert_eq!(r2.session_basis, "recorded_note");
        assert_eq!(
            r2.session.as_ref().map(|s| s.session_id.as_str()),
            Some("desktop-session-quick")
        );

        assert!(
            read_session_note(&repo_str, &sha_compat_commit)
                .expect("read compat commit note")
                .is_none(),
            "omitted session_context must not write a session note"
        );
        assert!(
            read_session_note(&repo_str, &sha_compat_quick)
                .expect("read compat quick note")
                .is_none(),
            "omitted session_context must not write a session note"
        );
    });
}

#[test]
fn land_queue_merge_and_squash_write_deterministic_session_notes_without_copying_verification() {
    if !manvi_gate::runs_without_manvi("land_queue_merge_and_squash_write_deterministic_session_notes_without_copying_verification") {
        return;
    }
    let (_tmp, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().to_string();

    // Create a non-protected target branch so verify_in_scratch = false is allowed
    // and tests run deterministically without needing external CI commands.
    git(&repo, &["checkout", "-q", "-b", "integration"]);
    let base_sha = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    // Branch A: merge landing with explicit LandRequest.session
    git(&repo, &["checkout", "-q", "-B", "feat/lq-merge", &base_sha]);
    std::fs::write(repo.join("lq_merge.txt"), "merge lane\n").expect("write");
    git(&repo, &["add", "lq_merge.txt"]);
    git(&repo, &["commit", "-q", "-m", "feat: lq merge lane"]);
    let oid_merge = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    // Branch B: squash landing with explicit LandRequest.session
    git(
        &repo,
        &["checkout", "-q", "-B", "feat/lq-squash", &base_sha],
    );
    std::fs::write(repo.join("lq_squash.txt"), "squash lane\n").expect("write");
    git(&repo, &["add", "lq_squash.txt"]);
    git(&repo, &["commit", "-q", "-m", "feat: lq squash lane"]);
    let oid_squash = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    // Branch C: committed via GitWriter::commit_with_session (note on source_oid)
    // AND has a VerificationNote on source_oid; landed with squash=true & req.session=None.
    git(
        &repo,
        &["checkout", "-q", "-B", "feat/lq-inherit", &base_sha],
    );
    std::fs::write(repo.join("lq_inherit.txt"), "inherit lane\n").expect("write");
    git(&repo, &["add", "lq_inherit.txt"]);
    let inherit_ctx = CommitSessionContext {
        session_id: "lq-session-inherited".to_string(),
        actor_kind: "claude".to_string(),
        transcript_path: Some("/tmp/inherit.jsonl".to_string()),
        summary: Some("inherited from worktree commit".to_string()),
    };
    GitWriter::commit_with_session(
        &repo_str,
        "feat: lq inherited lane",
        false,
        SecretPolicy::Enforce,
        false,
        Some(&inherit_ctx),
    )
    .expect("commit_with_session");
    let oid_inherit = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    write_verification_note(
        &repo_str,
        &oid_inherit,
        &VerificationNote {
            verdict: "passed".to_string(),
            verified_at: 1_788_000_000,
            checked_by: "ci_local".to_string(),
            task_id: None,
            details: Some("source branch verified".to_string()),
            tree_oid: None,
        },
    )
    .expect("write source verification note");

    // Advance integration by one commit so feat/lq-merge creates a real merge commit (not FF).
    git(&repo, &["checkout", "-q", "integration"]);
    std::fs::write(repo.join("integration_tick.txt"), "tick\n").expect("write");
    git(&repo, &["add", "integration_tick.txt"]);
    git(&repo, &["commit", "-q", "-m", "chore: integration advance"]);

    let queue = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));

    let mut req_merge = LandRequest::new(&repo, "feat/lq-merge", "integration", &oid_merge);
    req_merge.verify_in_scratch = false;
    req_merge.squash = false;
    req_merge.session = Some(CommitSessionContext::new("lq-session-merge", "agent"));

    let mut req_squash = LandRequest::new(&repo, "feat/lq-squash", "integration", &oid_squash);
    req_squash.verify_in_scratch = false;
    req_squash.squash = true;
    req_squash.session = Some(CommitSessionContext::new("lq-session-squash", "codex"));

    let mut req_inherit = LandRequest::new(&repo, "feat/lq-inherit", "integration", &oid_inherit);
    req_inherit.verify_in_scratch = false;
    req_inherit.squash = true;
    req_inherit.session = None;

    let outcomes = queue.submit_batch(vec![req_merge, req_squash, req_inherit]);
    assert_eq!(outcomes.len(), 3);
    let landed_merge = outcomes[0]
        .as_ref()
        .expect("merge landed")
        .landed_oid
        .clone();
    let landed_squash = outcomes[1]
        .as_ref()
        .expect("squash landed")
        .landed_oid
        .clone();
    let landed_inherit = outcomes[2]
        .as_ref()
        .expect("inherit landed")
        .landed_oid
        .clone();

    assert_ne!(landed_merge, oid_merge, "expected non-FF merge commit");
    assert_ne!(landed_squash, oid_squash, "expected new squash commit");
    assert_ne!(landed_inherit, oid_inherit, "expected new squash commit");

    let rows = freshness_batch(
        &repo_str,
        &[
            landed_merge.clone(),
            landed_squash.clone(),
            landed_inherit.clone(),
        ],
        Some("integration"),
    );
    assert_eq!(rows.len(), 3);

    let r_merge = rows
        .iter()
        .find(|r| r.commit_sha == landed_merge)
        .expect("r_merge");
    assert_eq!(r_merge.session_basis, "recorded_note");
    assert_eq!(
        r_merge.session.as_ref().map(|s| s.session_id.as_str()),
        Some("lq-session-merge")
    );

    let r_squash = rows
        .iter()
        .find(|r| r.commit_sha == landed_squash)
        .expect("r_squash");
    assert_eq!(r_squash.session_basis, "recorded_note");
    assert_eq!(
        r_squash.session.as_ref().map(|s| s.session_id.as_str()),
        Some("lq-session-squash")
    );
    assert_eq!(
        r_squash.session.as_ref().map(|s| s.actor_kind.as_str()),
        Some("codex")
    );

    let r_inherit = rows
        .iter()
        .find(|r| r.commit_sha == landed_inherit)
        .expect("r_inherit");
    assert_eq!(r_inherit.session_basis, "recorded_note");
    assert_eq!(
        r_inherit.session.as_ref().map(|s| s.session_id.as_str()),
        Some("lq-session-inherited")
    );
    assert_eq!(
        r_inherit.session.as_ref().map(|s| s.actor_kind.as_str()),
        Some("claude")
    );

    // Owner decision 10: VerificationNote must NEVER be copied across squash/rewrites.
    assert!(
        read_verification_note(&repo_str, &landed_inherit)
            .expect("read verification note on squash")
            .is_none(),
        "owner decision 10: VerificationNote must not be copied onto squashed commit"
    );
}

#[test]
fn best_of_n_promote_winner_records_winner_lane_and_provider_session_note() {
    if !manvi_gate::runs_without_manvi(
        "best_of_n_promote_winner_records_winner_lane_and_provider_session_note",
    ) {
        return;
    }
    let (_tmp, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().to_string();

    // `promote_winner` now lands through `LandQueue` with `verify_in_scratch = true`,
    // so the test repository needs a minimal `.waylode/ci.toml` manifest.
    std::fs::create_dir_all(repo.join(".waylode")).expect("create .waylode");
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .expect("write .waylode/ci.toml");
    git(&repo, &["add", ".waylode/ci.toml"]);
    git(&repo, &["commit", "-q", "-m", "chore: add ci.toml"]);

    let coordinator = BestOfNCoordinator::new();
    let specs = [
        BestOfNCandidateSpec {
            label: "Candidate Claude".into(),
            provider: "claude".into(),
            model: Some("claude-sonnet-4".into()),
        },
        BestOfNCandidateSpec {
            label: "Candidate Codex".into(),
            provider: "codex".into(),
            model: Some("gpt-5-codex".into()),
        },
    ];

    for (idx, squash) in [false, true].into_iter().enumerate() {
        let race = coordinator
            .create_race(
                &repo_str,
                &format!("Race {idx}"),
                "Fix bug deterministically",
                &specs,
                None,
            )
            .expect("create race");

        let wt1 = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(wt1.join(format!("race_{idx}_c1.txt")), "c1\n").expect("write c1");
        git(&wt1, &["add", "."]);
        git(&wt1, &["commit", "-q", "-m", "feat: candidate 1"]);

        let wt2 = PathBuf::from(&race.candidates[1].worktree_path);
        std::fs::write(wt2.join(format!("race_{idx}_c2.txt")), "c2 winner\n").expect("write c2");
        git(&wt2, &["add", "."]);
        git(&wt2, &["commit", "-q", "-m", "feat: candidate 2 winner"]);

        let ci_ok = CiLocalReport {
            steps: vec![CiStepResult {
                name: "unit".into(),
                command: "true".into(),
                status: "passed".into(),
                detail: String::new(),
                duration_ms: 50,
            }],
            passed: 1,
            failed: 0,
            skipped: 0,
            total_duration_ms: 50,
            recorded_commit: String::new(),
            not_recorded_reason: String::new(),
            signal_error: String::new(),
            test_scope: CiTestScope::default(),
        };
        coordinator
            .record_candidate_verification(&race.id, "cand-2", &ci_ok, None)
            .expect("record verification");

        let mut gate = |_argv: &GateArgv<'_>| Ok(());
        let report = coordinator
            .promote_winner(&race.id, "cand-2", None, squash, true, &mut gate)
            .expect("promote winner");

        let promoted_sha = report
            .merge
            .after_oid
            .clone()
            .or(report.merge.candidate_oid.clone())
            .expect("promoted sha");

        let rows = freshness_batch(&repo_str, std::slice::from_ref(&promoted_sha), Some("main"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_basis, "recorded_note");
        assert!(!rows[0].session_ambiguous);
        let session = rows[0].session.as_ref().expect("recorded winner session");
        assert_eq!(session.session_id, format!("best-of-n:{}:cand-2", race.id));
        assert_eq!(session.actor_kind, "codex");
        assert_eq!(session.attribution.as_deref(), Some("recorded"));
        assert!(
            session
                .summary
                .as_deref()
                .is_some_and(|s| s.contains("cand-2") && s.contains("codex")),
            "summary should identify winner lane and provider: {:?}",
            session.summary
        );
    }
}

#[test]
fn opt_in_provenance_trailers_disabled_by_default_and_valid_when_enabled() {
    if !manvi_gate::runs_without_manvi(
        "opt_in_provenance_trailers_disabled_by_default_and_valid_when_enabled",
    ) {
        return;
    }
    let (_tmp, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().to_string();

    let session = CommitSessionContext {
        session_id: "trailer-session-001".to_string(),
        actor_kind: "agent".to_string(),
        transcript_path: None,
        summary: None,
    };

    // 1. Default (disabled): commit message matches input byte-for-byte, no trailers.
    std::fs::write(repo.join("default_off.txt"), "off\n").expect("write");
    git(&repo, &["add", "default_off.txt"]);
    let raw_msg = "feat: default off message\n\nBody paragraph stays untouched.";
    GitWriter::commit_with_session(
        &repo_str,
        raw_msg,
        false,
        SecretPolicy::Enforce,
        false,
        Some(&session),
    )
    .expect("commit with trailers disabled");
    let committed_msg = git(&repo, &["log", "-1", "--format=%B"]);
    assert_eq!(committed_msg.trim_end_matches('\n'), raw_msg);
    let trailers_off = git(&repo, &["log", "-1", "--format=%(trailers)"]);
    assert!(
        trailers_off.trim().is_empty(),
        "expected no trailers when disabled, got: {trailers_off:?}"
    );

    // 2. Explicitly enabled via git config waylode.provenanceTrailers true
    git(&repo, &["config", PROVENANCE_TRAILERS_CONFIG_KEY, "true"]);

    // 2a. GitWriter::quick_commit_with_session appends valid Git trailers
    std::fs::write(repo.join("enabled_quick.txt"), "on\n").expect("write");
    GitWriter::quick_commit_with_session(
        &repo_str,
        "feat: quick commit with trailers",
        SecretPolicy::Enforce,
        false,
        Some(&session),
    )
    .expect("quick_commit with trailers enabled");
    let trailers_quick = git(&repo, &["log", "-1", "--format=%(trailers)"]);
    assert!(
        trailers_quick.contains("Waylode-Session: trailer-session-001"),
        "expected Waylode-Session trailer, got: {trailers_quick:?}"
    );
    assert!(
        trailers_quick.contains("Waylode-Actor: agent"),
        "expected Waylode-Actor trailer, got: {trailers_quick:?}"
    );

    // 2b. Existing trailer block (e.g. Signed-off-by) is extended cleanly without extra blank line
    std::fs::write(repo.join("enabled_existing.txt"), "on2\n").expect("write");
    GitWriter::commit_files_with_session(
        &repo_str,
        "feat: commit with existing trailer\n\nSigned-off-by: Dev <dev@waylode.dev>",
        &["enabled_existing.txt".to_string()],
        Some(&session),
    )
    .expect("commit_files with existing trailer");
    let trailers_existing = git(&repo, &["log", "-1", "--format=%(trailers)"]);
    assert!(trailers_existing.contains("Signed-off-by: Dev <dev@waylode.dev>"));
    assert!(trailers_existing.contains("Waylode-Session: trailer-session-001"));
    assert!(trailers_existing.contains("Waylode-Actor: agent"));

    // 2c. LandQueue squash landing also appends valid Git trailers when enabled
    git(&repo, &["checkout", "-q", "-b", "trailer-target"]);
    let target_base = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    git(
        &repo,
        &["checkout", "-q", "-B", "feat/trailer-lq", &target_base],
    );
    std::fs::write(repo.join("lq_trailer.txt"), "lq\n").expect("write");
    git(&repo, &["add", "lq_trailer.txt"]);
    git(&repo, &["commit", "-q", "-m", "feat: lq branch"]);
    let lq_oid = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    git(&repo, &["checkout", "-q", "trailer-target"]);

    let queue = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
    let mut req = LandRequest::new(&repo, "feat/trailer-lq", "trailer-target", &lq_oid);
    req.verify_in_scratch = false;
    req.squash = true;
    req.session = Some(CommitSessionContext::new("lq-trailer-session", "claude"));
    let landed = queue.submit(req).expect("land with trailers");
    let trailers_lq = git(
        &repo,
        &["log", "-1", "--format=%(trailers)", &landed.landed_oid],
    );
    assert!(
        trailers_lq.contains("Waylode-Session: lq-trailer-session"),
        "expected Waylode-Session on LandQueue squash commit, got: {trailers_lq:?}"
    );
    assert!(
        trailers_lq.contains("Waylode-Actor: claude"),
        "expected Waylode-Actor on LandQueue squash commit, got: {trailers_lq:?}"
    );
}

#[test]
fn mcp_worktree_commit_schema_matches_snapshot() {
    let mut era = Era::Modern;
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(99)),
        method: "tools/list".to_string(),
        params: json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "prov-test", "version": "0" },
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }),
    };
    let resp = process_request(req, &mut era).expect("tools/list response");
    assert!(resp.error.is_none(), "tools/list error: {:?}", resp.error);
    let tools = resp.result.expect("result")["tools"]
        .as_array()
        .expect("tools array")
        .clone();
    let live_schema = tools
        .iter()
        .find(|t| t["name"] == "waylode_worktree_commit")
        .expect("waylode_worktree_commit tool")["inputSchema"]
        .clone();
    let snapshot: Value =
        serde_json::from_str(include_str!("../src/mcp/tool_input_schemas.snapshot.json"))
            .expect("parse schema snapshot");
    assert_eq!(live_schema, snapshot["waylode_worktree_commit"]);
}
