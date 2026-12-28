// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

#![cfg(unix)]

use super::*;
use crate::harness::host_route::tests::sent::{
    recorder, recorder_unless, requests, HOST_ACTION, NOT_AN_AGENTS,
};
use crate::harness::sidecar::{bind_test_binary, test_serial};
use crate::test_support::env::{bind_env, env_serial};
use crate::test_support::{git_in, trust_repo};

/// A trusted one-commit repository in a folder of its own.
fn repository() -> (tempfile::TempDir, String) {
    let folder = tempfile::tempdir().unwrap();
    let repo = folder.path().canonicalize().unwrap().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/a.txt"), "a\n").unwrap();
    git_in(&repo, &["init", "-q", "-b", "main"]);
    git_in(&repo, &["config", "user.name", "T"]);
    git_in(&repo, &["config", "user.email", "t@example.com"]);
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "-q", "-m", "one"]);
    trust_repo(&repo);
    (folder, repo.to_str().unwrap().to_string())
}

fn asked(repo: &str) -> NewWorktree<'_> {
    NewWorktree {
        repo,
        branch: "feat/new",
        base: None,
        target: None,
        contents: Contents::Nothing,
        caller: HookCaller::Agent,
    }
}

/// Every line judged so far, and whether it carried the mark.
fn judged(dir: &Path) -> Vec<(String, bool)> {
    requests(dir)
        .iter()
        .map(|r| {
            (
                r["command"].as_str().unwrap().to_string(),
                r.get("host_argv").is_some(),
            )
        })
        .collect()
}

fn made_nothing(repo: &str) -> bool {
    let beside = Path::new(repo).parent().unwrap();
    std::fs::read_dir(beside).unwrap().count() == 1
        && !Path::new(repo).join(".git/refs/heads/feat/new").exists()
}

