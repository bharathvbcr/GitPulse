// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[cfg(unix)]
const OID: &str = "0123456789abcdef0123456789abcdef01234567";

fn update_ref() -> HostCommand {
    HostCommand::git(["update-ref"]).reference("refs/heads/main")
}

fn every_tool() -> Vec<McpTool> {
    TOOLS.iter().map(|(tool, ..)| *tool).collect()
}

fn command_line() -> HostRoute {
    HostRoute::CommandLine(CommandLineRoute::new(
        crate::engine::worktree_tool::command_line_create_for_tests(),
    ))
}

/// An agent can run the command line, so it gets what the MCP tool that makes a
/// worktree gets, and no other tool's commands.
#[test]
fn the_command_line_marks_what_the_tool_that_makes_a_worktree_marks() {
    let tool = HostRoute::tool(McpTool::WorktreeCreate, false);
    let mut marked = 0;
    for entry in TOOLS.iter().flat_map(|(.., commands)| commands.iter()) {
        let words: Vec<&'static str> = std::iter::once("git")
            .chain(entry.split(' ').filter(|word| *word != "*"))
            .collect();
        let command = HostCommand::literals(&words);
        let on_the_tool = tool.mark(&command.line()).is_some();
        let here = command_line().mark(&command.line());
        assert_eq!(here.is_some(), on_the_tool, "{entry}");
        if let Some(mark) = here {
            assert_eq!(mark.route(), "waylode-worktree");
            marked += 1;
        }
    }
    assert!(marked > 0);
}

/// The owner's list, and nothing else. A tool added here is a decision, not a
/// refactor.
#[test]
fn the_marked_tools_are_the_nine_the_owner_named() {
    let names: Vec<&str> = TOOLS.iter().map(|(_, name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "waylode_worktree_create",
            "waylode_worktree_switch",
            "waylode_kickoff_agent",
            "waylode_worktree_prune",
            "waylode_worktree_merge",
            "waylode_worktree_merge_batch",
            "waylode_land_proposals",
            "waylode_checkpoint_restore",
            "waylode_agent_handoff",
        ]
    );
    let served: Vec<String> = crate::mcp::tools()
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    for name in names {
        assert!(
            served.iter().any(|tool| tool == name),
            "{name} is not served"
        );
    }
}

/// There is no value of the route's type for a request that asked to force, so
/// no code can mark a command for one.
#[test]
fn a_tool_that_was_asked_to_force_has_no_route() {
    for tool in every_tool() {
        assert_eq!(ToolRoute::unless_forced(tool, true), None);
        let forced = HostRoute::tool(tool, true);
        assert_eq!(forced, HostRoute::PersonsOwn(FORCE_IN_APP));
        for command in [
            update_ref(),
            HostCommand::git(["worktree", "remove"]).path("/w/a"),
            HostCommand::git(["read-tree", "--reset", "-u"]).revision("HEAD"),
        ] {
            assert!(forced.mark(&command.line()).is_none(), "{tool:?}");
        }
    }
}

/// A command that forces is one an agent's route cannot be handed, whatever the
/// route: `mark` takes an [`AgentSafe`], and there is none for it.
#[test]
fn a_forcing_command_is_never_agent_safe() {
    let hook = HookRoute::new(crate::hooks::worktree::hook_create_for_tests());
    let command_line = command_line();
    for command in [
        HostCommand::git(["worktree", "remove", "--force"]).path("/w/a"),
        HostCommand::git(["worktree", "remove"])
            .word("--force")
            .path("/w/a"),
        HostCommand::git(["branch", "-D"]).reference("a"),
        HostCommand::git(["clean", "-fdx"]),
        HostCommand::git(["reset", "--hard"]),
        HostCommand::git(["push", "--force-with-lease"]),
        HostCommand::git(["push", "origin", "--delete"]).reference("a"),
        HostCommand::git(["checkout", "-B"]).reference("a"),
    ] {
        assert!(AgentSafe::of(&command).is_none(), "{:?}", command.words());
        for tool in every_tool() {
            assert!(HostRoute::tool(tool, false).mark(&command.line()).is_none());
        }
        assert!(HostRoute::Hook(hook).mark(&command.line()).is_none());
        assert!(command_line.mark(&command.line()).is_none());
    }
}

