// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
        let out = crate::test_support::pinned_git_command()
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

/// The marked tools, against a harness that allows everything: whatever stops a
/// hostile value here is Waylode's own check, not a verdict.
#[cfg(unix)]
mod marked {
    use super::*;
    use crate::harness::host_route::tests::sent::{recorder, requests, HOST_ACTION};
    use crate::harness::sidecar::{bind_no_binary, bind_test_binary, test_serial};
    use std::path::Path;

    fn git(dir: &Path, args: &[&str]) -> String {
        use crate::procguard::LockedSpawn;
        let out = crate::test_support::pinned_git_command()
            .arg("-C")
            .arg(dir)
            .args(args)
            .output_locked()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).expect("utf-8")
    }

    /// Values git would act on as an option, a pathspec with magic, a transport
    /// that runs a program, a refspec, or a second command.
    fn hostile(dir: &Path) -> Vec<String> {
        let mut values = hostile_values(dir);
        values.extend(
            [
                "--force",
                "-f",
                "--",
                "-D",
                "-B",
                "--stdin",
                "--detach",
                ":(glob)**",
                ":(top,icase).ENV",
                ":/",
                ":!src",
                "ext::sh -c touch% pwned",
                "+refs/heads/main:refs/heads/other",
                "main lane",
                "main\nlane",
                "$(touch pwned)",
                "`touch pwned`",
                "a;touch pwned",
                "HEAD^{tree}",
                "@{-1}",
                "../../outside",
                "refs/heads/../../config",
            ]
            .map(str::to_string),
        );
        values
    }

    /// One tool with one caller-supplied field set to `value`.
    fn calls(repo: &str, value: &str) -> Vec<(&'static str, &'static str, Value)> {
        let v = value;
        vec![
            ("waylode_worktree_create", "branch", json!({ "branch": v })),
            ("waylode_worktree_create", "base", json!({ "branch": "fresh", "base": v })),
            ("waylode_worktree_switch", "branch", json!({ "branch": v, "create_if_missing": true })),
            (
                "waylode_worktree_switch",
                "base",
                json!({ "branch": "fresh", "create_if_missing": true, "base": v }),
            ),
            ("waylode_worktree_prune", "branch", json!({ "branch": v })),
            ("waylode_worktree_merge", "source_branch", json!({ "source_branch": v })),
            (
                "waylode_worktree_merge",
                "target_branch",
                json!({ "source_branch": "lane", "target_branch": v, "remove_worktree": true }),
            ),
            (
                "waylode_worktree_merge_batch",
                "target_branch",
                json!({ "target_branch": v, "lanes": [{ "branch": "lane" }] }),
            ),
            ("waylode_worktree_merge_batch", "branch", json!({ "lanes": [{ "branch": v }] })),
            (
                "waylode_worktree_merge_batch",
                "source_oid",
                json!({ "lanes": [{ "branch": "lane", "source_oid": v }] }),
            ),
            (
                "waylode_worktree_merge_batch",
                "worktree_path",
                json!({ "lanes": [{ "branch": "lane", "worktree_path": v }], "remove_worktrees": true }),
            ),
            ("waylode_land_proposals", "drop", json!({ "action": "drop", "ref_name": v })),
            (
                "waylode_land_proposals",
                "land",
                json!({ "action": "land", "ref_name": v, "target_branch": "main" }),
            ),
            (
                "waylode_land_proposals",
                "land target",
                json!({ "action": "land", "source_oid": "0".repeat(40), "target_branch": v }),
            ),
            ("waylode_checkpoint_restore", "checkpoint_ref", json!({ "checkpoint_ref": v })),
            ("waylode_checkpoint_restore", "op_snapshot_ref", json!({ "op_snapshot_ref": v })),
            (
                "waylode_checkpoint_restore",
                "worktree_path",
                json!({ "checkpoint_ref": "1", "worktree_path": v }),
            ),
            (
                "waylode_agent_handoff",
                "handoff_id",
                json!({ "action": "offer", "handoff_id": v, "from_peer": "a", "to_peer": "b", "title": "t", "acceptance": ["x"] }),
            ),
            (
                "waylode_kickoff_agent",
                "branch",
                json!({ "from_agent": "a", "to_agent": "b", "task_id": "1", "branch": v }),
            ),
        ]
        .into_iter()
        .map(|(tool, field, mut args)| {
            args["repo_path"] = json!(repo);
            (tool, field, args)
        })
        .collect()
    }

    #[test]
    fn no_field_of_a_marked_tool_is_read_as_an_option_or_forces_anything() {
        let serial = test_serial();
        let (dir, repo) = trusted_git_repo();
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
        let root = dir.path();
        std::fs::write(root.join("kept.txt"), "saved\n").unwrap();
        git(root, &["add", "kept.txt"]);
        git(root, &["commit", "-q", "-m", "kept"]);
        git(root, &["branch", "lane"]);
        std::fs::write(root.join("kept.txt"), "unsaved\n").unwrap();
        // What a hostile value must leave alone. `fresh` is a branch the calls
        // that vary only its base may make once the base is a real commit.
        let state = || {
            let refs = git(
                root,
                &[
                    "for-each-ref",
                    "refs/heads",
                    "--format=%(refname) %(objectname)",
                ],
            );
            let heads: Vec<String> = refs
                .lines()
                .filter(|r| !r.contains("/fresh "))
                .map(str::to_string)
                .collect();
            (heads, git(root, &["config", "--local", "--list"]))
        };
        let before = state();

        for value in hostile(root) {
            for (tool, field, args) in calls(&repo, &value) {
                let answer = handle_tool_call(tool, &args);
                assert_inert(root, tool, &args, &answer);
                assert_eq!(
                    state(),
                    before,
                    "{tool} {field}={value:?} changed the repository"
                );
                assert_eq!(
                    std::fs::read_to_string(root.join("kept.txt")).unwrap(),
                    "unsaved\n",
                    "{tool} {field}={value:?} lost unsaved work"
                );
            }
        }

        // What was marked holds no hostile word, and forces only what says why.
        let hostile = hostile(root);
        let mut made: Vec<String> = Vec::new();
        for request in requests(harness.path()) {
            let Some(words) = request["host_argv"].as_array() else {
                continue;
            };
            let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
            for (at, word) in words.iter().enumerate() {
                let text = at > 0 && matches!(words[at - 1], "-m" | "--reason");
                assert!(
                    text || matches!(*word, "--force" | "--" | "--stdin" | "--detach")
                        || !hostile.iter().any(|value| value == word),
                    "a caller's {word:?} was marked in {words:?}"
                );
            }
            if words[1..3] == ["worktree", "add"] {
                made.extend(words[3..].iter().map(|word| (*word).to_string()));
            }
            // Only a folder an earlier command of this run made.
            assert!(
                !words.contains(&"--force")
                    || (words[1..4] == ["worktree", "remove", "--force"]
                        && words.len() == 5
                        && made.iter().any(|path| path == words[4])),
                "{words:?}"
            );
        }
    }

    /// Free text is the one value that is not checked: it is always the value of
    /// the option before it, so it lands as written.
    #[test]
    fn a_hostile_commit_message_is_only_a_message() {
        let serial = test_serial();
        let (dir, repo) = trusted_git_repo();
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
        let root = dir.path();
        git(root, &["switch", "-q", "-c", "lane"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(root, &["add", "a.txt"]);
        git(root, &["commit", "-q", "-m", "a"]);
        git(root, &["switch", "-q", "main"]);
        let message = "--amend --author=x $(touch pwned)";
        let args = json!({
            "repo_path": repo, "source_branch": "lane", "target_branch": "main",
            "squash": true, "commit_message": message,
        });
        let answer = handle_tool_call("waylode_worktree_merge", &args);
        assert!(answer.is_ok(), "{answer:?}");
        assert!(git(root, &["log", "-1", "--format=%B", "main"]).starts_with(message));
        assert!(!root.join("pwned").exists());
    }

    /// Asks to undo `op_ref`, plainly and forced, on a machine without a Manvi
    /// and with one that would allow everything. Waylode itself says no each
    /// time, before `state` changes and before anybody is asked.
    fn refuses_to_undo(repo: &str, op_ref: &str, state: &dyn Fn() -> String) {
        let serial = test_serial();
        let before = state();
        let harness = tempfile::tempdir().unwrap();
        for installed in [false, true] {
            let _binary = if installed {
                bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION))
            } else {
                bind_no_binary(&serial)
            };
            for force in [false, true] {
                let answer = handle_tool_call(
                    "waylode_checkpoint_restore",
                    &json!({ "repo_path": repo, "op_snapshot_ref": op_ref, "force": force }),
                );
                let said = answer
                    .expect_err("an agent undid a whole operation")
                    .to_string();
                assert!(said.contains("only a person may do it"), "{said}");
                assert!(said.contains("HEAD moves"), "{said}");
                assert!(!said.contains("git "), "{said}");
                assert_eq!(state(), before);
            }
        }
        assert_eq!(requests(harness.path()), Vec::<Value>::new());

        let _binary = bind_no_binary(&serial);
        let listed = handle_tool_call(
            "waylode_checkpoint_restore",
            &json!({ "repo_path": repo, "list_op_snapshots": true }),
        )
        .unwrap();
        assert!(listed.to_string().contains(op_ref), "{listed}");
    }

    /// Undoing a whole operation moves branches the caller never named.
    #[test]
    fn undoing_a_whole_operation_is_left_to_a_person() {
        let _serial = test_serial();
        let (dir, repo) = trusted_git_repo();
        let root = dir.path();
        std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\n").unwrap();
        let snapshot = crate::engine::GitWriter::record_op_snapshot(
            &repo,
            "git rebase",
            None,
            None,
            &crate::engine::git_writer::OpAsk::default(),
        )
        .unwrap();
        git(root, &["commit", "-q", "--allow-empty", "-m", "since"]);
        git(root, &["branch", "made-since"]);
        refuses_to_undo(&repo, &snapshot.op_ref, &|| {
            git(root, &["for-each-ref"]) + &git(root, &["rev-parse", "HEAD"])
        });
    }

    /// The snapshot a restack records is one of these: the branches it moved are
    /// not moved back for an agent, and a worktree that has one stays as it is.
    #[test]
    fn undoing_a_restack_is_left_to_a_person() {
        let _serial = test_serial();
        let (dir, repo) = trusted_git_repo();
        let root = dir.path();
        std::fs::write(root.join(".git/info/exclude"), ".devcouncil/\n").unwrap();
        let empty = |at: &Path, name: &str| {
            git(at, &["commit", "-q", "--allow-empty", "-m", name]);
        };
        // `two` on `one` on an earlier `main`, and `two` in a worktree.
        git(root, &["switch", "-q", "-c", "one"]);
        empty(root, "one");
        git(root, &["switch", "-q", "main"]);
        let lanes = tempfile::tempdir().unwrap();
        let lane = lanes.path().join("two");
        let at = lane.to_str().unwrap();
        git(root, &["worktree", "add", "-q", "-b", "two", at, "one"]);
        empty(&lane, "two");
        empty(root, "landed");
        let snapshot = crate::engine::GitWriter::record_op_snapshot(
            &repo,
            "waylode restack after landing into main",
            None,
            None,
            &crate::engine::git_writer::OpAsk::default(),
        )
        .unwrap();
        git(root, &["branch", "-f", "one", "main"]);
        git(&lane, &["reset", "-q", "--hard", "main"]);
        empty(&lane, "two again");
        refuses_to_undo(&repo, &snapshot.op_ref, &|| {
            git(root, &["for-each-ref"]) + &git(&lane, &["status", "-b", "--porcelain"])
        });
    }

    /// A branch `lane` with a commit of its own, and an `integ` beside `main`
    /// that may take a landing nobody verified.
    fn lane_to_land(root: &Path) {
        git(root, &["branch", "integ"]);
        git(root, &["switch", "-q", "-c", "lane"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(root, &["add", "a.txt"]);
        git(root, &["commit", "-q", "-m", "a"]);
        git(root, &["switch", "-q", "main"]);
    }

    fn land_unverified(repo: &str, target: &str) -> Value {
        handle_tool_call(
            "waylode_worktree_merge_batch",
            &json!({
                "repo_path": repo, "target_branch": target,
                "lanes": [{ "branch": "lane", "verify_in_scratch": false }],
                "remove_worktrees": true,
            }),
        )
        .unwrap()
    }

    /// A landed batch deletes its branches with `branch -D`, which Manvi gets as
    /// anyone's words; the backup before it is Waylode's own command.
    #[test]
    fn deleting_a_landed_branch_reaches_manvi_as_plain_words() {
        let serial = test_serial();
        let (dir, repo) = trusted_git_repo();
        lane_to_land(dir.path());
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
        let answer = land_unverified(&repo, "integ");
        let sent = requests(harness.path());
        let of = |start: &str| {
            sent.iter()
                .find(|r| r["command"].as_str().is_some_and(|c| c.starts_with(start)))
                .unwrap_or_else(|| panic!("{start}: {answer} {sent:?}"))
        };
        assert!(of("git branch -D lane").get("host_argv").is_none());
        assert!(of("git update-ref refs/gitpulse/backups/lane-")
            .get("host_argv")
            .is_some());
    }

    /// Being Waylode's own command lifts no rule of Waylode's: a harness that
    /// allows everything still leaves `main` to verified landings.
    #[test]
    fn a_marked_landing_on_main_still_has_to_be_verified() {
        let serial = test_serial();
        let (dir, repo) = trusted_git_repo();
        let root = dir.path();
        lane_to_land(root);
        let before = git(root, &["for-each-ref", "--format=%(refname) %(objectname)"]);
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
        let answer = land_unverified(&repo, "main");
        assert_eq!(answer["ok"], json!(false), "{answer}");
        assert!(
            answer.to_string().contains("verify_in_scratch is required"),
            "{answer}"
        );
        assert_eq!(
            git(root, &["for-each-ref", "--format=%(refname) %(objectname)"]),
            before
        );
        assert!(!root.join("a.txt").exists());
    }

    /// Every tool with a `force` of its own: the request carries no words, and
    /// a refusal says who may force it.
    #[test]
    fn a_forced_request_is_judged_unmarked() {
        let serial = test_serial();
        let (dir, repo) = trusted_git_repo();
        let harness = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(
            &serial,
            recorder(
                harness.path(),
                r#"{"action":"deny","rule":"command.git_read_argument","severity":"hard","reason":"no","target":"","task_id":"","demoted":""}"#,
            ),
        );
        let root = dir.path();
        let lane = root.canonicalize().unwrap().parent().unwrap().join(format!(
            "{}-lane",
            root.file_name().unwrap().to_string_lossy()
        ));
        git(
            root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                lane.to_str().unwrap(),
            ],
        );
        std::fs::write(lane.join("unsaved"), "x").unwrap();
        let ask = || {
            let answer = handle_tool_call(
                "waylode_worktree_prune",
                &json!({ "repo_path": repo, "branch": "lane", "force": true }),
            );
            format!("{answer:?}")
        };
        let mut said = ask();
        // A process nobody can place yet, such as one that is just starting, keeps the
        // worktree before the gate is asked.
        for _ in 0..20 {
            if !said.contains("could not rule out a live agent session") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
            said = ask();
        }
        assert!(said.contains("Waylode app"), "{said}");
        assert!(lane.join("unsaved").exists());
        assert!(git(root, &["branch", "--list", "lane"]).contains("lane"));
        let sent = requests(harness.path());
        assert!(!sent.is_empty(), "the gate was not asked: {said}");
        assert!(
            sent.iter().all(|r| r.get("host_argv").is_none()),
            "{sent:?}"
        );
        std::fs::remove_dir_all(&lane).unwrap();
    }
}
