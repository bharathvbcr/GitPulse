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
#[cfg(unix)]
use waylode_lib::daemon::call_daemon_rpc;
use waylode_lib::daemon::{serve_streams, DaemonConfig, RpcResponse};
use waylode_lib::engine::best_of_n::{
    compare_worktree_diff_ephemeral, compare_worktree_files_ephemeral,
    compute_worktree_diff_metrics, BestOfNCandidateSpec, BestOfNCoordinator, BestOfNRace,
    PERSON_ONLY_RACE_ACTIONS,
};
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

/// Two lanes, recorded as the app records a race, with no agent.
fn recorded_race(root_str: &str) -> BestOfNRace {
    let lane = |provider: &str| BestOfNCandidateSpec {
        label: provider.into(),
        provider: provider.into(),
        model: None,
    };
    BestOfNCoordinator::new()
        .create_race(
            root_str,
            "Recorded race",
            "Change lib.rs",
            &[lane("claude"), lane("codex")],
            None,
        )
        .expect("record a race")
}

/// Everything a race action could change.
#[derive(Debug, PartialEq)]
struct RepositoryState {
    refs: String,
    worktrees: String,
    objects: BTreeSet<PathBuf>,
    records: Vec<(PathBuf, Vec<u8>)>,
}

fn repository_state(root: &Path) -> RepositoryState {
    let store = root.join(".git").join("gitpulse").join("races");
    let mut records: Vec<(PathBuf, Vec<u8>)> = std::fs::read_dir(&store)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let path = entry.path();
            let body = std::fs::read(&path).expect("race record");
            (path, body)
        })
        .collect();
    records.sort();
    RepositoryState {
        refs: git(root, &["show-ref"]),
        worktrees: git(root, &["worktree", "list", "--porcelain"]),
        objects: collect_object_files(&root.join(".git").join("objects")),
        records,
    }
}

/// Every person-only action, without a consent field and with it on and off,
/// plus params that would be invalid: the refusal must come before any of it is
/// read.
fn person_only_requests(root_str: &str, race: &BestOfNRace) -> Vec<serde_json::Value> {
    let mut requests = Vec::new();
    for action in PERSON_ONLY_RACE_ACTIONS {
        let method = format!("best_of_n.{action}");
        for consent in [None, Some(false), Some(true)] {
            let mut params = serde_json::json!({
                "repo_path": root_str,
                "race_id": race.id,
                "candidate_id": race.candidates[0].id,
                "title": "t",
                "prompt": "p",
                "duration_ms": 1,
                "cost_usd": 0.0,
                "candidates": [
                    { "label": "A", "provider": "claude", "model": null },
                    { "label": "B", "provider": "codex", "model": null }
                ]
            });
            if let Some(consent) = consent {
                params["acknowledged"] = consent.into();
                params["user_consented_multi_agent"] = consent.into();
            }
            requests.push(serde_json::json!({ "id": 1, "method": method, "params": params }));
        }
        requests.push(serde_json::json!({ "id": 1, "method": method }));
        requests.push(serde_json::json!({
            "id": 1, "method": method, "params": { "repo_path": "../not/a/repository" }
        }));
    }
    requests
}

#[test]
fn daemon_stdio_lists_and_compares_races_and_refuses_what_a_person_decides() {
    let (_dir, root, root_str) = init_trusted_repo();
    let race = recorded_race(&root_str);
    let cfg = DaemonConfig::new(Some(root.clone()));
    let before = repository_state(&root);
    assert_eq!(before.records.len(), 1, "the race has one record");

    let requests = person_only_requests(&root_str, &race);
    assert_eq!(requests.len(), PERSON_ONLY_RACE_ACTIONS.len() * 5);
    let answers = run_rpc_lines(&cfg, &requests);
    assert_eq!(answers.len(), requests.len());
    for (request, answer) in requests.iter().zip(&answers) {
        let error = answer.error.as_ref().expect("refused");
        assert!(answer.result.is_none(), "{request}");
        assert_eq!(error.kind, "person_only", "{request}: {error:?}");
        assert!(
            error.message.contains("a person starts and decides races"),
            "{error:?}"
        );
    }
    assert_eq!(
        repository_state(&root),
        before,
        "a refused call changed the race or the repository"
    );

    let reads = [
        serde_json::json!({
            "id": 1, "method": "best_of_n.list", "params": { "repo_path": root_str }
        }),
        serde_json::json!({
            "id": 2, "method": "best_of_n.compare",
            "params": { "repo_path": root_str, "race_id": race.id }
        }),
        serde_json::json!({ "id": 3, "method": "daemon.capabilities", "params": {} }),
    ];
    let answers = run_rpc_lines(&cfg, &reads);
    let listed = answers[0].result.as_ref().expect("list");
    assert_eq!(listed.as_array().map(Vec::len), Some(1));
    assert_eq!(listed[0]["id"], race.id);
    let compared = answers[1].result.as_ref().expect("compare");
    assert_eq!(compared["race_id"], race.id);
    assert_eq!(compared["rows"].as_array().map(Vec::len), Some(2));
    let methods = &answers[2].result.as_ref().expect("capabilities")["methods"];
    let races: Vec<&str> = methods
        .as_array()
        .expect("methods")
        .iter()
        .filter_map(|m| m.as_str())
        .filter(|m| m.starts_with("best_of_n."))
        .collect();
    assert_eq!(races, ["best_of_n.list", "best_of_n.compare"]);
    assert_eq!(repository_state(&root), before, "a read changed something");

    // The app goes on recording; the daemon answers from what is recorded now.
    let second = recorded_race(&root_str);
    let answers = run_rpc_lines(&cfg, &reads);
    let ids: BTreeSet<&str> = answers[0]
        .result
        .as_ref()
        .and_then(|v| v.as_array())
        .expect("list")
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert_eq!(ids, BTreeSet::from([race.id.as_str(), second.id.as_str()]));
}

