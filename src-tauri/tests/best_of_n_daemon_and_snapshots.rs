// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless integration tests for Best-of-N daemon RPC (`wayloded`),
//! ephemeral quarantined worktree snapshots, Unix socket proxying, and
//! double-gated `research-patch-fusion` on dirty candidate worktrees.

mod common;

use std::collections::BTreeSet;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use waylode_lib::daemon::{
    call_daemon_rpc, serve_streams, DaemonConfig, RpcResponse, MAX_FRAME_BYTES,
};
use waylode_lib::engine::best_of_n::{
    compare_worktree_diff_ephemeral, compare_worktree_files_ephemeral,
    compute_worktree_diff_metrics, ActiveCandidateHandle, BestOfNCandidateSpec, BestOfNCoordinator,
    CandidateLaunchRequest, CandidateLauncher, CandidateRunOutcome,
};
use waylode_lib::ipc_error::CommandError;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::repository_trust::{grant, inspect};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.dev")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.dev")
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_trusted_repo() -> (tempfile::TempDir, PathBuf, String) {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).expect("mkdir repo");
    git(&root, &["init", "-b", "main"]);
    std::fs::create_dir_all(root.join(".waylode")).expect("mkdir .waylode");
    std::fs::write(
        root.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .expect("write ci.toml");
    std::fs::write(root.join("lib.rs"), "pub fn value() -> i32 { 1 }\n").expect("write lib.rs");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "initial commit"]);
    let canon = root.canonicalize().expect("canonicalize repo");
    let raw = canon.to_string_lossy().into_owned();
    let preview = inspect(&raw).expect("inspect repo");
    grant(&raw, &preview.identity, false).expect("grant trust");
    (dir, canon, raw)
}

fn collect_object_files(objects_dir: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![objects_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path);
            }
        }
    }
    out
}

/// Deterministic local mock candidate launcher (zero external API spend).
struct MockCandidateLauncher {
    launches: Arc<AtomicUsize>,
    commit_changes: bool,
}

impl CandidateLauncher for MockCandidateLauncher {
    fn launch(
        &self,
        req: CandidateLaunchRequest,
        on_complete: Box<dyn FnOnce(CandidateRunOutcome) + Send + 'static>,
    ) -> Result<ActiveCandidateHandle, CommandError> {
        let idx = self.launches.fetch_add(1, Ordering::SeqCst);
        let commit_changes = self.commit_changes;
        std::thread::spawn(move || {
            let wt = Path::new(&req.worktree_path);
            let filename = format!("candidate_{idx}.txt");
            let _ = std::fs::write(
                wt.join(&filename),
                format!("output from {}\n", req.provider),
            );
            if commit_changes {
                git(wt, &["add", &filename]);
                git(wt, &["commit", "-m", &format!("mock commit {idx}")]);
            }
            on_complete(CandidateRunOutcome {
                duration_ms: 25,
                cost_usd: 0.0,
                error: None,
            });
        });
        Ok(ActiveCandidateHandle::new(None, || {}))
    }
}

fn run_rpc_lines(cfg: &DaemonConfig, requests: &[serde_json::Value]) -> Vec<RpcResponse> {
    let payload = requests
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut output = Vec::new();
    serve_streams(
        BufReader::new(Cursor::new(payload.into_bytes())),
        &mut output,
        cfg,
    )
    .expect("serve_streams");
    let text = String::from_utf8(output).expect("utf8");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid RpcResponse"))
        .collect()
}

