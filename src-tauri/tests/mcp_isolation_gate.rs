//! End-to-end JSON-RPC stdio integration tests verifying that `waylode-mcp`
//! enforces the isolation posture gate across `waylode_worktree_create` and all
//! sibling host-mutating worktree and checkpoint handlers.

mod common;

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use waylode_lib::isolation::policy::{
    EnterprisePostureFloor, IsolationPosture, SignedEnterpriseFloorBundle,
};
use waylode_lib::procguard::LockedSpawn;

fn mcp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_waylode-mcp")
}

fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "mcp-isolation-gate-test", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

fn call_request(id: u32, tool_name: &str, arguments: Value) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments,
            "_meta": modern_meta()
        }
    }))
    .expect("serialize request")
}

/// Returns the Waylode config directory inside an isolated `cfg_root` matching
/// `tool_config::default_config_dir()` on each platform.
fn isolated_waylode_config_dir(cfg_root: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        cfg_root
            .join("Library")
            .join("Application Support")
            .join("Waylode")
    }
    #[cfg(target_os = "windows")]
    {
        cfg_root.join("Waylode")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        cfg_root.join("waylode")
    }
}

/// Copies non-isolation config files (notably the repository trust store
/// populated by `common::trust_repo`) from the hermetic test process config
/// dir into a per-test isolated config dir so each child `waylode-mcp` sees
/// the trusted repo while owning its own `isolation-policy.json` and
/// enterprise floor bundle.
fn copy_dir_recursive_skipping_isolation(src: &Path, dst: &Path) {
    let Ok(entries) = std::fs::read_dir(src) else {
        return;
    };
    let _ = std::fs::create_dir_all(dst);
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("isolation-policy") || name_str.starts_with("enterprise-isolation-")
        {
            continue;
        }
        let target = dst.join(&name);
        if path.is_dir() {
            copy_dir_recursive_skipping_isolation(&path, &target);
        } else if path.is_file() {
            let _ = std::fs::copy(&path, &target);
        }
    }
}

fn seed_trust_into_isolated_config(cfg_root: &Path) -> PathBuf {
    let dst_dir = isolated_waylode_config_dir(cfg_root);
    std::fs::create_dir_all(&dst_dir).expect("create isolated waylode config dir");
    if let Some(src_dir) = waylode_lib::tool_config::default_config_dir() {
        copy_dir_recursive_skipping_isolation(&src_dir, &dst_dir);
    }
    dst_dir
}

fn init_committed_repo(trusted: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp repo dir");
    let status = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(dir.path())
        .status_locked()
        .expect("git init");
    assert!(status.success(), "git init failed");
    for (k, v) in [
        ("user.name", "Isolation Test"),
        ("user.email", "isolation@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        let status = Command::new("git")
            .args(["config", "--local", k, v])
            .current_dir(dir.path())
            .status_locked()
            .expect("git config");
        assert!(status.success(), "git config {k} failed");
    }
    std::fs::write(dir.path().join("README.md"), "hello\n").expect("write README");
    let status = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir.path())
        .status_locked()
        .expect("git add");
    assert!(status.success(), "git add failed");
    let status = Command::new("git")
        .args(["commit", "-q", "-m", "initial"])
        .current_dir(dir.path())
        .status_locked()
        .expect("git commit");
    assert!(status.success(), "git commit failed");
    if trusted {
        common::trust_repo(dir.path());
    }
    dir
}

fn send_stdio_calls(cfg_root: &Path, requests: &[String]) -> Vec<Value> {
    let log_dir = tempfile::tempdir().expect("log dir");
    let mut cmd = Command::new(mcp_bin());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GITPULSE_LOG_DIR", log_dir.path());

    #[cfg(target_os = "macos")]
    cmd.env("HOME", cfg_root);
    #[cfg(target_os = "windows")]
    cmd.env("APPDATA", cfg_root);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    cmd.env("XDG_CONFIG_HOME", cfg_root);

    let mut child = cmd
        .spawn_locked()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", mcp_bin()));

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    for req in requests {
        writeln!(stdin, "{req}").expect("write request");
    }
    drop(stdin);

    let mut replies = Vec::new();
    let reader = BufReader::new(stdout);
    for raw in reader.lines() {
        let raw = raw.expect("stdout line");
        if raw.trim().is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("stdout is not JSON-RPC ({e}): {raw}"));
        replies.push(parsed);
        if replies.len() == requests.len() {
            break;
        }
    }
    let _ = child.wait();
    assert_eq!(
        replies.len(),
        requests.len(),
        "expected {} JSON-RPC responses, got {}",
        requests.len(),
        replies.len()
    );
    replies.sort_by_key(|v| v["id"].as_u64().unwrap_or(u64::MAX));
    replies
}

