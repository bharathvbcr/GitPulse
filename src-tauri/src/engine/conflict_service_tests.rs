// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::post_land_restack::tests::Repo;
use super::*;
use crate::engine::git_writer::{BranchReplay, GitWriter};

const BASE: &str = "use std::fmt;\n\nfn main() {\n    println!(\"hello\");\n}\n";

fn with_import(name: &str) -> String {
    BASE.replacen('\n', &format!("\nuse std::{name};\n"), 1)
}

type Change<'a> = &'a dyn Fn(&Repo);

fn write(repo: &Repo, file: &str, content: impl AsRef<[u8]>) {
    std::fs::write(repo.path().join(file), content).unwrap();
}

fn commit(repo: &Repo, message: &str) {
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", message]);
}

/// `main` with `base` and then `ours`, and `feat/x` with `base` and then `theirs`.
fn diverged(base: Change, ours: Change, theirs: Change) -> Repo {
    let repo = Repo::new();
    write(&repo, "src.rs", BASE);
    base(&repo);
    commit(&repo, "base");
    repo.git(&["checkout", "-q", "-b", "feat/x"]);
    theirs(&repo);
    commit(&repo, "theirs");
    repo.git(&["checkout", "-q", "main"]);
    ours(&repo);
    commit(&repo, "ours");
    repo
}

fn both_import(repo_extra: Change) -> Repo {
    diverged(
        repo_extra,
        &|repo| write(repo, "src.rs", with_import("fs")),
        &|repo| write(repo, "src.rs", with_import("io")),
    )
}

fn merge(repo: &Repo, budget: &mut AutoResolveBudget) -> Result<OdbMerge, String> {
    let quarantine = ObjectQuarantine::new(repo.path()).unwrap();
    let (ours, theirs) = (repo.tip("main"), repo.tip("feat/x"));
    merge_in_quarantine(repo.path(), &quarantine, &ours, &theirs, None, budget)
        .map_err(CommandError::into_message)
}

fn left(repo: &Repo) -> String {
    match merge(repo, &mut AutoResolveBudget::per_operation()) {
        Ok(OdbMerge::Left { why }) => why,
        other => panic!("not left: {other:?}"),
    }
}

fn objects(repo: &Repo) -> String {
    repo.git(&["count-objects", "-v"])
}

#[test]
fn a_merge_settles_nothing_unless_it_is_told_to() {
    let repo = both_import(&|_| {});
    let before = objects(&repo);
    let (ours, theirs) = (repo.tip("main"), repo.tip("feat/x"));

    let mut off = AutoResolve::default();
    assert!(off.settle(repo.path(), &ours, &theirs).is_none());
    assert!(off.files.is_empty());
    assert_eq!(objects(&repo), before);

    let mut on = AutoResolve::when(true);
    let tree = on.settle(repo.path(), &ours, &theirs).unwrap().unwrap();
    assert_eq!(
        on.files,
        [AutoResolvedFile {
            path: "src.rs".into(),
            tier: ResolutionTier::Tier1Imports
        }]
    );
    let settled = repo.git(&["show", &format!("{tree}:src.rs")]);
    for line in ["use std::fmt;", "use std::fs;", "use std::io;"] {
        assert_eq!(settled.matches(line).count(), 1, "{settled}");
    }
    assert!(!settled.contains("<<<<<<<") && !settled.contains(">>>>>>>"));
    let note = auto_resolved_note(&on.files).unwrap();
    assert!(note.contains("src.rs (added imports)"), "{note}");
}