/// A value that failed its check is judged as it always was, and never marked:
/// not for a tool, not for the hook, not for the app.
#[test]
fn a_command_with_a_value_that_failed_its_check_is_never_marked() {
    let hook = HookRoute::new(crate::hooks::worktree::hook_create_for_tests());
    let command_line = command_line();
    for command in [
        HostCommand::git(["update-ref"]).reference("--stdin"),
        HostCommand::git(["update-ref"]).reference("refs/heads/a b"),
        HostCommand::git(["update-ref"])
            .reference("refs/heads/a")
            .oid("HEAD"),
        HostCommand::git(["worktree", "add", "--detach"]).path("--force"),
        HostCommand::git(["worktree", "add", "-b"])
            .reference("-B")
            .path("/w/a"),
        HostCommand::git(["worktree", "remove"]).path(""),
        HostCommand::git(["read-tree", "--reset", "-u"]).revision("--index-output=/x"),
    ] {
        assert!(!command.vouched(), "{:?}", command.words());
        for tool in every_tool() {
            assert!(HostRoute::tool(tool, false).mark(&command.line()).is_none());
        }
        assert!(HostRoute::Hook(hook).mark(&command.line()).is_none());
        assert!(command_line.mark(&command.line()).is_none());
        assert!(app_route_for_tests().mark(&command.line()).is_none());
    }
}

/// Words that did not come from a [`HostCommand`] have nothing to mark.
#[test]
fn a_callers_own_words_are_never_marked() {
    let words = ["git", "update-ref", "refs/heads/main"];
    let line = GateArgv::plain_line(&words);
    for tool in every_tool() {
        assert!(HostRoute::tool(tool, false).mark(&line).is_none());
    }
    assert!(app_route_for_tests().mark(&line).is_none());
}

#[test]
fn a_tool_marks_only_the_commands_on_its_line() {
    let create = HostRoute::tool(McpTool::WorktreeCreate, false);
    let prune = HostRoute::tool(McpTool::WorktreePrune, false);
    let restore = HostRoute::tool(McpTool::CheckpointRestore, false);
    let add = HostCommand::git(["worktree", "add", "-b"])
        .reference("a")
        .path("/w/a");
    let remove = HostCommand::git(["worktree", "remove"]).path("/w/a");
    assert!(create.mark(&add.line()).is_some());
    // A creation that fails takes its own worktree back.
    assert!(create.mark(&remove.line()).is_some());
    assert!(prune.mark(&remove.line()).is_some());
    assert!(prune.mark(&add.line()).is_none());
    assert!(restore.mark(&update_ref().line()).is_none());
    assert!(restore
        .mark(&HostCommand::git(["update-ref", "--stdin"]).line())
        .is_none());
    for route in [create, prune, restore, HostRoute::Unmarked] {
        for app_only in [
            HostCommand::git(["mergetool", "--no-prompt", "--"]).path("a"),
            HostCommand::git(["lfs", "pull"]),
            HostCommand::git(["submodule", "update", "--init"]),
            HostCommand::git(["config", "--local", "pull.rebase"]).setting("interactive"),
        ] {
            assert!(
                route.mark(&app_only.line()).is_none(),
                "{:?}",
                app_only.words()
            );
        }
    }
}

