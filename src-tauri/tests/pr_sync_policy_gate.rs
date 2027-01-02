// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests verifying `sync_pr_refs` remote validation and
//! `cmd_github_pr_sync_refs` policy gating.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use waylode_lib::commands::cmd_github_pr_sync_refs;
use waylode_lib::github::orchestrate::{sync_pr_refs, PrSyncRequest, PR_REF_PREFIX};
use waylode_lib::procguard::LockedSpawn;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
        .output_locked()
        .expect("git command failed to spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_trusted_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_path_buf();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@waylode.local"]);
    git(&repo, &["config", "user.name", "Waylode Test"]);
    std::fs::write(repo.join("README.md"), "seed\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-m", "initial"]);
    common::trust_repo(&repo);
    (dir, repo)
}

#[test]
fn sync_pr_refs_rejects_flag_url_and_unconfigured_remotes() {
    let (_dir, repo) = init_trusted_repo();
    let repo_path = repo.to_string_lossy().to_string();

    for bad_remote in [
        "--upload-pack=touch /tmp/pwned",
        "-o",
        "https://example.com/owner/repo.git",
        "file:///tmp/some-repo",
        "unconfigured-remote",
    ] {
        let req = PrSyncRequest {
            repo_path: repo_path.clone(),
            remote: Some(bad_remote.to_string()),
            pr_numbers: vec![1],
            offline: false,
        };
        assert!(
            sync_pr_refs(&req).is_err(),
            "sync_pr_refs must reject remote {bad_remote:?}"
        );
    }

    let default_req = PrSyncRequest {
        repo_path,
        remote: None,
        pr_numbers: vec![],
        offline: false,
    };
    assert!(
        sync_pr_refs(&default_req).is_err(),
        "online sync must reject unconfigured default remote 'origin'"
    );
}

#[test]
fn sync_pr_refs_fetches_configured_remote_and_works_offline_without_remotes() {
    // 1. Configured remote fetch succeeds.
    let upstream = tempfile::tempdir().expect("upstream tempdir");
    git(upstream.path(), &["init", "--bare", "-b", "main"]);

    let (_seed_dir, seed) = init_trusted_repo();
    let upstream_str = upstream.path().to_string_lossy().to_string();
    git(&seed, &["remote", "add", "origin", &upstream_str]);
    git(&seed, &["push", "origin", "main"]);

    git(&seed, &["checkout", "-b", "pr-9"]);
    std::fs::write(seed.join("pr9.txt"), "from pr 9\n").unwrap();
    git(&seed, &["add", "pr9.txt"]);
    git(&seed, &["commit", "-m", "pr 9"]);
    let pr9_sha = git(&seed, &["rev-parse", "HEAD"]);
    git(&seed, &["push", "origin", "HEAD:refs/pull/9/head"]);

    let (_local_dir, local) = init_trusted_repo();
    git(&local, &["remote", "add", "origin", &upstream_str]);
    let res = sync_pr_refs(&PrSyncRequest {
        repo_path: local.to_string_lossy().to_string(),
        remote: Some("origin".to_string()),
        pr_numbers: vec![9],
        offline: false,
    })
    .expect("configured remote sync must succeed");
    assert!(res.ok);
    assert_eq!(res.remote, "origin");
    assert_eq!(res.synced_prs, vec![9]);
    assert_eq!(res.total_local_refs, 1);
    assert!(res.warnings.is_empty(), "warnings: {:?}", res.warnings);
    assert_eq!(
        git(&local, &["rev-parse", "--verify", "refs/waylode/pr/9/head"]),
        pr9_sha
    );

    // 2. Offline mode works in a repository with no configured remotes.
    let (_offline_dir, offline_repo) = init_trusted_repo();
    let head = git(&offline_repo, &["rev-parse", "HEAD"]);
    git(
        &offline_repo,
        &["update-ref", &format!("{PR_REF_PREFIX}12/head"), &head],
    );
    let offline_res = sync_pr_refs(&PrSyncRequest {
        repo_path: offline_repo.to_string_lossy().to_string(),
        remote: None,
        pr_numbers: vec![],
        offline: true,
    })
    .expect("offline sync must succeed without configured remotes");
    assert!(offline_res.ok);
    assert!(offline_res.offline);
    assert_eq!(offline_res.synced_prs, vec![12]);
    assert_eq!(offline_res.total_local_refs, 1);
}

#[cfg(unix)]
#[test]
fn cmd_github_pr_sync_refs_enforces_policy_guard_online_and_skips_offline() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, repo_path) = init_trusted_repo();
    let repo = repo_path
        .canonicalize()
        .unwrap_or(repo_path)
        .to_string_lossy()
        .to_string();

    let sidecar_dir = tempfile::tempdir().expect("sidecar tempdir");
    let requests = sidecar_dir.path().join("requests.jsonl");
    let script = sidecar_dir.path().join("deny-fetch-manvi");
    let body = format!(
        r#"#!/bin/sh
reply() {{
  id=$(printf '%s' "$1" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  printf '{{"id":"%s","ok":true,"result":%s}}\n' "$id" "$2"
}}
IFS= read -r line || exit 1
reply "$line" '{{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "{requests}"
  reply "$line" '{{"action":"deny","rule":"command.not_allowed","severity":"hard","reason":"git fetch blocked by policy","target":"git fetch","task_id":"","demoted":"","degraded":[]}}'
done
"#,
        requests = requests.display()
    );
    std::fs::write(&script, body).expect("write fake sidecar");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Point the harness sidecar at our hermetic denying stand-in for this process.
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set("WAYLODE_MANVI_BIN", &script);

    // 1. Malformed remote is rejected before policy::guard is invoked.
    let bad = tauri::async_runtime::block_on(cmd_github_pr_sync_refs(
        repo.clone(),
        Some("--upload-pack=evil".to_string()),
        Some(vec![1]),
        Some(false),
    ))
    .expect_err("malformed remote must be rejected");
    assert!(
        bad.message.contains("Unsafe remote name"),
        "unexpected error: {}",
        bad.message
    );
    assert!(
        !requests.exists(),
        "malformed remote must not reach policy::guard"
    );

    // 2. Online sync fails closed when policy::guard blocks `git fetch`, and
    //    the judged command line includes `--` before the remote name.
    let blocked = tauri::async_runtime::block_on(cmd_github_pr_sync_refs(
        repo.clone(),
        Some("origin".to_string()),
        Some(vec![1]),
        Some(false),
    ))
    .expect_err("online sync must fail closed when policy::guard blocks git fetch");
    assert!(
        blocked.message.contains("git fetch blocked by policy"),
        "unexpected refusal message: {}",
        blocked.message
    );
    let sent = std::fs::read_to_string(&requests).expect("sidecar requests");
    assert!(
        sent.contains("git fetch --no-tags -- origin"),
        "judged command line must include `--` before remote: {sent}"
    );
    std::fs::remove_file(&requests).ok();

    // 3. Offline sync skips policy::guard and succeeds without remotes.
    let offline_res =
        tauri::async_runtime::block_on(cmd_github_pr_sync_refs(repo, None, None, Some(true)))
            .expect("offline sync must skip policy::guard and succeed");
    assert!(offline_res.ok);
    assert!(offline_res.offline);
    assert!(
        !requests.exists(),
        "offline sync must not invoke policy::guard"
    );
}