#[test]
fn a_merge_commit_names_every_settled_file_in_its_last_trailers() {
    let file = |path: &str| AutoResolvedFile {
        path: path.into(),
        tier: ResolutionTier::Tier1Lockfile,
    };
    let repo = both_import(&|_| {});
    let plain = name_settled(repo.path(), "Merge branch 'x' into main", &[]).unwrap();
    assert_eq!(plain, "Merge branch 'x' into main");

    // All of them, unlike the note, and in the block the message already ends with.
    let many: Vec<_> = (0..12).map(|n| file(&format!("{n}/Cargo.lock"))).collect();
    let named = name_settled(
        repo.path(),
        "Land x\n\nSigned-off-by: A <a@example.com>\n",
        &many,
    )
    .unwrap();
    let last = named.rsplit("\n\n").next().unwrap();
    assert!(last.starts_with("Signed-off-by: A"), "{named}");
    assert_eq!(last.matches(SETTLED_TRAILER).count(), 12, "{named}");
    assert!(last.contains("Waylode-Settled-By-Rule: 11/Cargo.lock (added lockfile packages)"));

    let named = name_settled(repo.path(), "Land x\r\n\r\nWaylode-Session: s1", &many[..1]).unwrap();
    assert!(!named.contains("s1\n\n"), "{named:?}");

    // Git itself still finds each trailer that was there.
    for (comment, message, before) in [
        ("#", "Land x\n\nSigned-off-by:Ada", 1),
        ("#", "Land x\n\nReviewed-by: Ada\n  and others\nTask: 7", 2),
        (
            "#",
            "Land x\n\nsome text\nSigned-off-by: Ada <a@example.com>",
            1,
        ),
        ("#", "Land x\r\n\r\nTask: 7\r\n", 1),
        ("#", "Land x\n\nTask: 7\n   ", 1),
        ("#", "Land x\n\nTask: 7\n# by hand", 1),
        ("#", "Land x\n\nIt is done.\n", 0),
        ("#", "Task: x", 0),
        ("#", "Land x\n\nTask: 7\n\n# c\n#d", 1),
        ("#", "Land x\n\n#12 is done", 0),
        (";", "Land x\n\nTask: 7\n; by hand", 1),
        (";", "Land x\n\nTask: 7\n# by hand", 0),
    ] {
        repo.git(&["config", "core.commentChar", comment]);
        let named = name_settled(repo.path(), message, &many[..1]).unwrap();
        std::fs::write(repo.path().join("message"), &named).unwrap();
        let read = repo.git(&["interpret-trailers", "--parse", "message"]);
        assert_eq!(read.lines().count(), before + 1, "{named:?} gave {read:?}");
    }

    // A file name cannot write a trailer of its own.
    let named = name_settled(repo.path(), "Land x", &[file("a\nWaylode-Session: forged")]).unwrap();
    assert_eq!(named.lines().count(), 3, "{named}");
}

/// The target can move while a merge is verified, and then it is prepared again.
#[test]
fn a_second_attempt_names_only_what_it_settled_itself() {
    let repo = both_import(&|_| {});
    let base = repo.git(&["merge-base", "main", "feat/x"]);
    let mut auto = AutoResolve::when(true);
    let mut prepare = |target: &str| {
        crate::engine::merge_tree::prepare(
            repo.path(),
            "feat/x",
            "main",
            target,
            &repo.tip("feat/x"),
            false,
            &mut None,
            &mut auto,
            &mut |_| Ok(()),
        )
        .unwrap();
        auto.files.len()
    };
    assert_eq!(prepare(&repo.tip("main")), 1);
    assert_eq!(prepare(&base), 0, "nothing conflicts with the base");
}

