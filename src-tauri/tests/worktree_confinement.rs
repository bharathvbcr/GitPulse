// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Regression tests verifying registered-worktree confinement across
//! `plan_merge_queue_report`, `devmap::serve::merge_queue_plan`, vendored
//! `devmap-query`, and the MCP `waylode_merge_queue_plan` tool.

mod common;

use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use waylode_lib::devmap::serve::{self, MergeQueuePlanRequest};
use waylode_lib::engine::land_queue::plan_merge_queue_report;
use waylode_lib::mcp::{self, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn;

fn run_git(cwd: &Path, args: &[&str]) {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Fixture {
    _dir: tempfile::TempDir,
    root_dir: PathBuf,
    repo: PathBuf,
    sibling_repo: PathBuf,
    external_dir: PathBuf,
    linked_wt: PathBuf,
    forged_wt: PathBuf,
    #[cfg(unix)]
    ext_link: PathBuf,
    #[cfg(unix)]
    sym_dotgit: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_dir = dir.path().to_path_buf();
        let repo = root_dir.join("repo");
        let sibling_repo = root_dir.join("sibling-repo");
        let external_dir = root_dir.join("external-dir");
        let linked_wt = root_dir.join("linked-wt");
        let forged_wt = repo.join("forged-wt");

        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&sibling_repo).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();

        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "init"]);
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat/lane",
                linked_wt.to_str().unwrap(),
                "main",
            ],
        );

        std::fs::write(sibling_repo.join("secret.txt"), "secret-value\n").unwrap();
        run_git(&sibling_repo, &["init", "-b", "main"]);
        run_git(&sibling_repo, &["add", "."]);
        run_git(&sibling_repo, &["commit", "-m", "sibling"]);

        std::fs::create_dir_all(&forged_wt).unwrap();
        std::fs::write(
            forged_wt.join(".git"),
            format!("gitdir: {}\n", repo.join(".git").display()),
        )
        .unwrap();

        #[cfg(unix)]
        let (ext_link, sym_dotgit) = {
            let link = repo.join("ext-link");
            std::os::unix::fs::symlink(&sibling_repo, &link).unwrap();
            let sym = repo.join("sym-dotgit");
            std::fs::create_dir_all(&sym).unwrap();
            std::os::unix::fs::symlink(repo.join(".git"), sym.join(".git")).unwrap();
            (link, sym)
        };

        common::trust_repo(&repo);

        Self {
            _dir: dir,
            root_dir,
            repo,
            sibling_repo,
            external_dir,
            linked_wt,
            forged_wt,
            #[cfg(unix)]
            ext_link,
            #[cfg(unix)]
            sym_dotgit,
        }
    }

    fn forbidden_targets(&self) -> Vec<String> {
        let mut bad = vec![
            self.external_dir.to_string_lossy().into_owned(),
            self.sibling_repo.to_string_lossy().into_owned(),
            self.root_dir.to_string_lossy().into_owned(),
            "../sibling-repo".to_string(),
            self.forged_wt.to_string_lossy().into_owned(),
            "forged-wt".to_string(),
        ];
        #[cfg(unix)]
        {
            bad.push(self.ext_link.to_string_lossy().into_owned());
            bad.push("ext-link".to_string());
            bad.push(self.sym_dotgit.to_string_lossy().into_owned());
            bad.push("sym-dotgit".to_string());
        }
        bad
    }
}

#[test]
fn vendored_devmap_query_enforces_registered_worktree_confinement() {
    let fx = Fixture::new();

    assert_eq!(
        devmap_query::resolve_conflict_target(&fx.repo, fx.repo.to_str().unwrap()).unwrap(),
        devmap_query::ResolvedConflictTarget::Worktree(fx.repo.canonicalize().unwrap())
    );
    assert_eq!(
        devmap_query::resolve_conflict_target(&fx.repo, fx.linked_wt.to_str().unwrap()).unwrap(),
        devmap_query::ResolvedConflictTarget::Worktree(fx.linked_wt.canonicalize().unwrap())
    );
    assert_eq!(
        devmap_query::resolve_conflict_target(&fx.repo, "../linked-wt").unwrap(),
        devmap_query::ResolvedConflictTarget::Worktree(fx.linked_wt.canonicalize().unwrap())
    );
    assert_eq!(
        devmap_query::resolve_conflict_target(&fx.repo, "feat/lane").unwrap(),
        devmap_query::ResolvedConflictTarget::Revision
    );

    for bad in fx.forbidden_targets() {
        let err = devmap_query::resolve_conflict_target(&fx.repo, &bad)
            .expect_err(&format!("vendored devmap-query must reject {bad}"));
        let msg = err.to_string();
        assert!(
            !msg.contains("secret.txt"),
            "error must not leak external filenames: {msg}"
        );
    }
}