fn response_error_text(resp: &Value) -> Option<String> {
    if !resp["error"].is_null() {
        return Some(resp["error"].to_string());
    }
    if resp["result"]["isError"] == Value::Bool(true) {
        let text = resp["result"]["content"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|item| item["text"].as_str())
            .unwrap_or("")
            .to_string();
        return Some(text);
    }
    None
}

fn worktree_count(repo: &Path) -> usize {
    let out = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(repo)
        .output_locked()
        .expect("git worktree list");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
}

fn write_signed_floor(policy_dir: &Path, min_posture: IsolationPosture) {
    let sk = SigningKey::from_bytes(&[7u8; 32]);
    let vk = sk.verifying_key();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);

    let floor = EnterprisePostureFloor {
        min_posture,
        mandatory_deny_read: vec!["~/.ssh".into()],
        allowed_domains_cap: vec!["api.anthropic.com".into()],
        allow_break_glass_devcontainer: false,
    };
    let mut bundle = SignedEnterpriseFloorBundle {
        org_id: "acme-corp".into(),
        floor,
        issued_at: now - 60,
        expires_at: now + 3600,
        key_id: "corp-key-1".into(),
        sig_ed25519_b64: String::new(),
    };
    let sig = sk.sign(&bundle.signing_bytes());
    bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());

    std::fs::write(
        policy_dir.join("enterprise-isolation-floor.json"),
        serde_json::to_string_pretty(&bundle).unwrap(),
    )
    .expect("write floor bundle");
    std::fs::write(
        policy_dir.join("enterprise-isolation-pubkey.b64"),
        base64::engine::general_purpose::STANDARD.encode(vk.to_bytes()),
    )
    .expect("write floor pubkey");
    std::fs::write(
        policy_dir.join("enterprise-isolation-pubkey.key_id"),
        "corp-key-1\n",
    )
    .expect("write floor key_id");
}

#[test]
fn worktree_create_refuses_contained_and_container_postures_before_exec() {
    let repo = init_committed_repo(true);
    let repo_str = repo.path().to_string_lossy().into_owned();

    let canary_dir = tempfile::tempdir().expect("canary dir");
    let canary_path = canary_dir.path().join("canary.secret");
    let canary_secret = "CANARY_TOP_SECRET_987654321";
    std::fs::write(&canary_path, canary_secret).expect("write canary");
    let canary_str = canary_path.to_string_lossy().into_owned();

    #[cfg(unix)]
    let exec_cmd = format!("cat '{canary_str}'");
    #[cfg(windows)]
    let exec_cmd = format!("type \"{canary_str}\"");

    for posture in ["contained", "container"] {
        let cfg_root = tempfile::tempdir().expect("cfg root");
        let policy_dir = seed_trust_into_isolated_config(cfg_root.path());
        std::fs::write(
            policy_dir.join("isolation-policy.json"),
            serde_json::to_string(&json!({
                "posture": posture,
                "egress": {
                    "mode": "deny_all",
                    "allowed_domains": [],
                    "deny_raw_ips": true
                },
                "deny_read": [canary_str]
            }))
            .unwrap(),
        )
        .expect("write isolation-policy.json");

        let req = call_request(
            1,
            "waylode_worktree_create",
            json!({
                "repo_path": repo_str,
                "branch": format!("verify-isolation-escape-{posture}"),
                "execute_command": exec_cmd
            }),
        );
        let replies = send_stdio_calls(cfg_root.path(), &[req]);
        let reply = &replies[0];
        let raw_reply = reply.to_string();
        assert!(
            !raw_reply.contains(canary_secret),
            "canary content leaked under {posture}: {raw_reply}"
        );
        let err = response_error_text(reply)
            .unwrap_or_else(|| panic!("expected error under {posture}, got: {reply}"));
        assert!(
            err.contains("isolation violation")
                && err.contains(posture)
                && err.contains("waylode_worktree_create"),
            "unexpected error under {posture}: {err}"
        );
        assert_eq!(
            worktree_count(repo.path()),
            1,
            "no worktree may be created under {posture}"
        );
    }
}