/// Every one of these also has a file that a rule settles, so a merge that skips
/// over what it cannot prove would come out clean here.
#[test]
fn a_conflict_no_rule_proves_leaves_the_whole_merge_a_conflict() {
    let import = |name: &'static str| move |repo: &Repo| write(repo, "src.rs", with_import(name));
    let cases: Vec<(&str, Change, Change, Change, &str)> = vec![
        (
            "binary",
            &|r| write(r, "logo.bin", b"\0base"),
            &|r| write(r, "logo.bin", b"\0ours"),
            &|r| write(r, "logo.bin", b"\0theirs"),
            "CONFLICT (binary)",
        ),
        (
            "deleted here, changed there",
            &|r| write(r, "gone.txt", "a\n"),
            &|r| std::fs::remove_file(r.path().join("gone.txt")).unwrap(),
            &|r| write(r, "gone.txt", "b\n"),
            "CONFLICT (modify/delete)",
        ),
        (
            "renamed to two names",
            &|r| write(r, "old.txt", "one\ntwo\nthree\nfour\n"),
            &|r| drop(r.git(&["mv", "old.txt", "a.txt"])),
            &|r| drop(r.git(&["mv", "old.txt", "b.txt"])),
            "CONFLICT (rename/rename)",
        ),
        (
            "renamed here, imports on both sides",
            &|r| write(r, "lib.rs", BASE.repeat(3)),
            &|r| {
                r.git(&["mv", "lib.rs", "core.rs"]);
                write(
                    r,
                    "core.rs",
                    BASE.repeat(3).replacen('\n', "\nuse std::fs;\n", 1),
                );
            },
            &|r| {
                write(
                    r,
                    "lib.rs",
                    BASE.repeat(3).replacen('\n', "\nuse std::io;\n", 1),
                )
            },
            "renamed on one side",
        ),
        (
            "added on both sides",
            &|_| {},
            &|r| write(r, "new.rs", with_import("fs")),
            &|r| write(r, "new.rs", with_import("io")),
            "",
        ),
        (
            "a lockfile of a kind no rule knows",
            &|r| write(r, "flake.lock", "a\n"),
            &|r| write(r, "flake.lock", "a\nb\n"),
            &|r| write(r, "flake.lock", "a\nc\n"),
            "flake.lock: ",
        ),
        (
            "the same function",
            &|r| write(r, "body.rs", BASE),
            &|r| write(r, "body.rs", BASE.replace("hello", "main")),
            &|r| write(r, "body.rs", BASE.replace("hello", "feat")),
            "body.rs: ",
        ),
        (
            "a merge driver of its own",
            &|r| {
                write(r, ".gitattributes", "gen.rs merge=generated\n");
                write(r, "gen.rs", BASE);
            },
            &|r| write(r, "gen.rs", with_import("fs")),
            &|r| write(r, "gen.rs", with_import("io")),
            "its merge attribute in .gitattributes is `generated`",
        ),
    ];
    for (name, base, ours, theirs, why) in cases {
        let repo = diverged(
            base,
            &|repo| {
                ours(repo);
                import("fs")(repo);
            },
            &|repo| {
                theirs(repo);
                import("io")(repo);
            },
        );
        let before = objects(&repo);
        let said = left(&repo);
        assert!(said.contains(why), "{name}: {said}");
        let (ours, theirs) = (repo.tip("main"), repo.tip("feat/x"));
        let mut auto = AutoResolve::when(true);
        let refused = auto.settle(repo.path(), &ours, &theirs).unwrap();
        assert_eq!(refused, Err(said), "{name}");
        assert!(auto.files.is_empty(), "{name}: {:?}", auto.files);
        assert_eq!(objects(&repo), before, "{name}: nothing is kept");
    }
}

#[test]
fn a_submodule_conflict_is_left() {
    let point_at = |oid: char| {
        move |repo: &Repo| {
            std::fs::create_dir_all(repo.path().join("sub")).unwrap();
            let entry = format!("160000,{},sub", String::from(oid).repeat(40));
            repo.git(&["update-index", "--add", "--cacheinfo", &entry]);
        }
    };
    let repo = diverged(&point_at('1'), &point_at('2'), &point_at('3'));
    let why = left(&repo);
    assert!(why.contains("CONFLICT (submodule"), "{why}");
}

#[cfg(unix)]
#[test]
fn a_symlink_and_a_changed_mode_are_left() {
    use std::os::unix::fs::PermissionsExt as _;
    let link = |to: &'static str| {
        move |repo: &Repo| {
            let at = repo.path().join("link");
            let _ = std::fs::remove_file(&at);
            std::os::unix::fs::symlink(to, at).unwrap();
        }
    };
    let why = left(&diverged(&link("a"), &link("b"), &link("c")));
    assert!(why.contains("link"), "{why}");

    let repo = diverged(
        &|_| {},
        &|repo| {
            write(repo, "src.rs", with_import("fs"));
            let run = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(repo.path().join("src.rs"), run).unwrap();
        },
        &|repo| write(repo, "src.rs", with_import("io")),
    );
    let why = left(&repo);
    assert!(why.contains("src.rs: "), "{why}");
}