#[test]
fn dirty_worktree_diff_metrics_reflect_uncommitted_edits_with_zero_main_odb_writes() {
    let (_dir, root, root_str) = init_trusted_repo();
    let coordinator = BestOfNCoordinator::new();
    let wt_parent = root.join(".gitpulse").join("races");
    let race = coordinator
        .create_race(
            &root_str,
            "Dirty candidate metrics",
            "Modify lib.rs and add helper.rs without committing",
            &[
                BestOfNCandidateSpec {
                    label: "Claude".into(),
                    provider: "claude".into(),
                    model: None,
                },
                BestOfNCandidateSpec {
                    label: "Codex".into(),
                    provider: "codex".into(),
                    model: None,
                },
            ],
            Some(&wt_parent),
        )
        .expect("create race");

    let cand_wt = PathBuf::from(&race.candidates[0].worktree_path);
    std::fs::write(
        cand_wt.join("lib.rs"),
        "pub fn value() -> i32 { 42 }\npub fn extra() -> i32 { 7 }\n",
    )
    .expect("edit lib.rs");
    std::fs::write(
        cand_wt.join("helper.rs"),
        "pub fn help() -> bool { true }\n",
    )
    .expect("add helper.rs");

    let objects_dir = root.join(".git").join("objects");
    let before_objects = collect_object_files(&objects_dir);
    let before_head = git(&cand_wt, &["rev-parse", "HEAD"]);
    let before_refs = git(&root, &["show-ref"]);

    let metrics = compute_worktree_diff_metrics(&cand_wt, &race.base_oid)
        .expect("compute_worktree_diff_metrics");
    let files = compare_worktree_files_ephemeral(
        &root_str,
        &race.base_oid,
        &race.candidates[0].worktree_path,
    )
    .expect("compare_worktree_files_ephemeral");
    let diff = compare_worktree_diff_ephemeral(
        &root_str,
        &race.base_oid,
        &race.candidates[0].worktree_path,
        Some("lib.rs"),
        false,
    )
    .expect("compare_worktree_diff_ephemeral");

    let after_objects = collect_object_files(&objects_dir);
    let after_head = git(&cand_wt, &["rev-parse", "HEAD"]);
    let after_refs = git(&root, &["show-ref"]);

    assert_eq!(
        before_objects, after_objects,
        "ephemeral tree synthesis must write zero objects into the main repository ODB"
    );
    assert_eq!(before_head, after_head, "candidate HEAD must not move");
    assert_eq!(before_refs, after_refs, "repository refs must not change");
    assert_eq!(
        metrics.files_changed, 2,
        "expected both modified tracked file and untracked file in diff metrics, got {metrics:?}"
    );
    assert!(
        metrics.insertions >= 3,
        "expected non-zero insertions for dirty edits, got {metrics:?}"
    );
    assert!(
        metrics.deletions >= 1,
        "expected non-zero deletions for replaced line, got {metrics:?}"
    );
    let file_paths: BTreeSet<&str> = files.files.iter().map(|f| f.path.as_str()).collect();
    assert!(
        file_paths.contains("lib.rs") && file_paths.contains("helper.rs"),
        "expected ephemeral compare files to contain lib.rs and helper.rs, got {file_paths:?}"
    );
    assert!(
        diff.text.contains("+pub fn value() -> i32 { 42 }"),
        "expected ephemeral unified diff to contain dirty edit, got: {}",
        diff.text
    );
}