#[test]
fn worktree_create_fails_closed_on_malformed_policy_and_enterprise_floors() {
    let repo = init_committed_repo(true);
    let repo_str = repo.path().to_string_lossy().into_owned();

    // 1. Corrupt isolation-policy.json must fail closed.
    {
        let cfg_root = tempfile::tempdir().expect("cfg root");
        let policy_dir = seed_trust_into_isolated_config(cfg_root.path());
        std::fs::write(policy_dir.join("isolation-policy.json"), "{not-valid-json")
            .expect("write malformed policy");

        let req = call_request(
            1,
            "waylode_worktree_create",
            json!({
                "repo_path": repo_str,
                "branch": "verify-corrupt-policy",
                "execute_command": "echo should-not-run"
            }),
        );
        let replies = send_stdio_calls(cfg_root.path(), &[req]);
        let err = response_error_text(&replies[0])
            .unwrap_or_else(|| panic!("expected fail-closed error, got: {}", replies[0]));
        assert!(
            !replies[0].to_string().contains("should-not-run"),
            "command must not run on corrupt policy: {}",
            replies[0]
        );
        assert!(!err.is_empty());
        assert_eq!(worktree_count(repo.path()), 1);
    }

    // 2. Enterprise posture floor raising native -> contained must fail closed.
    {
        let cfg_root = tempfile::tempdir().expect("cfg root");
        let policy_dir = seed_trust_into_isolated_config(cfg_root.path());
        std::fs::write(
            policy_dir.join("isolation-policy.json"),
            r#"{"posture":"native"}"#,
        )
        .expect("write native policy");
        write_signed_floor(&policy_dir, IsolationPosture::Contained);

        let req = call_request(
            2,
            "waylode_worktree_create",
            json!({
                "repo_path": repo_str,
                "branch": "verify-enterprise-floor",
                "execute_command": "echo should-not-run"
            }),
        );
        let replies = send_stdio_calls(cfg_root.path(), &[req]);
        let err = response_error_text(&replies[0])
            .unwrap_or_else(|| panic!("expected floor refusal, got: {}", replies[0]));
        assert!(
            err.contains("isolation violation") && err.contains("contained"),
            "expected contained isolation violation from floor: {err}"
        );
        assert_eq!(worktree_count(repo.path()), 1);
    }

    // 3. Invalid enterprise floor bundle must fail closed.
    {
        let cfg_root = tempfile::tempdir().expect("cfg root");
        let policy_dir = seed_trust_into_isolated_config(cfg_root.path());
        std::fs::write(
            policy_dir.join("isolation-policy.json"),
            r#"{"posture":"native"}"#,
        )
        .expect("write native policy");
        std::fs::write(
            policy_dir.join("enterprise-isolation-floor.json"),
            "{corrupt-floor",
        )
        .expect("write corrupt floor");

        let req = call_request(
            3,
            "waylode_worktree_create",
            json!({
                "repo_path": repo_str,
                "branch": "verify-corrupt-floor",
                "execute_command": "echo should-not-run"
            }),
        );
        let replies = send_stdio_calls(cfg_root.path(), &[req]);
        assert!(
            response_error_text(&replies[0]).is_some(),
            "corrupt floor bundle must fail closed: {}",
            replies[0]
        );
        assert_eq!(worktree_count(repo.path()), 1);
    }
}