#[cfg(unix)]
#[test]
fn daemon_unix_socket_lists_races_and_reports_clear_error_when_unavailable() {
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
    let race = recorded_race(&root_str);
    let before = repository_state(&root);
    let cfg = DaemonConfig::new(Some(root.clone()));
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
    // After an answer: the socket exists for an instant before its mode is set.
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "another account could open the daemon's socket"
        );
    }
    assert_eq!(list_res[0]["id"], race.id);
    let compared = call_daemon_rpc(
        "best_of_n.compare",
        serde_json::json!({ "repo_path": root_str, "race_id": race.id }),
        Some(&sock_path),
    )
    .expect("best_of_n.compare over unix socket");
    assert_eq!(compared["race_id"], race.id);

    for request in person_only_requests(&root_str, &race) {
        let method = request["method"].as_str().expect("method");
        let refused =
            call_daemon_rpc(method, request["params"].clone(), Some(&sock_path)).expect_err(method);
        assert!(
            refused.contains("person_only")
                && refused.contains("a person starts and decides races"),
            "{method}: {refused}"
        );
    }
    assert_eq!(
        repository_state(&root),
        before,
        "a refused call over the socket changed the race or the repository"
    );

    let _ = call_daemon_rpc("daemon.shutdown", serde_json::json!({}), Some(&sock_path));
    // Connect once more to wake the blocking accept loop if needed.
    let _ = std::os::unix::net::UnixStream::connect(&sock_path);
    server.join().expect("server thread exited cleanly");
}

#[cfg(unix)]
#[test]
fn daemon_unix_socket_refuses_mismatched_and_unreadable_peer_uid() {
    let (_dir, root, _root_str) = init_trusted_repo();
    let sock_dir = tempfile::tempdir().expect("socket tempdir");
    let sock_path = sock_dir.path().join("wayloded-peer-uid.sock");
    let server_sock = sock_path.clone();
    let server_cfg = DaemonConfig::new(Some(root));

    let call_idx = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let call_idx_server = std::sync::Arc::clone(&call_idx);
    let server = std::thread::spawn(move || {
        waylode_lib::daemon::serve_unix_socket_with_peer_uid(
            &server_sock,
            server_cfg,
            move |stream| {
                let real_uid = waylode_lib::local_socket::peer_uid(stream);
                match call_idx_server.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    // 1st peer: mismatched user identity.
                    0 => real_uid.map(|uid| uid.wrapping_add(1)),
                    // 2nd peer: unreadable credentials.
                    1 => None,
                    // Subsequent peers: real verified credentials.
                    _ => real_uid,
                }
            },
        )
        .expect("serve_unix_socket_with_peer_uid");
    });

    for _ in 0..80 {
        if sock_path.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(sock_path.exists(), "daemon socket was not created");

    // 1. Mismatched peer UID must be refused without serving an RPC response.
    let mismatched = call_daemon_rpc("daemon.ping", serde_json::json!({}), Some(&sock_path));
    assert!(
        mismatched.is_err(),
        "daemon must refuse peer with mismatched UID, got: {mismatched:?}"
    );

    // 2. Unreadable peer credentials (None) must also be refused.
    let unreadable = call_daemon_rpc("daemon.ping", serde_json::json!({}), Some(&sock_path));
    assert!(
        unreadable.is_err(),
        "daemon must refuse peer with unreadable credentials, got: {unreadable:?}"
    );

    // 3. A matching peer UID still succeeds on the live daemon socket.
    let ping = call_daemon_rpc("daemon.ping", serde_json::json!({}), Some(&sock_path))
        .expect("matching peer UID should succeed after refusals");
    assert_eq!(ping["ok"], true);

    let _ = call_daemon_rpc("daemon.shutdown", serde_json::json!({}), Some(&sock_path));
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
