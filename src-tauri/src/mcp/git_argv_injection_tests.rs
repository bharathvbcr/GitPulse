//! A caller-supplied string that reaches a git argument list must not be read by git as an
//! option. Each read tool that takes a revision, branch or id is handed values git would act
//! on (`--output=<file>` writes a file, `--ext-diff` runs a program) and the repository is
//! checked afterwards: no file was written and nothing answered as if the value were a name.

use super::handle_tool_call;
use serde_json::{json, Value};

fn trusted_git_repo() -> (tempfile::TempDir, String) {
    use crate::procguard::LockedSpawn;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .output_locked()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    run(&["init", "-q", "-b", "main", &path]);
    run(&["-C", &path, "config", "user.name", "T"]);
    run(&["-C", &path, "config", "user.email", "t@e.com"]);
    run(&[
        "-C",
        &path,
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "initial commit",
    ]);
    crate::test_support::trust_repo(dir.path());
    (dir, path)
}

fn hostile_values(dir: &std::path::Path) -> Vec<String> {
    vec![
        format!("--output={}", dir.join("pwned-output").display()),
        format!("--file={}", dir.join("pwned-file").display()),
        "-c core.pager=sh".to_string(),
        "--upload-pack=touch pwned".to_string(),
        "--ext-diff".to_string(),
    ]
}

fn assert_inert(dir: &std::path::Path, tool: &str, args: &Value, answer: &Result<Value, String>) {
    for name in ["pwned-output", "pwned-file", "pwned"] {
        assert!(!dir.join(name).exists(), "{tool} {args}: wrote {name}");
    }
    // A hostile value is never a name git resolved: the tool refuses it or reports that it
    // examined nothing, and a positive answer about it would be a lookup git performed.
    if let Ok(value) = answer {
        let text = value.to_string();
        assert!(
            !text.contains("\"landed\":true") && !text.contains("\"verified\":true"),
            "{tool} {args}: answered as if the value named a commit: {text}"
        );
    }
}

#[test]
fn read_tools_never_hand_a_caller_string_to_git_as_an_option() {
    let (dir, repo) = trusted_git_repo();
    let values = hostile_values(dir.path());
    let mut calls: Vec<(&str, Value)> = Vec::new();
    for v in &values {
        calls.push((
            "waylode_provenance",
            json!({ "repo_path": repo, "commit_sha": v }),
        ));
        calls.push((
            "waylode_provenance",
            json!({ "repo_path": repo, "commit_sha": "HEAD", "base_branch": v }),
        ));
        calls.push(("waylode_landed", json!({ "repo_path": repo, "commit": v })));
        calls.push((
            "waylode_landed",
            json!({ "repo_path": repo, "commit": "HEAD", "base": v }),
        ));
        calls.push((
            "waylode_codeintel_blast",
            json!({ "repo_path": repo, "since": v }),
        ));
        calls.push((
            "waylode_codeintel_blast",
            json!({ "repo_path": repo, "at": v }),
        ));
        calls.push((
            "waylode_codeintel_suspects",
            json!({ "repo_path": repo, "symptom": "main", "since": v }),
        ));
        calls.push((
            "waylode_stack_info",
            json!({ "repo_path": repo, "branch": v }),
        ));
        calls.push((
            "waylode_list_refs",
            json!({ "repo_path": repo, "remote": v }),
        ));
        calls.push((
            "waylode_list_refs",
            json!({ "repo_path": repo, "prefix": v }),
        ));
        calls.push((
            "waylode_turn_checkpoints",
            json!({ "repo_path": repo, "id": v }),
        ));
        calls.push((
            "waylode_turn_checkpoints",
            json!({ "repo_path": repo, "id": "1", "against": v }),
        ));
        for field in [
            "action",
            "object",
            "worktree_path",
            "task_id",
            "session_id",
            "after_ref",
        ] {
            calls.push((
                "waylode_ledger_events",
                json!({ "repo_path": repo, field: v }),
            ));
        }
        calls.push((
            "waylode_ledger_events",
            json!({ "repo_path": repo, "since_ts": v }),
        ));
        calls.push((
            "waylode_collision_risk",
            json!({ "repo_path": repo, "path": v }),
        ));
        calls.push((
            "waylode_change_context",
            json!({ "repo_path": repo, "worktree_path": v }),
        ));
        calls.push((
            "waylode_active_changes",
            json!({ "repo_path": repo, "worktree_path": v }),
        ));
    }
    for (tool, args) in calls {
        let answer = handle_tool_call(tool, &args);
        assert_inert(dir.path(), tool, &args, &answer);
    }
}