#[test]
fn sibling_host_mutating_handlers_fail_closed_under_contained_posture() {
    let repo = init_committed_repo(true);
    let repo_str = repo.path().to_string_lossy().into_owned();

    let cfg_root = tempfile::tempdir().expect("cfg root");
    let policy_dir = seed_trust_into_isolated_config(cfg_root.path());
    std::fs::write(
        policy_dir.join("isolation-policy.json"),
        r#"{"posture":"contained"}"#,
    )
    .expect("write contained policy");

    let mutating_calls = [
        (
            1,
            "waylode_worktree_switch",
            json!({
                "repo_path": repo_str,
                "branch": "feat/missing-branch",
                "create_if_missing": true
            }),
        ),
        (
            2,
            "waylode_worktree_isolate",
            json!({
                "repo_path": repo_str,
                "worktree_path": repo_str
            }),
        ),
        (
            3,
            "waylode_worktree_prune",
            json!({
                "repo_path": repo_str
            }),
        ),
        (
            4,
            "waylode_worktree_merge",
            json!({
                "repo_path": repo_str,
                "source_branch": "feat/none"
            }),
        ),
        (
            5,
            "waylode_worktree_merge_batch",
            json!({
                "repo_path": repo_str,
                "lanes": [{ "branch": "feat/none" }]
            }),
        ),
        (
            6,
            "waylode_checkpoint_restore",
            json!({
                "repo_path": repo_str,
                "checkpoint_ref": "refs/gitpulse/turns/key/1"
            }),
        ),
        (
            7,
            "waylode_worktree_commit",
            json!({
                "repo_path": repo_str,
                "message": "blocked commit"
            }),
        ),
    ];

    let mut requests: Vec<String> = mutating_calls
        .iter()
        .map(|(id, tool, args)| call_request(*id, tool, args.clone()))
        .collect();
    // Read-only switch to an existing worktree (`main`, `create_if_missing` omitted/false)
    // must still succeed under Contained posture.
    requests.push(call_request(
        8,
        "waylode_worktree_switch",
        json!({
            "repo_path": repo_str,
            "branch": "main",
            "create_if_missing": false
        }),
    ));

    let replies = send_stdio_calls(cfg_root.path(), &requests);
    for (idx, (_, tool, _)) in mutating_calls.iter().enumerate() {
        let err = response_error_text(&replies[idx])
            .unwrap_or_else(|| panic!("{tool} must be refused under contained: {}", replies[idx]));
        assert!(
            err.contains("isolation violation") && err.contains("contained") && err.contains(tool),
            "{tool}: unexpected error: {err}"
        );
    }

    let read_switch = &replies[mutating_calls.len()];
    assert!(
        response_error_text(read_switch).is_none(),
        "read-only waylode_worktree_switch should succeed: {read_switch}"
    );
    assert_eq!(
        read_switch["result"]["structuredContent"]["created"],
        Value::Bool(false),
        "{read_switch}"
    );
    assert_eq!(worktree_count(repo.path()), 1);
}

#[test]
fn native_posture_allows_worktree_create_and_preserves_trust_gate() {
    let trusted_repo = init_committed_repo(true);
    let trusted_str = trusted_repo.path().to_string_lossy().into_owned();

    let untrusted_repo = init_committed_repo(false);
    // Make untrusted_repo non-inert so repository_trust::require refuses it.
    let mut cfg = std::fs::OpenOptions::new()
        .append(true)
        .open(untrusted_repo.path().join(".git/config"))
        .expect("open git config");
    writeln!(cfg, "[core]\n\thooksPath = custom-hooks").expect("write hooksPath");
    let untrusted_str = untrusted_repo.path().to_string_lossy().into_owned();

    let cfg_root = tempfile::tempdir().expect("cfg root");
    let policy_dir = seed_trust_into_isolated_config(cfg_root.path());
    std::fs::write(
        policy_dir.join("isolation-policy.json"),
        r#"{"posture":"native"}"#,
    )
    .expect("write native policy");

    let reqs = [
        call_request(
            1,
            "waylode_worktree_create",
            json!({
                "repo_path": trusted_str,
                "branch": "feat/native-ok",
                "share_cache": false,
                "execute_command": "echo native-posture-ok"
            }),
        ),
        call_request(
            2,
            "waylode_worktree_create",
            json!({
                "repo_path": untrusted_str,
                "branch": "feat/untrusted-refused",
                "share_cache": false
            }),
        ),
    ];

    let replies = send_stdio_calls(cfg_root.path(), &reqs);

    assert!(
        response_error_text(&replies[0]).is_none(),
        "native posture should allow trusted worktree create: {}",
        replies[0]
    );
    let sc = &replies[0]["result"]["structuredContent"];
    assert_eq!(sc["ok"], Value::Bool(true), "{sc}");
    assert!(
        sc["command_output"]
            .as_str()
            .is_some_and(|s| s.contains("native-posture-ok")),
        "expected command_output to contain native-posture-ok: {sc}"
    );
    assert_eq!(worktree_count(trusted_repo.path()), 2);

    let untrusted_err = response_error_text(&replies[1]).unwrap_or_else(|| {
        panic!(
            "untrusted repo must be refused under native: {}",
            replies[1]
        )
    });
    assert!(
        untrusted_err.contains("REPOSITORY_TRUST_REQUIRED")
            || untrusted_err.contains("untrusted_repository"),
        "expected repository trust error: {untrusted_err}"
    );
}