#[test]
fn files_bytes_and_time_are_bounded_for_the_whole_operation() {
    let repo = diverged(
        &|repo| write(repo, "two.rs", BASE),
        &|repo| {
            write(repo, "src.rs", with_import("fs"));
            write(repo, "two.rs", with_import("fs"));
        },
        &|repo| {
            write(repo, "src.rs", with_import("io"));
            write(repo, "two.rs", with_import("io"));
        },
    );
    let within = |mut budget: AutoResolveBudget| merge(&repo, &mut budget);
    assert!(matches!(
        within(AutoResolveBudget::new(2, 4096)),
        Ok(OdbMerge::Settled { files, .. }) if files.len() == 2
    ));
    let files = within(AutoResolveBudget::new(1, 4096)).unwrap_err();
    assert!(files.contains("2 files conflict, and at most 1"), "{files}");
    let bytes = within(AutoResolveBudget::new(2, 300)).unwrap_err();
    assert!(bytes.contains("too large"), "{bytes}");
    let late = within(AutoResolveBudget::lasting(Duration::ZERO)).unwrap_err();
    assert!(late.contains("time allowed"), "{late}");

    // What one merge used up is gone for the next one.
    let mut shared = AutoResolveBudget::new(3, 4096);
    assert!(matches!(
        merge(&repo, &mut shared),
        Ok(OdbMerge::Settled { .. })
    ));
    assert!(merge(&repo, &mut shared).is_err());
}

/// A command that hangs is stopped when the time of the whole operation is up, and not
/// after its own 90 s or, as `cat-file` was here, never.
#[cfg(unix)]
#[test]
fn a_command_that_hangs_ends_with_the_time_of_the_operation() {
    let repo = both_import(&|_| {});
    for hangs in ["check-attr", "cat-file"] {
        let (_dir, path) = super::super::post_land_restack::tests::wrapped_git(&format!(
            r#"case " $* " in *" {hangs} "*) sleep 80;; esac"#
        ));
        let began = Instant::now();
        let late = crate::engine::git_cli::with_test_git_path(&path, || {
            merge(
                &repo,
                &mut AutoResolveBudget::lasting(Duration::from_secs(5)),
            )
        })
        .unwrap_err();
        assert!(late.contains("time allowed"), "{hangs}: {late}");
        let took = began.elapsed();
        assert!(took < Duration::from_secs(60), "{hangs}: {took:?}");
    }
}

/// `git replay` and the copy by rule of a branch that has no conflict, without
/// the committer, whose time is that of the copy, and the encoding: git writes the
/// message anew in UTF-8, and the copy keeps its bytes and the header.
#[test]
fn a_copy_is_the_one_git_replay_makes() {
    let repo = Repo::new();
    let base = repo.tip("main");
    repo.git(&["checkout", "-q", "-b", "feat/x"]);
    write(&repo, "one.txt", "one\n");
    repo.git(&["add", "-A"]);
    let author = "--author=Ann Other <ann@example.com>";
    let date = "--date=2020-01-02T03:04:05+0530";
    let message = "one\n\n  indented body\n\nReviewed-by: R <r@example.com>";
    repo.git(&["commit", "-q", author, date, "-m", message]);
    write(&repo, "both.txt", "the same on both\n");
    commit(&repo, "there already");
    commit(&repo, "empty from the start");
    write(&repo, "two.txt", "two\n");
    repo.git(&["add", "-A"]);
    let latin = ["-c", "i18n.commitEncoding=ISO-8859-1"];
    repo.git(&[latin[0], latin[1], "commit", "-q", "-m", "two"]);
    repo.git(&["checkout", "-q", "main"]);
    write(&repo, "both.txt", "the same on both\n");
    commit(&repo, "main has it");
    let (onto, tip) = (repo.tip("main"), repo.tip("feat/x"));

    let argv = GitWriter::replay_branch_argv(&onto, &base, "feat/x");
    let allowed = argv.args().judged_in(repo.path(), &mut |_| Ok(())).unwrap();
    let by_git = match GitWriter::replay_branch(repo.path(), allowed, &base, "feat/x", &tip) {
        Ok(BranchReplay::NewTip(tip)) => tip,
        _ => panic!("git replay did not copy the branch"),
    };
    let by_rule = match replay_by_rule(repo.path(), &onto, &base, &tip).unwrap() {
        RuleReplay::NewTip { tip, files } => {
            assert!(files.is_empty());
            tip
        }
        RuleReplay::Left { why } => panic!("{why}"),
    };
    let range = |tip: &str| repo.git(&["rev-list", "--reverse", &format!("{onto}..{tip}")]);
    let without_committer = |oid: &str| -> Vec<String> {
        let raw = git_captured(repo.path(), &["cat-file", "commit", oid]).unwrap();
        String::from_utf8_lossy(&raw.stdout)
            .lines()
            .filter(|line| {
                let header = line.split(' ').next().unwrap();
                !matches!(header, "committer" | "parent" | "encoding")
            })
            .map(str::to_string)
            .collect()
    };
    let copies =
        |tip: &str| -> Vec<Vec<String>> { range(tip).lines().map(without_committer).collect() };
    assert_eq!(copies(&by_rule), copies(&by_git));
    assert_eq!(
        copies(&by_rule).len(),
        3,
        "the one that was there is left out"
    );
}