/// Buttons only: no tool's line, and not the hook's, reaches these.
#[test]
fn no_agent_route_reaches_the_app_only_commands() {
    let hook = HookRoute::new(crate::hooks::worktree::hook_create_for_tests());
    let command_line = command_line();
    let openings: [&[&'static str]; 9] = [
        &["mergetool", "--no-prompt", "--"],
        &["lfs", "pull"],
        &["submodule", "update", "--init"],
        &["submodule", "sync"],
        &["submodule", "deinit", "--"],
        &["config", "--local", "pull.rebase", "interactive"],
        &["push"],
        &["branch"],
        &["maintenance", "start"],
    ];
    for opening in openings {
        for (_, name, commands) in TOOLS {
            assert!(
                !commands.iter().any(|entry| opens_with(opening, entry)),
                "{name} reaches {opening:?}"
            );
        }
        let command = HostCommand::literals(opening);
        assert!(HostRoute::Hook(hook).mark(&command.line()).is_none());
        assert!(command_line.mark(&command.line()).is_none());
    }
}

/// The three settings Waylode offers to change are its own lines, for a click
/// and for nobody else; any other `git config` line stays a caller's words.
#[test]
fn only_a_click_marks_the_offered_settings_and_no_other_line() {
    use crate::storage::repo_tuning::{change_argv, command_for, TuningChange};
    let hook = HookRoute::new(crate::hooks::worktree::hook_create_for_tests());
    let command_line = command_line();
    for change in TuningChange::ALL {
        let argv = change_argv(change);
        let command = command_for(&argv).expect("an offered change is Waylode's own line");
        assert_eq!(command.to_vec(), argv);
        assert_eq!(
            app_route_for_tests().mark(&command.line()).is_some(),
            cfg!(feature = "gui"),
            "{argv:?}"
        );
        for tool in every_tool() {
            assert!(HostRoute::tool(tool, false).mark(&command.line()).is_none());
        }
        assert!(HostRoute::Hook(hook).mark(&command.line()).is_none());
        assert!(command_line.mark(&command.line()).is_none());
        let mut longer = argv.clone();
        longer.push("--global".to_string());
        assert!(command_for(&longer).is_none(), "{longer:?}");
    }
    for other in [
        ["git", "config", "--local", "core.hooksPath", "x"],
        ["git", "config", "--local", "core.fsmonitor", "./run"],
        ["git", "config", "--global", "core.untrackedCache", "true"],
    ] {
        assert!(command_for(&other.map(String::from)).is_none(), "{other:?}");
    }
}

#[test]
fn an_entry_names_every_literal_word_unless_it_is_open() {
    assert!(opens_with(&["update-ref"], "update-ref"));
    assert!(!opens_with(&["update-ref", "-d"], "update-ref"));
    assert!(!opens_with(&["update-ref"], "update-ref -d"));
    assert!(opens_with(
        &["worktree", "add", "--detach"],
        "worktree add *"
    ));
    assert!(opens_with(&["worktree", "add"], "worktree add *"));
    assert!(!opens_with(&["worktree"], "worktree add *"));
    assert!(!opens_with(&["worktree", "remove"], "worktree add *"));
}

#[cfg(unix)]
pub(crate) mod sent {
    //! What reaches the harness, and what is written down about it.

    use super::*;
    use crate::harness::sidecar::{bind_test_binary, test_serial};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// A `manvi serve` that keeps every request and gives one answer.
    pub(crate) fn recorder(dir: &Path, verdict: &str) -> String {
        recorder_unless(dir, verdict, "", verdict)
    }

    /// [`recorder`] with another answer for a request that contains `needle`.
    pub(crate) fn recorder_unless(
        dir: &Path,
        verdict: &str,
        needle: &str,
        instead: &str,
    ) -> String {
        let bin = dir.join("manvi");
        let script = format!(
            r#"#!/bin/sh
reply() {{
  id=$(printf '%s' "$1" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  printf '{{"id":"%s","ok":true,"result":%s}}\n' "$id" "$2"
}}
IFS= read -r line || exit 1
reply "$line" '{{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{}'
  case "$line" in
    *'{needle}'*) reply "$line" '{instead}' ;;
    *) reply "$line" '{verdict}' ;;
  esac
done
"#,
            dir.join("requests").display()
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin.to_string_lossy().into_owned()
    }

    pub(crate) fn requests(dir: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(dir.join("requests"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["params"].clone())
            .collect()
    }

    pub(crate) const HOST_ACTION: &str = r#"{"action":"allow","rule":"command.not_allowed","severity":"soft","reason":"ok","target":"","task_id":"","demoted":"host action: ref update"}"#;
    /// What Manvi says of a command only Waylode may run, asked without the mark.
    pub(crate) const NOT_AN_AGENTS: &str = r#"{"action":"deny","rule":"command.git_read_argument","severity":"hard","reason":"no","target":"","task_id":"","demoted":""}"#;
    const OFF_THE_LIST: &str = r#"{"action":"deny","rule":"command.not_allowed","severity":"soft","reason":"not on the list","target":"","task_id":"","demoted":""}"#;

    #[test]
    fn only_a_marked_command_carries_its_words() {
        let serial = test_serial();
        let dir = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(dir.path(), HOST_ACTION));
        crate::test_support::git_in(dir.path(), &["init", "-q"]);
        let repo = dir.path().canonicalize().unwrap();
        let repo = repo.to_str().unwrap();
        let command = update_ref().oid(OID);
        let marked = HostRoute::tool(McpTool::LandProposals, false);
        let before = crate::ledger::latest_cursor(repo).unwrap();

        assert!(marked
            .guard(repo, &command.line())
            .unwrap()
            .is_host_action());
        HostRoute::Unmarked.guard(repo, &command.line()).unwrap();
        HostRoute::tool(McpTool::LandProposals, true)
            .guard(repo, &command.line())
            .unwrap();
        crate::harness::guard_argv(repo, &command.line()).unwrap();
        crate::harness::guard_command(repo, &command.words()).unwrap();
        // The lane that judges an agent's own command line, and the check it
        // runs, have no way to send the words.
        crate::harness::policy::check_command(repo, "git update-ref refs/heads/main", None);

        let sent = requests(dir.path());
        assert_eq!(sent.len(), 6, "{sent:?}");
        assert_eq!(
            sent[0]["host_argv"],
            serde_json::json!(["git", "update-ref", "refs/heads/main", OID])
        );
        assert_eq!(
            sent[0]["command"], sent[1]["command"],
            "the same line either way"
        );
        for request in &sent[1..] {
            assert!(request.get("host_argv").is_none(), "{request}");
        }

        let rows = crate::ledger::tail(repo, before, 10).unwrap();
        let detail: Vec<&str> = rows
            .iter()
            .filter_map(|r| r.detail_json.as_deref())
            .collect();
        let marked: serde_json::Value = serde_json::from_str(detail[0]).unwrap();
        assert_eq!(
            marked,
            serde_json::json!({
                "phase": "gate", "marked_by": "waylode_land_proposals", "host_action": true,
            })
        );
        assert!(
            rows[0]
                .verdict_json
                .as_deref()
                .unwrap()
                .contains("host action: ref update"),
            "{:?}",
            rows[0].verdict_json
        );
        for row in &detail[1..] {
            assert_eq!(*row, r#"{"phase":"gate"}"#);
        }
    }

    /// A Manvi that does not know `host_argv` would judge a marked command as an
    /// ordinary one and say nothing. The contract digest catches it first: no
    /// command is judged, and the message says what to update.
    #[test]
    fn a_manvi_with_another_contract_is_refused_before_it_judges_anything() {
        /// What Manvi advertised before `host_argv` was in the contract.
        const BEFORE_THE_MARK: &str = "e20706846c24";
        let serial = test_serial();
        let dir = tempfile::tempdir().unwrap();
        let bin = recorder(dir.path(), HOST_ACTION);
        let script = std::fs::read_to_string(&bin).unwrap().replace(
            r#""posture":"host"}"#,
            &format!(r#""posture":"host","contract_digest":"{BEFORE_THE_MARK}"}}"#),
        );
        assert!(script.contains(BEFORE_THE_MARK));
        std::fs::write(&bin, script).unwrap();
        let _binary = bind_test_binary(&serial, bin);
        crate::test_support::git_in(dir.path(), &["init", "-q"]);
        let repo = dir.path().canonicalize().unwrap();
        let repo = repo.to_str().unwrap();

        for route in [
            HostRoute::Unmarked,
            HostRoute::tool(McpTool::LandProposals, false),
        ] {
            let refused = route
                .guard(repo, &update_ref().oid(OID).line())
                .unwrap_err();
            assert!(refused.contains("contract digest mismatch"), "{refused}");
            assert!(refused.contains(BEFORE_THE_MARK), "{refused}");
            assert!(refused.contains("upgrade manvi"), "{refused}");
        }
        assert!(requests(dir.path()).is_empty());
    }

    #[test]
    fn a_refusal_says_who_can_change_it() {
        let serial = test_serial();
        let dir = tempfile::tempdir().unwrap();
        let _binary = bind_test_binary(&serial, recorder(dir.path(), OFF_THE_LIST));
        crate::test_support::git_in(dir.path(), &["init", "-q"]);
        let repo = dir.path().canonicalize().unwrap();
        let repo = repo.to_str().unwrap();
        let remove = HostCommand::git(["worktree", "remove"]).path("/w/a");

        let organization = HostRoute::tool(McpTool::WorktreePrune, false)
            .guard(repo, &remove.line())
            .unwrap_err();
        assert!(organization.contains("not on the list"), "{organization}");
        assert!(
            organization.contains("Waylode runs this command itself"),
            "{organization}"
        );
        assert!(
            organization.contains("your organization's"),
            "{organization}"
        );

        let forced = HostRoute::tool(McpTool::WorktreePrune, true)
            .guard(repo, &remove.line())
            .unwrap_err();
        assert!(forced.contains(FORCE_IN_APP), "{forced}");
        assert!(
            !forced.contains("Waylode runs this command itself"),
            "{forced}"
        );

        let plain = HostRoute::Unmarked.guard(repo, &remove.line()).unwrap_err();
        assert!(!plain.contains(FORCE_IN_APP), "{plain}");
        assert!(
            !plain.contains("Waylode runs this command itself"),
            "{plain}"
        );
    }
}

/// A push that rewrites history is Waylode's own only when it names one plain
/// branch, and never one that is protected, under any spelling git reads as it.
#[test]
fn only_a_named_unprotected_branch_may_be_force_pushed() {
    let dir = tempfile::tempdir().unwrap();
    crate::test_support::git_in(dir.path(), &["init", "-q"]);
    crate::test_support::trust_repo(dir.path());
    std::fs::create_dir(dir.path().join(".waylode")).unwrap();
    std::fs::write(
        dir.path().join(".waylode/ci.toml"),
        "[land_queue]\nprotected_branches = [\"release/*\"]\n",
    )
    .unwrap();
    let push = |rest: &[&str]| {
        let mut args = vec!["push", "--force-with-lease", "--force-if-includes"];
        args.extend(rest);
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        crate::engine::git_writer::force_push_command(dir.path(), &args)
    };
    for allowed in [&["origin", "feature"][..], &["-u", "origin", "fix/main"]] {
        let command = push(allowed).expect("a plain branch");
        assert!(command.vouched());
        assert!(
            app_route_for_tests().mark(&command.line()).is_some() || cfg!(not(feature = "gui"))
        );
    }
    for refused in [
        &[][..],
        &["origin"],
        &["origin", "main"],
        &["origin", "master"],
        &["origin", "HEAD"],
        &["origin", "heads/main"],
        &["origin", "refs/heads/main"],
        &["origin", "tags/v1"],
        &["origin", "release/2"],
        &["origin", "a", "b"],
        &["origin", "+a"],
        &["origin", "+main"],
    ] {
        assert!(push(refused).is_none(), "{refused:?}");
    }
    for unvouched in [
        &["origin", "a:main"][..],
        &["--mirror", "a"],
        &["ext::sh -c x", "a"],
    ] {
        assert!(
            push(unvouched).is_none_or(|command| !command.vouched()),
            "{unvouched:?}"
        );
    }

    // Names `feature`, and git would rewrite another branch.
    let git = |args: &[&str]| {
        use crate::procguard::LockedSpawn;
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .output_locked()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    git(&["config", "push.default", "upstream"]);
    git(&["config", "branch.feature.merge", "refs/heads/main"]);
    assert!(push(&["origin", "feature"]).is_none());
    git(&["config", "branch.feature.merge", "refs/heads/feature"]);
    assert!(push(&["origin", "feature"]).is_some());
    git(&[
        "config",
        "remote.origin.push",
        "refs/heads/*:refs/heads/main",
    ]);
    assert!(push(&["origin", "feature"]).is_none());
    git(&["config", "--unset", "remote.origin.push"]);

    // A configuration nobody can read protects every branch.
    std::fs::write(dir.path().join(".waylode/ci.toml"), "[land_queue\n").unwrap();
    assert!(push(&["origin", "feature"]).is_none());
}

/// Manvi splits `command` back into words and compares them with `host_argv`,
/// so a word that is rendered another way loses its mark. DevCouncil's
/// `TestWaylodesRenderingOfAwkwardWordsReadsBackAsTheSameWords` reads these same
/// lines from the other side: change both together.
#[test]
fn an_awkward_word_is_rendered_as_manvi_reads_it_back() {
    for (word, rendered) in [
        ("it's", r"'it'\''s'"),
        ("say \"hi\"", "'say \"hi\"'"),
        ("$(id) `id` $HOME", "'$(id) `id` $HOME'"),
        ("two\nlines", "'two\nlines'"),
        ("a\\b", "'a\\b'"),
        ("~/x", "~/x"),
        ("#1; rm -rf /", "'#1; rm -rf /'"),
        ("{a,b}", "'{a,b}'"),
        ("caf\u{e9}", "'caf\u{e9}'"),
        ("", "''"),
    ] {
        assert_eq!(
            crate::harness::policy::render_command(&["git", "stash", "push", "-m", word]),
            format!("git stash push -m {rendered}")
        );
    }
}