/// The gate allows what is marked and refuses every other worktree command, as
/// Manvi does.
#[test]
fn a_worktree_in_waylodes_own_place_is_marked_and_recorded_by_name() {
    let serial = test_serial();
    let harness = tempfile::tempdir().unwrap();
    let gate = recorder_unless(harness.path(), NOT_AN_AGENTS, "host_argv", HOST_ACTION);
    let _binary = bind_test_binary(&serial, gate);
    for base in [None, Some("main"), Some("refs/heads/main")] {
        let (_folder, repo) = repository();
        let before = crate::ledger::latest_cursor(&repo).unwrap();
        let made = create_worktree(&NewWorktree {
            base,
            ..asked(&repo)
        })
        .unwrap();
        assert!(Path::new(&made.path).join("src/a.txt").is_file());
        assert_eq!(
            Path::new(&made.path).canonicalize().unwrap(),
            Path::new(&repo).with_file_name("repo.feat-new")
        );
        let rows = crate::ledger::tail(&repo, before, 10).unwrap();
        assert!(
            rows.iter().any(|row| row
                .detail_json
                .as_deref()
                .is_some_and(|d| d.contains(r#""marked_by":"waylode-worktree""#))),
            "{rows:?}"
        );
    }
    let judged = judged(harness.path());
    assert_eq!(judged.len(), 3, "{judged:?}");
    assert!(judged.iter().all(|(_, marked)| *marked), "{judged:?}");
}

#[test]
fn a_chosen_place_and_a_loose_base_are_judged_unmarked() {
    let serial = test_serial();
    let (folder, repo) = repository();
    let elsewhere = folder.path().canonicalize().unwrap().join("elsewhere");
    let elsewhere = elsewhere.to_str().unwrap();
    let cases = [
        (Some(elsewhere), None, CHOSEN_PLACE),
        (Some(elsewhere), Some("main"), CHOSEN_PLACE),
        (None, Some("main~0"), LOOSE_BASE),
        (None, Some("HEAD^{commit}"), LOOSE_BASE),
    ];
    for (target, base, why) in cases {
        let harness = tempfile::tempdir().unwrap();
        let gate = recorder_unless(harness.path(), NOT_AN_AGENTS, "host_argv", HOST_ACTION);
        let _binary = bind_test_binary(&serial, gate);
        let refused = create_worktree(&NewWorktree {
            base,
            target,
            ..asked(&repo)
        })
        .unwrap_err();
        assert!(
            refused.message().contains("command.git_read_argument"),
            "{}",
            refused.message()
        );
        assert!(refused.message().contains(why), "{}", refused.message());
        assert!(made_nothing(&repo), "{target:?} {base:?}");
        let judged = judged(harness.path());
        assert_eq!(judged.len(), 1, "{judged:?}");
        assert!(!judged[0].1, "{judged:?}");
    }
    // A gate that allows the unmarked line gets the worktree made there.
    let harness = tempfile::tempdir().unwrap();
    let gate = recorder_unless(harness.path(), HOST_ACTION, "host_argv", NOT_AN_AGENTS);
    let _binary = bind_test_binary(&serial, gate);
    create_worktree(&NewWorktree {
        target: Some(elsewhere),
        base: Some("main~0"),
        ..asked(&repo)
    })
    .unwrap();
    assert!(Path::new(elsewhere).join("src/a.txt").is_file());
}

/// Off, or not known to be on: no mark either way.
#[test]
fn nothing_is_marked_while_the_worktree_tools_are_off_or_their_switch_unreadable() {
    let serial = test_serial();
    let env = env_serial();
    let (_folder, repo) = repository();
    let config = tempfile::tempdir().unwrap();
    let file = config.path().join("tools.json");
    let folder = config.path().join("a-folder");
    std::fs::create_dir(&folder).unwrap();
    let cases = [
        (
            &file,
            r#"{"version":1,"mcp":{"worktrees":false}}"#,
            Some(TOOLS_OFF),
        ),
        (&file, "{", Some(TOOLS_UNREADABLE)),
        (&file, r#"{"version":999}"#, Some(TOOLS_UNREADABLE)),
        (&folder, "", Some(TOOLS_UNREADABLE)),
        (&file, r#"{"version":1,"mcp":{"worktrees":true}}"#, None),
    ];
    for (path, text, why) in cases {
        if path == &file {
            std::fs::write(path, text).unwrap();
        }
        let _env = bind_env(&env)
            .set(crate::tool_config::TOOL_CONFIG_ENV, path)
            .invalidating(crate::tool_config::invalidate_cache);
        let harness = tempfile::tempdir().unwrap();
        let gate = recorder_unless(harness.path(), NOT_AN_AGENTS, "host_argv", HOST_ACTION);
        let _binary = bind_test_binary(&serial, gate);
        let answer = create_worktree(&asked(&repo));
        let judged = judged(harness.path());
        assert_eq!(judged.len(), 1, "{text}: {judged:?}");
        assert_eq!(judged[0].1, why.is_none(), "{text}: {judged:?}");
        match why {
            Some(why) => {
                let refused = answer.unwrap_err();
                assert!(refused.message().contains(why), "{}", refused.message());
                assert!(made_nothing(&repo), "{text}");
            }
            None => assert!(Path::new(&answer.unwrap().path).is_dir()),
        }
    }
}

/// Of a sparse worktree's commands, Waylode's own are marked; the checkout that
/// fills it is judged as anyone's is.
#[test]
fn a_sparse_worktree_marks_its_own_commands_and_not_the_checkout() {
    let serial = test_serial();
    let harness = tempfile::tempdir().unwrap();
    let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
    let (_folder, repo) = repository();
    let scope = ["src".to_string()];
    let made = create_worktree(&NewWorktree {
        contents: Contents::Sparse {
            scope: &scope,
            share_caches: false,
        },
        ..asked(&repo)
    })
    .unwrap();
    assert_eq!(made.sparse_cone.as_deref(), Some(&scope[..]));
    for (line, marked) in judged(harness.path()) {
        let own = line.starts_with("git worktree add ") || line.starts_with("git sparse-checkout ");
        assert_eq!(marked, own, "{line}");
    }
}

/// The command line's worktree gets every file `.worktreeinclude` names, a
/// delegated thread's all but agents' settings.
#[test]
fn only_a_delegated_worktree_goes_without_agents_settings() {
    let serial = test_serial();
    let harness = tempfile::tempdir().unwrap();
    let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
    let devmap = DevmapMode::None;
    let seeded = |share_caches| Contents::Seeded {
        share_caches,
        devmap,
    };
    for (contents, with_settings) in [
        (seeded(true), true),
        (seeded(false), true),
        (Contents::Delegated { devmap }, false),
    ] {
        let (_folder, repo) = repository();
        let anchor = Path::new(&repo);
        std::fs::write(anchor.join(".gitignore"), ".env\n.mcp.json\n").unwrap();
        git_in(anchor, &["add", ".gitignore"]);
        git_in(anchor, &["commit", "-q", "-m", "ignore rules"]);
        std::fs::write(anchor.join(".worktreeinclude"), ".env\n.mcp.json\n").unwrap();
        std::fs::write(anchor.join(".env"), "A=1").unwrap();
        std::fs::write(anchor.join(".mcp.json"), "{}").unwrap();
        let made = create_worktree(&NewWorktree {
            contents,
            ..asked(&repo)
        })
        .unwrap();
        let made = Path::new(&made.path);
        assert!(made.join(".env").is_file(), "{contents:?}");
        assert_eq!(
            made.join(".mcp.json").exists(),
            with_settings,
            "{contents:?}"
        );
    }
}

/// The command line cannot tell who runs it, so approved hooks run for it as for
/// an agent, while a person's own request keeps them at every level.
#[test]
fn approved_hooks_run_for_an_agent_only_at_the_native_level() {
    let serial = test_serial();
    let harness = tempfile::tempdir().unwrap();
    let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
    for (level, caller, runs) in [
        ("native", HookCaller::Agent, true),
        ("contained", HookCaller::Agent, false),
        ("contained", HookCaller::Person, true),
    ] {
        let _policy = crate::isolation::effective::SavedPolicyForTest::posture(level);
        let (_folder, repo) = repository();
        let hooks = r#"{"worktree":{"post_create":["touch ran.marker"]}}"#;
        std::fs::create_dir_all(Path::new(&repo).join(".gitpulse")).unwrap();
        std::fs::write(Path::new(&repo).join(".gitpulse/hooks.json"), hooks).unwrap();
        crate::engine::approve_worktree_hooks(Path::new(&repo), hooks).unwrap();
        let made = create_worktree(&NewWorktree {
            contents: Contents::Seeded {
                share_caches: false,
                devmap: DevmapMode::None,
            },
            caller,
            ..asked(&repo)
        })
        .unwrap();
        let ran = Path::new(&made.path).join("ran.marker").is_file();
        assert_eq!(ran, runs, "{level} {caller:?}");
        assert_eq!(made.hook_error, None);
        let said = made.hook_notice.unwrap_or_default();
        assert_eq!(said.contains(level), !runs, "{level} {caller:?}: {said}");
    }
}

#[test]
fn an_unapproved_repository_and_a_bad_branch_never_reach_the_gate() {
    let serial = test_serial();
    let harness = tempfile::tempdir().unwrap();
    let _binary = bind_test_binary(&serial, recorder(harness.path(), HOST_ACTION));
    let (_folder, repo) = repository();
    for branch in ["", "-B", "a b", "a..b"] {
        assert!(
            create_worktree(&NewWorktree {
                branch,
                ..asked(&repo)
            })
            .is_err(),
            "{branch:?}"
        );
    }
    let other = tempfile::tempdir().unwrap();
    // `git_in` approves a repository when `init` comes first.
    git_in(other.path(), &["--no-pager", "init", "-q"]);
    let refused = create_worktree(&asked(other.path().to_str().unwrap())).unwrap_err();
    assert!(
        refused.message().contains("REPOSITORY_TRUST_REQUIRED"),
        "{}",
        refused.message()
    );
    assert!(judged(harness.path()).is_empty());
}