#[test]
fn a_replay_is_bounded_and_takes_only_a_line_of_commits() {
    let why = |repo: &Repo, base: &str| {
        let (onto, tip) = (repo.tip("main"), repo.tip("feat/x"));
        match replay_by_rule(repo.path(), &onto, base, &tip).unwrap() {
            RuleReplay::Left { why } => why,
            RuleReplay::NewTip { tip, .. } => panic!("copied to {tip}"),
        }
    };
    let repo = both_import(&|_| {});
    let base = repo.git(&["merge-base", "main", "feat/x"]);
    repo.git(&["checkout", "-q", "feat/x"]);
    repo.git(&["checkout", "-q", "-b", "side", &base]);
    commit(&repo, "side");
    repo.git(&["checkout", "-q", "feat/x"]);
    let plain = repo.tip("feat/x");
    repo.git(&["merge", "-q", "--no-ff", "-m", "a merge", "side"]);
    assert!(why(&repo, &base).contains("not one after the other"));

    repo.git(&["reset", "-q", "--hard", &plain]);
    for at in 0..MAX_AUTO_RESOLVE_COMMITS {
        commit(&repo, &format!("{at}"));
    }
    assert!(why(&repo, &base).contains("more than 64 commits"));

    // Everything it has is on main already.
    let landed = Repo::new();
    let base = landed.tip("main");
    for branch in ["feat/x", "main"] {
        landed.git(&["checkout", "-q", "-B", branch, &base]);
        write(&landed, "same.txt", "same\n");
        commit(&landed, branch);
    }
    assert!(why(&landed, &base).contains("nothing of its own"));
}

#[test]
fn a_copied_commit_loses_its_signature_and_keeps_every_other_header() {
    let raw = b"tree 1\nparent 2\nparent 3\nauthor A <a> 1 +0000\ncommitter C <c> 2 +0000\n\
                encoding latin\ngpgsig -----BEGIN\n \n abc\n -----END\nodd one\n two\n\nsub\xe9ject\n\nbody\n";
    let copy = copied_commit(raw, "T", "P", "N <n> 3 +0000").unwrap();
    let expected: &[u8] = b"tree T\nparent P\nauthor A <a> 1 +0000\ncommitter N <n> 3 +0000\n\
                            encoding latin\nodd one\n two\n\nsub\xe9ject\n\nbody\n";
    assert_eq!(copy, expected);
    assert_eq!(copied_commit(b"tree 1\n\nno author\n", "T", "P", "N"), None);
    assert_eq!(copied_commit(b"no end", "T", "P", "N"), None);
}