#[test]
fn land_queue_and_devmap_serve_enforce_registered_worktree_confinement() {
    let fx = Fixture::new();

    for bad in fx.forbidden_targets() {
        let err = plan_merge_queue_report(
            fx.repo.to_str().unwrap(),
            Some("main"),
            &[bad.clone(), "feat/lane".to_string()],
            Vec::new(),
            Some(1_000),
        )
        .expect_err(&format!("plan_merge_queue_report must reject {bad}"));
        let msg = err.message();
        assert!(
            msg.contains("registered worktrees") || msg.contains("Invalid ref name"),
            "unexpected plan_merge_queue_report error for {bad}: {msg}"
        );
        assert!(
            !msg.contains("secret.txt"),
            "error must not leak external filenames: {msg}"
        );

        let serve_req = MergeQueuePlanRequest {
            targets: vec![bad.clone(), "feat/lane".to_string()],
            base_ref: Some("main".to_string()),
            ..Default::default()
        };
        let serve_err = serve::merge_queue_plan(&fx.repo, &serve_req, Duration::from_millis(250))
            .expect_err(&format!(
                "devmap::serve::merge_queue_plan must reject {bad}"
            ));
        let serve_msg = serve_err.message();
        assert!(
            serve_msg.contains("registered worktrees") || serve_msg.contains("Invalid ref name"),
            "devmap::serve::merge_queue_plan must fail closed before socket I/O for {bad}: {serve_msg}"
        );
    }

    // Valid registered linked worktree + branch pass validation and degrade cleanly without a store.
    let report = plan_merge_queue_report(
        fx.repo.to_str().unwrap(),
        Some("main"),
        &[
            fx.linked_wt.to_string_lossy().into_owned(),
            "feat/lane".to_string(),
        ],
        Vec::new(),
        Some(1_000),
    )
    .expect("registered linked worktree and branch must be accepted");
    assert_eq!(report.status, "degraded");
}

#[test]
fn mcp_waylode_merge_queue_plan_enforces_registered_worktree_confinement() {
    let fx = Fixture::new();
    let mut era = Era::Legacy;

    for bad in fx.forbidden_targets() {
        let req: JsonRpcRequest = serde_json::from_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "waylode_merge_queue_plan",
                "arguments": {
                    "repo_path": fx.repo.to_string_lossy(),
                    "target_branch": "main",
                    "targets": [bad, "feat/lane"],
                    "budget_ms": 1000
                }
            }
        }))
        .expect("deserialize jsonrpc");

        let resp = mcp::process_request(req, &mut era).expect("response");
        let resp_json = serde_json::to_value(&resp).expect("serialize response");
        let is_error = resp_json.get("error").is_some()
            || resp_json
                .pointer("/result/isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        assert!(
            is_error,
            "MCP waylode_merge_queue_plan must reject {bad}: {resp_json}"
        );
        let rendered = resp_json.to_string();
        assert!(
            rendered.contains("registered worktrees") || rendered.contains("Invalid ref name"),
            "unexpected MCP error for {bad}: {rendered}"
        );
        assert!(
            !rendered.contains("secret.txt"),
            "MCP error must not leak external filenames: {rendered}"
        );
    }

    // Valid registered linked worktree + branch succeed.
    let ok_req: JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "waylode_merge_queue_plan",
            "arguments": {
                "repo_path": fx.repo.to_string_lossy(),
                "target_branch": "main",
                "targets": [fx.linked_wt.to_string_lossy(), "feat/lane"],
                "budget_ms": 1000
            }
        }
    }))
    .expect("deserialize jsonrpc");
    let resp = mcp::process_request(ok_req, &mut era).expect("response");
    let resp_json = serde_json::to_value(&resp).expect("serialize response");
    assert!(
        resp_json.get("error").is_none()
            && !resp_json
                .pointer("/result/isError")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        "MCP waylode_merge_queue_plan must accept registered linked worktree: {resp_json}"
    );
}