#[test]
fn daemon_stdio_ndjson_supports_best_of_n_rpc_lifecycle_with_mock_launcher() {
    let (_dir, root, root_str) = init_trusted_repo();
    let launches = Arc::new(AtomicUsize::new(0));
    let coordinator = Arc::new(BestOfNCoordinator::new());
    let launcher = Arc::new(MockCandidateLauncher {
        launches: Arc::clone(&launches),
        commit_changes: true,
    });
    let cfg = DaemonConfig {
        default_repo: Some(root.clone()),
        ptyd_dir: None,
        max_frame_bytes: MAX_FRAME_BYTES,
        best_of_n_coordinator: Some(Arc::clone(&coordinator)),
        best_of_n_launcher: Some(launcher),
    };

    // 1. List empty, reject unconsented start, reject unsupported provider, then start consented race.
    let resps = run_rpc_lines(
        &cfg,
        &[
            serde_json::json!({
                "id": 1,
                "method": "best_of_n.list",
                "params": { "repo_path": root_str }
            }),
            serde_json::json!({
                "id": 2,
                "method": "best_of_n.start",
                "params": {
                    "repo_path": root_str,
                    "title": "Unconsented",
                    "prompt": "Should fail",
                    "candidates": [
                        { "label": "A", "provider": "claude", "model": null },
                        { "label": "B", "provider": "codex", "model": null }
                    ],
                    "acknowledged": false
                }
            }),
            serde_json::json!({
                "id": 3,
                "method": "best_of_n.start",
                "params": {
                    "repo_path": root_str,
                    "title": "Unsupported",
                    "prompt": "Should fail",
                    "candidates": [
                        { "label": "A", "provider": "claude", "model": null },
                        { "label": "B", "provider": "gemini", "model": null }
                    ],
                    "acknowledged": true
                }
            }),
            serde_json::json!({
                "id": 4,
                "method": "best_of_n.start",
                "params": {
                    "repo_path": root_str,
                    "title": "Headless race",
                    "prompt": "Implement deterministic change",
                    "candidates": [
                        { "label": "Claude", "provider": "claude", "model": null },
                        { "label": "Codex", "provider": "codex", "model": null }
                    ],
                    "acknowledged": true
                }
            }),
            serde_json::json!({
                "id": 5,
                "method": "daemon.shutdown",
                "params": {}
            }),
        ],
    );
    assert_eq!(resps.len(), 5);
    assert!(
        resps[0].error.is_none(),
        "list failed: {:?}",
        resps[0].error
    );
    assert!(
        resps[1].error.is_some(),
        "unconsented start must be refused"
    );
    assert!(
        resps[2].error.is_some(),
        "unsupported provider must be refused"
    );
    assert!(
        resps[3].error.is_none(),
        "consented start failed: {:?}",
        resps[3].error
    );

    let race = resps[3].result.as_ref().expect("race result");
    let race_id = race["id"].as_str().expect("race id").to_string();
    let winner_id = race["candidates"][0]["id"]
        .as_str()
        .expect("cand 0 id")
        .to_string();

    // Wait briefly for the deterministic local mock launcher threads to finish.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while launches.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        launches.load(Ordering::SeqCst),
        2,
        "mock launcher should have run for both candidates"
    );

    // 2. record_run, verify, compare, promote, and cancel on a second race.
    let resps2 = run_rpc_lines(
        &cfg,
        &[
            serde_json::json!({
                "id": 10,
                "method": "best_of_n.record_run",
                "params": {
                    "repo_path": root_str,
                    "race_id": race_id,
                    "candidate_id": winner_id,
                    "duration_ms": 42,
                    "cost_usd": 0.01,
                    "error": null
                }
            }),
            serde_json::json!({
                "id": 11,
                "method": "best_of_n.verify",
                "params": {
                    "repo_path": root_str,
                    "race_id": race_id,
                    "candidate_id": winner_id
                }
            }),
            serde_json::json!({
                "id": 12,
                "method": "best_of_n.compare",
                "params": {
                    "repo_path": root_str,
                    "race_id": race_id
                }
            }),
            serde_json::json!({
                "id": 13,
                "method": "best_of_n.promote",
                "params": {
                    "repo_path": root_str,
                    "race_id": race_id,
                    "candidate_id": winner_id,
                    "require_ci_pass": true
                }
            }),
            serde_json::json!({
                "id": 14,
                "method": "daemon.shutdown",
                "params": {}
            }),
        ],
    );
    assert_eq!(resps2.len(), 5);
    assert!(
        resps2[0].error.is_none(),
        "record_run failed: {:?}",
        resps2[0].error
    );
    assert!(
        resps2[1].error.is_none(),
        "verify failed: {:?}",
        resps2[1].error
    );
    assert!(
        resps2[2].error.is_none(),
        "compare failed: {:?}",
        resps2[2].error
    );
    assert!(
        resps2[3].error.is_none(),
        "promote failed: {:?}",
        resps2[3].error
    );
    let promoted = resps2[3].result.as_ref().expect("promote result");
    assert_eq!(promoted["race"]["status"], "promoted");
    assert_eq!(promoted["race"]["winner_id"], winner_id);

    // 3. Start a second race and cancel it via daemon RPC.
    let resps3 = run_rpc_lines(
        &cfg,
        &[
            serde_json::json!({
                "id": 20,
                "method": "best_of_n.start",
                "params": {
                    "repo_path": root_str,
                    "title": "Cancelable race",
                    "prompt": "Cancel me",
                    "candidates": [
                        { "label": "C1", "provider": "claude", "model": null },
                        { "label": "C2", "provider": "codex", "model": null }
                    ],
                    "acknowledged": true
                }
            }),
            serde_json::json!({
                "id": 21,
                "method": "daemon.shutdown",
                "params": {}
            }),
        ],
    );
    assert!(
        resps3[0].error.is_none(),
        "second start failed: {:?}",
        resps3[0].error
    );
    let race2_id = resps3[0].result.as_ref().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let resps4 = run_rpc_lines(
        &cfg,
        &[
            serde_json::json!({
                "id": 22,
                "method": "best_of_n.cancel",
                "params": {
                    "repo_path": root_str,
                    "race_id": race2_id
                }
            }),
            serde_json::json!({
                "id": 23,
                "method": "daemon.shutdown",
                "params": {}
            }),
        ],
    );
    assert!(
        resps4[0].error.is_none(),
        "cancel failed: {:?}",
        resps4[0].error
    );
    assert_eq!(resps4[0].result.as_ref().unwrap()["status"], "cancelled");
}