/// Two conflicted files in the checkout. A rule settles both, until somebody has
/// worked on one of them.
#[test]
fn a_file_somebody_has_edited_since_the_merge_is_not_overwritten() {
    let repo = diverged(
        &|repo| write(repo, "two.rs", BASE),
        &|repo| {
            write(repo, "src.rs", with_import("fs"));
            write(repo, "two.rs", with_import("fs"));
        },
        &|repo| {
            write(repo, "src.rs", with_import("io"));
            write(repo, "two.rs", with_import("io"));
        },
    );
    assert_ne!(
        git_captured(repo.path(), &["merge", "feat/x"])
            .unwrap()
            .status_code,
        0
    );
    let run = |apply: bool, seen: Vec<AutoResolveBatchFileInput>| {
        let allow = || {
            Ok(PolicyVerdict {
                status: crate::harness::PolicyStatus::Allowed,
                checked: true,
                target: String::new(),
                rule: String::new(),
                severity: String::new(),
                reason: String::new(),
                demoted: String::new(),
                task_id: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                detail: String::new(),
                detail_code: String::new(),
                ticket_id: String::new(),
                key_id: String::new(),
            })
        };
        auto_resolve_conflicts_with_gate(
            repo.arg(),
            &AutoResolveAllRequest {
                apply,
                expected_revisions: seen,
            },
            None,
            |_, _| allow(),
            |_| allow(),
        )
        .unwrap()
    };
    let both = run(false, Vec::new());
    assert_eq!(
        (both.resolved_count, both.unresolved_count),
        (2, 0),
        "{both:?}"
    );

    let conflicted = std::fs::read_to_string(repo.path().join("src.rs")).unwrap();
    let edited = conflicted.replace("hello", "my own work");
    let finished = with_import("fs");
    for (mine, says) in [
        (edited, "edited after the merge"),
        (finished, "resolved by hand"),
    ] {
        write(&repo, "src.rs", &mine);
        let seen = run(false, Vec::new());
        let revisions = seen
            .files
            .iter()
            .map(|file| AutoResolveBatchFileInput {
                file_path: file.file_path.clone(),
                revision: file.revision.clone(),
            })
            .collect();
        let done = run(true, revisions);
        let of = |name: &str| {
            done.files
                .iter()
                .find(|file| file.file_path == name)
                .unwrap()
        };
        let src = of("src.rs");
        assert!(!src.resolved && !src.applied, "{src:?}");
        assert!(src.reason.as_ref().unwrap().contains(says), "{src:?}");
        assert_eq!(
            std::fs::read_to_string(repo.path().join("src.rs")).unwrap(),
            mine
        );
        if done.applied_count == 1 {
            assert!(of("two.rs").staged, "{done:?}");
            // Back to the conflict, for the next round.
            repo.git(&["checkout", "-q", "-m", "--", "two.rs"]);
        } else {
            panic!("two.rs was not settled: {done:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn own_text_in_a_proposal_is_judged_as_a_write_of_that_file() {
    use crate::harness::host_route::tests::sent::{
        recorder_unless, requests, HOST_ACTION, NOT_AN_AGENTS,
    };
    use crate::harness::host_route::McpTool;
    use crate::harness::sidecar::{bind_test_binary, test_serial};

    let repo = both_import(&|_| {});
    let (main, source) = (repo.tip("main"), repo.tip("feat/x"));
    let parked = land_proposals::create_proposal(
        repo.path(),
        &land_proposals::CreateProposalRequest {
            branch: "main".into(),
            tip_oid: main.clone(),
            source_commit_oid: source,
            resolver: "test".into(),
            requested_by: "test".into(),
            files: vec![ProposedFileInput {
                path: "src.rs".into(),
                mode: "100644".into(),
                bytes: with_import("io").into_bytes(),
            }],
            expected_old_oid: None,
        },
    )
    .unwrap();

    let serial = test_serial();
    let dir = tempfile::tempdir().unwrap();
    let _binary = bind_test_binary(
        &serial,
        recorder_unless(dir.path(), HOST_ACTION, "src.rs", NOT_AN_AGENTS),
    );
    let land = |resolution: serde_json::Value| {
        let resolution: ProposalResolutionInput = serde_json::from_value(resolution).unwrap();
        land_proposal_with_resolutions(
            LandProposalServiceRequest {
                repo_path: repo.arg().into(),
                proposal_ref: parked.ref_name.clone(),
                target_branch: "main".into(),
                expected_proposal_commit_oid: None,
                expected_target_tip_oid: None,
                // No resolution builds this one, so what gets past the gate stops here.
                tree_oid: Some("0".repeat(40)),
                resolutions: vec![resolution],
                held: false,
                resolver: None,
                default_resolver: "test".into(),
                requested_by: None,
                default_requested_by: "test".into(),
                commit_message: None,
                session: None,
                resolver_session: None,
            },
            HostRoute::tool(McpTool::LandProposals, false),
        )
        .unwrap_err()
        .to_string()
    };
    let asked = || {
        let sent = requests(dir.path());
        sent.iter().filter(|sent| sent["path"] == "src.rs").count()
    };

    let own_chunk = serde_json::json!([{ "choice": "custom", "custom": "use std::net;\n" }]);
    for own in [
        serde_json::json!({ "file_path": "src.rs", "choice": "content", "content": BASE }),
        serde_json::json!({ "file_path": "src.rs", "choice": "chunks", "chunks": own_chunk }),
    ] {
        let before = asked();
        let why = land(own);
        assert!(why.contains("command.git_read_argument"), "{why}");
        assert_eq!(asked(), before + 1);
    }

    let before = asked();
    let both = serde_json::json!([{ "choice": "both_ours_first" }]);
    for taken in [
        serde_json::json!({ "file_path": "src.rs", "choice": "ours" }),
        serde_json::json!({ "file_path": "src.rs", "choice": "accept_proposal" }),
        serde_json::json!({ "file_path": "src.rs", "choice": "chunks", "chunks": both }),
    ] {
        let why = land(taken);
        assert!(!why.contains("command.git_read_argument"), "{why}");
    }
    assert_eq!(
        asked(),
        before,
        "a side or the proposal is no text of the caller"
    );
    assert_eq!(repo.tip("main"), main);
}

/// Git takes `merge.default` for a file whose attributes name no driver.
#[test]
fn a_default_merge_driver_keeps_the_rules_away_unless_the_file_is_text() {
    let repo = both_import(&|_| {});
    repo.git(&["config", "merge.default", "generated"]);
    repo.git(&["config", "merge.generated.driver", "false"]);
    let why = left(&repo);
    assert!(
        why.contains("`merge.default` in Git's settings is `generated`"),
        "{why}"
    );
    for plain in ["text", ""] {
        repo.git(&["config", "merge.default", plain]);
        let budget = &mut AutoResolveBudget::per_operation();
        assert!(matches!(merge(&repo, budget), Ok(OdbMerge::Settled { .. })));
    }

    let repo = both_import(&|repo| write(repo, ".gitattributes", "src.rs merge\n"));
    repo.git(&["config", "merge.default", "generated"]);
    let budget = &mut AutoResolveBudget::per_operation();
    assert!(matches!(merge(&repo, budget), Ok(OdbMerge::Settled { .. })));
}

#[test]
fn the_versions_of_a_conflict_are_measured_without_reading_them() {
    let repo = both_import(&|_| {});
    let quarantine = ObjectQuarantine::new(repo.path()).unwrap();
    let inspection = inspect_merge_conflicts_in_quarantine_with_base(
        repo.path(),
        &quarantine,
        &repo.tip("main"),
        &repo.tip("feat/x"),
        None,
        9,
    )
    .unwrap();
    assert!(inspection.conflicts[0].conflict_blob_bytes.is_none());
    let sizes = sizes_of_sides(repo.path(), &quarantine, &inspection.conflicts).unwrap();
    let expected = BASE.len() + with_import("fs").len() + with_import("io").len();
    assert_eq!(sizes, [expected]);
}

#[test]
fn a_failed_check_names_what_was_settled_whoever_asked_for_it() {
    let files = [AutoResolvedFile {
        path: "src.rs".into(),
        tier: ResolutionTier::Tier1Imports,
    }];
    for (own, says) in [
        (true, "repository's checks"),
        (false, "the check it was made with"),
    ] {
        let said = settled_but_failed(&files, own, "It broke.");
        assert!(
            said.contains("src.rs (added imports)") && said.contains(says),
            "{said}"
        );
        assert!(said.ends_with("It broke."), "{said}");
    }
    assert_eq!(settled_but_failed(&[], false, "It broke."), "It broke.");
}