#[cfg(unix)]
#[test]
fn daemon_unix_socket_proxies_best_of_n_and_reports_clear_error_when_unavailable() {
    let (_dir, root, root_str) = init_trusted_repo();
    let missing_sock = _dir.path().join("does-not-exist.sock");
    let err = call_daemon_rpc(
        "best_of_n.list",
        serde_json::json!({ "repo_path": root_str }),
        Some(&missing_sock),
    )
    .expect_err("unavailable daemon must return clear error");
    assert!(
        err.contains("wayloded --listen") || err.contains("WAYLODE_DAEMON_SOCKET"),
        "expected actionable daemon unavailable message, got: {err}"
    );

    let sock_path = _dir.path().join("wayloded-test.sock");
    let cfg = DaemonConfig {
        default_repo: Some(root),
        ptyd_dir: None,
        max_frame_bytes: MAX_FRAME_BYTES,
        best_of_n_coordinator: Some(Arc::new(BestOfNCoordinator::new())),
        best_of_n_launcher: None,
    };
    let sock_for_thread = sock_path.clone();
    let server = std::thread::spawn(move || {
        waylode_lib::daemon::serve_unix_socket(&sock_for_thread, cfg).expect("serve_unix_socket");
    });

    // Wait for socket to appear.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !sock_path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(sock_path.exists(), "daemon socket was not created");

    let list_res = call_daemon_rpc(
        "best_of_n.list",
        serde_json::json!({ "repo_path": root_str }),
        Some(&sock_path),
    )
    .expect("best_of_n.list over unix socket");
    assert!(
        list_res.is_array(),
        "expected array of races from best_of_n.list, got {list_res}"
    );

    let _ = call_daemon_rpc("daemon.shutdown", serde_json::json!({}), Some(&sock_path));
    // Connect once more to wake the blocking accept loop if needed.
    let _ = std::os::unix::net::UnixStream::connect(&sock_path);
    server.join().expect("server thread exited cleanly");
}

#[cfg(feature = "research-patch-fusion")]
#[test]
fn evaluate_race_fusion_synthesizes_ephemeral_trees_for_dirty_candidates_with_zero_main_odb_writes()
{
    let (_dir, root, root_str) = init_trusted_repo();
    let coordinator = BestOfNCoordinator::new();
    let wt_parent = root.join(".gitpulse").join("races");
    let race = coordinator
        .create_race(
            &root_str,
            "Dirty patch fusion",
            "Two dirty non-overlapping edits",
            &[
                BestOfNCandidateSpec {
                    label: "Claude".into(),
                    provider: "claude".into(),
                    model: None,
                },
                BestOfNCandidateSpec {
                    label: "Codex".into(),
                    provider: "codex".into(),
                    model: None,
                },
            ],
            Some(&wt_parent),
        )
        .expect("create race");

    let wt_a = PathBuf::from(&race.candidates[0].worktree_path);
    let wt_b = PathBuf::from(&race.candidates[1].worktree_path);
    std::fs::write(wt_a.join("alpha.rs"), "pub fn alpha() -> i32 { 1 }\n").expect("write alpha");
    std::fs::write(wt_b.join("beta.rs"), "pub fn beta() -> i32 { 2 }\n").expect("write beta");

    let objects_dir = root.join(".git").join("objects");
    let before_objects = collect_object_files(&objects_dir);
    let before_refs = git(&root, &["show-ref"]);
    let before_head_a = git(&wt_a, &["rev-parse", "HEAD"]);
    let before_head_b = git(&wt_b, &["rev-parse", "HEAD"]);

    // Double-gate: compile-time feature + runtime env var.
    let serial = common::env::env_serial();
    let fusion_on = common::env::bind_env(&serial).set("WAYLODE_RESEARCH_PATCH_FUSION", "1");
    let cfg = waylode_lib::engine::research_patch_fusion::FusionConfig::default();
    let report = coordinator
        .evaluate_race_fusion(&race.id, &cfg, None, None)
        .expect("evaluate_race_fusion");
    drop(fusion_on);

    let after_objects = collect_object_files(&objects_dir);
    let after_refs = git(&root, &["show-ref"]);
    let after_head_a = git(&wt_a, &["rev-parse", "HEAD"]);
    let after_head_b = git(&wt_b, &["rev-parse", "HEAD"]);

    assert_eq!(
        before_objects, after_objects,
        "patch fusion on dirty candidates must write zero objects to main ODB"
    );
    assert_eq!(before_refs, after_refs, "refs must not change");
    assert_eq!(
        before_head_a, after_head_a,
        "candidate A HEAD must not move"
    );
    assert_eq!(
        before_head_b, after_head_b,
        "candidate B HEAD must not move"
    );
    assert!(
        report.fused_tree_oid.is_some() || report.ecf_plan.is_some(),
        "expected fusion evaluation to synthesize ephemeral trees for dirty candidates: {report:?}"
    );
}
