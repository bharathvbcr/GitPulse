// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether, when and how much of a GitPulse profile comes over. Every folder
//! here is temporary.

use super::*;
use std::cell::RefCell;

struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// A profile as beta 1 leaves it.
    fn with_beta_1() -> Self {
        let machine = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let old = machine.old();
        for (name, body) in [
            ("tools.json", "{\"version\":1}"),
            ("terminal-sessions.v1.jsonl", "old session\n"),
            ("agent-mailbox/inbox", "old letter"),
            ("repository-trust-v1/a.repository.json", "approved"),
            ("worktree-hook-approvals-v1/a.json", "approved"),
            ("workbench.sqlite", "the board"),
            ("workbench.sqlite-wal", "its log"),
            ("leases/slot", "4711"),
            ("instance.lock", "4711\n"),
            ("host-load.v1", "load"),
            ("agent-session-state.json", "{}"),
        ] {
            put(&old, name, body);
        }
        machine
    }
    fn old(&self) -> PathBuf {
        self.root.path().join("GitPulse")
    }
    fn new_profile(&self) -> PathBuf {
        self.root.path().join("Waylode")
    }
    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.new_profile().join(name)).ok()
    }
    /// The records in force, by folder.
    fn approvals(&self) -> [Vec<String>; 2] {
        ["repository-trust-v1", "worktree-hook-approvals-v1"].map(|folder| {
            let mut names = entry_names(&self.new_profile().join(folder)).unwrap();
            names.sort();
            names
        })
    }
    fn migrate(&self) -> Result<ProfileMigrationOutcome, String> {
        self.migrate_answering(None, &|_| Ok(()))
    }
    fn migrate_answering(
        &self,
        bring: Option<bool>,
        reached: &dyn Fn(&str) -> Result<(), String>,
    ) -> Result<ProfileMigrationOutcome, String> {
        let new = self.new_profile();
        migrate_profile_with(&self.old(), &new, &new, bring, &|| Ok(()), reached)
    }
    fn settle(
        &self,
        setting: Option<&str>,
        ask: impl FnMut(&MigrationProblem) -> MigrationAnswer,
    ) -> Result<(), String> {
        let new = self.new_profile();
        settle_profile([&self.old(), &new, &new], setting, &|_| Ok(()), ask)
    }
    fn state(&self) -> Option<MigrationState> {
        MigrationRecord::read(&self.new_profile())
            .unwrap()
            .map(|record| record.state)
    }
    fn notice(&self) -> Option<String> {
        take_migration_notice(&self.new_profile())
    }
    /// Every file below `dir`, with its content.
    fn contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_dir() {
                found.extend(Self::contents(&entry.path()));
            } else {
                found.push((entry.path(), fs::read(entry.path()).unwrap()));
            }
        }
        found.sort();
        found
    }
}

fn put(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn never(problem: &MigrationProblem) -> MigrationAnswer {
    panic!("nobody should be asked: {problem:?}")
}

#[test]
fn a_beta_1_profile_comes_over_with_its_approvals_and_without_the_board() {
    let machine = Machine::with_beta_1();
    let before = Machine::contents(&machine.old());
    machine.settle(None, never).unwrap();
    assert_eq!(machine.read("tools.json").unwrap(), "{\"version\":1}");
    assert_eq!(machine.read("agent-mailbox/inbox").unwrap(), "old letter");
    for approval in [
        "repository-trust-v1/a.repository.json",
        "worktree-hook-approvals-v1/a.json",
    ] {
        assert_eq!(machine.read(approval).unwrap(), "approved");
    }
    // The board is `board_adoption`'s, which reads the old folder itself.
    for not_brought in [
        "workbench.sqlite",
        "workbench.sqlite-wal",
        "leases",
        "instance.lock",
        "host-load.v1",
        "agent-session-state.json",
    ] {
        assert!(!machine.new_profile().join(not_brought).exists());
    }
    assert_eq!(machine.state(), Some(MigrationState::Done));
    assert_eq!(machine.notice(), None);
    assert_eq!(Machine::contents(&machine.old()), before);
}

#[test]
fn a_hook_server_or_lease_that_ran_first_costs_nothing() {
    for (name, body) in [
        ("agent-mailbox/inbox", "new letter"),
        ("agy-workspaces/s.json", "{}"),
        ("leases/slot", "1"),
        ("spawn-budget.v2", "budget"),
        ("pr-coordinator/x/cache", "{}"),
        ("oss/workbench.sqlite", "a server's empty board"),
        ("wayloded/wayloded.log", ""),
    ] {
        let machine = Machine::with_beta_1();
        put(&machine.new_profile(), name, body);
        machine.settle(None, never).unwrap();
        assert_eq!(machine.read("tools.json").unwrap(), "{\"version\":1}");
        assert_eq!(
            machine
                .read("repository-trust-v1/a.repository.json")
                .unwrap(),
            "approved"
        );
        assert_eq!(machine.read(name).unwrap(), body, "never overwritten");
        let said = machine.notice();
        if name.starts_with("agent-mailbox") {
            let said = said.unwrap();
            assert!(said.contains("agent-mailbox"), "{said}");
            assert!(
                said.contains(&*machine.old().to_string_lossy()),
                "where: {said}"
            );
            assert!(!said.contains("tools.json"), "{said}");
            assert_eq!(machine.notice(), None, "said once");
        } else {
            assert_eq!(said, None);
        }
    }
}

#[test]
fn a_profile_the_app_has_used_gets_a_notice_and_nothing_else() {
    for proof in WRITTEN_BY_THE_APP {
        let machine = Machine::with_beta_1();
        put(&machine.new_profile(), proof, "{}");
        put(&machine.new_profile(), "keybindings.json", "mine");
        machine.settle(None, never).unwrap();
        assert_eq!(machine.read("tools.json"), None);
        assert!(!machine.new_profile().join("repository-trust-v1").exists());
        let said = machine.notice().unwrap();
        for left in [
            "tools.json",
            "terminal-sessions.v1.jsonl",
            "repository-trust-v1",
        ] {
            assert!(said.contains(left), "{said}");
        }
        assert!(!said.contains("leases"), "{said}");
        assert_eq!(machine.notice(), None, "said once");
        assert_eq!(
            machine.migrate().unwrap(),
            ProfileMigrationOutcome::TargetAlreadyExists
        );
    }
}

#[test]
fn an_unclear_profile_is_asked_about_once_and_approvals_never_come() {
    for answer in [MigrationAnswer::BringOver, MigrationAnswer::Keep] {
        let machine = Machine::with_beta_1();
        put(&machine.new_profile(), "keybindings.json", "mine");
        put(&machine.new_profile(), "tools.json", "newer");
        let asked = RefCell::new(Vec::new());
        machine
            .settle(None, |problem| {
                asked.borrow_mut().push(problem.clone());
                answer
            })
            .unwrap();
        assert_eq!(
            *asked.borrow(),
            [MigrationProblem::Unclear(machine.new_profile())]
        );
        assert_eq!(machine.read("tools.json").unwrap(), "newer");
        assert_eq!(
            machine.read("terminal-sessions.v1.jsonl").is_some(),
            answer == MigrationAnswer::BringOver
        );
        for approvals in APPROVALS {
            assert!(!machine.new_profile().join(approvals).exists());
        }
        let said = machine.notice().unwrap();
        assert!(said.contains("repository-trust-v1"), "{said}");
        assert!(
            said.contains("You'll be asked to approve your repositories again."),
            "{said}"
        );
        machine.settle(None, never).unwrap();
    }
}

#[test]
fn without_anybody_to_ask_an_unclear_profile_is_left_as_it_is() {
    let machine = Machine::with_beta_1();
    put(&machine.new_profile(), "keybindings.json", "mine");
    let before = Machine::contents(&machine.new_profile());
    let said = machine.settle(None, |_| MigrationAnswer::Quit).unwrap_err();
    assert!(said.contains("WAYLODE_GITPULSE_PROFILE=bring"), "{said}");
    assert!(said.contains("WAYLODE_GITPULSE_PROFILE=keep"), "{said}");
    assert_eq!(Machine::contents(&machine.new_profile()), before);

    machine.settle(Some("bring"), never).unwrap();
    assert!(machine.read("terminal-sessions.v1.jsonl").is_some());
    assert!(!machine.new_profile().join("repository-trust-v1").exists());
}

#[test]
fn keep_settles_the_question_without_copying() {
    let machine = Machine::with_beta_1();
    machine.settle(Some("keep"), never).unwrap();
    assert_eq!(machine.state(), Some(MigrationState::Skipped));
    machine.settle(None, never).unwrap();
    assert_eq!(machine.read("tools.json"), None);
}

#[cfg(unix)]
#[test]
fn a_copy_that_fails_halfway_changes_nothing_and_a_retry_finishes_it() {
    use std::os::unix::fs::PermissionsExt as _;
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("not run: root reads every file");
        return;
    }
    let machine = Machine::with_beta_1();
    let locked = machine.old().join("terminal-sessions.v1.jsonl");
    let mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    let refused = machine
        .settle(None, |problem| {
            assert!(matches!(problem, MigrationProblem::Failed(_)));
            MigrationAnswer::Quit
        })
        .unwrap_err();
    assert!(
        refused.contains("WAYLODE_GITPULSE_PROFILE=keep"),
        "{refused}"
    );
    assert!(!machine.new_profile().exists(), "no empty profile");
    assert_eq!(
        entry_names(machine.root.path())
            .unwrap()
            .iter()
            .filter(|name| name.contains("migrating"))
            .count(),
        0
    );
    let mut asked = 0;
    machine
        .settle(None, |_| {
            asked += 1;
            mode(0o600);
            MigrationAnswer::Retry
        })
        .unwrap();
    assert_eq!(asked, 1);
    assert_eq!(
        machine.read("terminal-sessions.v1.jsonl").unwrap(),
        "old session\n"
    );

    // Or deliberately without it, the board included.
    let machine = Machine::with_beta_1();
    fs::set_permissions(
        machine.old().join("tools.json"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let declined = RefCell::new(0);
    let new = machine.new_profile();
    settle_profile(
        [&machine.old(), &new, &new],
        None,
        &|bring| {
            assert!(!bring);
            *declined.borrow_mut() += 1;
            Ok(())
        },
        |_| MigrationAnswer::Keep,
    )
    .unwrap();
    assert_eq!(*declined.borrow(), 1);
    assert_eq!(machine.state(), Some(MigrationState::Skipped));
}

/// Stopped at every point between the copy and the last approval, with a hook
/// writing in between, the next start brings the same profile over. Until the
/// record says that the move is done, no approval it brings is in force.
#[test]
fn a_crash_at_any_step_is_finished_by_the_next_start() {
    for approve in [false, true] {
        for (at, machine) in crashed_everywhere().into_iter().enumerate() {
            let done = machine.state() == Some(MigrationState::Done);
            if !done {
                assert_eq!(machine.state(), Some(MigrationState::Moving));
                assert_eq!(machine.approvals(), NONE, "{at}");
            }
            put(&machine.new_profile(), "agy-workspaces/s.json", "{}");
            let had = machine.approvals();
            if approve && had[0].is_empty() {
                put(&machine.new_profile(), MINE, "given in Waylode");
            }
            machine.settle(None, never).unwrap();
            assert_eq!(machine.state(), Some(MigrationState::Done));
            for name in ["tools.json", "terminal-sessions.v1.jsonl"] {
                assert_eq!(
                    machine.read(name),
                    fs::read_to_string(machine.old().join(name)).ok()
                );
            }
            if approve && had[0].is_empty() {
                assert_eq!(machine.approvals(), [vec!["mine.json"], vec!["a.json"]]);
                assert_eq!(machine.read(MINE).unwrap(), "given in Waylode");
                assert!(machine.notice().unwrap().contains("repository-trust-v1"));
            } else {
                let brought = [vec!["a.repository.json"], vec!["a.json"]];
                assert_eq!(machine.approvals(), brought, "{at}");
                assert_eq!(machine.notice(), None, "{at}");
            }
            assert!(!machine.new_profile().join(APPROVALS_WAITING).exists());
        }
    }
}

/// The next start does not work either, and the person goes on without the old
/// profile: what the interrupted move brought of its approvals is not in force,
/// and what was given in Waylode is.
#[cfg(unix)]
#[test]
fn going_on_without_it_after_a_crash_leaves_no_approval_of_the_old_profile() {
    use std::os::unix::fs::PermissionsExt as _;
    for approve in [false, true] {
        for machine in crashed_everywhere() {
            if machine.state() == Some(MigrationState::Done) {
                continue;
            }
            if approve {
                put(&machine.new_profile(), MINE, "given in Waylode");
            }
            put(&machine.old(), "zz.json", "{}");
            let unreadable = fs::Permissions::from_mode(0o000);
            fs::set_permissions(machine.old().join("zz.json"), unreadable).unwrap();
            let asked = RefCell::new(0);
            machine
                .settle(None, |problem| {
                    assert!(
                        matches!(problem, MigrationProblem::Failed(_)),
                        "{problem:?}"
                    );
                    *asked.borrow_mut() += 1;
                    MigrationAnswer::Keep
                })
                .unwrap();
            assert_eq!(asked.into_inner(), 1);
            assert_eq!(machine.state(), Some(MigrationState::Skipped));
            assert!(!machine.new_profile().join(APPROVALS_WAITING).exists());
            machine.settle(None, never).unwrap();
            if approve {
                assert_eq!(machine.approvals(), [vec!["mine.json"], vec![]]);
                assert_eq!(machine.read(MINE).unwrap(), "given in Waylode");
            } else {
                assert_eq!(machine.approvals(), NONE);
            }
        }
    }
}

const MINE: &str = "repository-trust-v1/mine.json";
const NONE: [Vec<String>; 2] = [Vec::new(), Vec::new()];

/// One machine for each step a first move can be stopped at.
fn crashed_everywhere() -> Vec<Machine> {
    let steps = RefCell::new(0);
    let count = |_: &str| {
        *steps.borrow_mut() += 1;
        Ok(())
    };
    Machine::with_beta_1()
        .migrate_answering(None, &count)
        .unwrap();
    let steps = steps.into_inner();
    assert!(steps >= 8, "{steps}");
    let machines: Vec<Machine> = (0..steps)
        .map(|at| {
            let machine = Machine::with_beta_1();
            let left = RefCell::new(at);
            let _ = machine.migrate_answering(None, &|_| {
                if *left.borrow() == 0 {
                    return Err("crash".into());
                }
                *left.borrow_mut() -= 1;
                Ok(())
            });
            machine
        })
        .collect();
    let done = |machine: &&Machine| machine.state() == Some(MigrationState::Done);
    assert_eq!(machines.iter().filter(done).count(), APPROVALS.len());
    machines
}

#[test]
fn two_starts_at_once_bring_it_over_once() {
    let machine = Machine::with_beta_1();
    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let starts: Vec<_> = (0..2)
            .map(|_| {
                let (old, new) = (machine.old(), machine.new_profile());
                scope.spawn(move || {
                    migrate_profile_with(&old, &new, &new, None, &|| Ok(()), &|_| Ok(()))
                })
            })
            .collect();
        starts
            .into_iter()
            .map(|start| start.join().unwrap().unwrap())
            .collect()
    });
    let copied = |o: &&ProfileMigrationOutcome| matches!(o, ProfileMigrationOutcome::Copied { .. });
    assert_eq!(outcomes.iter().filter(copied).count(), 1, "{outcomes:?}");
    assert!(outcomes.contains(&ProfileMigrationOutcome::TargetAlreadyExists));
}

#[test]
fn a_later_start_brings_nothing_back() {
    let machine = Machine::with_beta_1();
    machine.settle(None, never).unwrap();
    fs::remove_file(machine.new_profile().join("terminal-sessions.v1.jsonl")).unwrap();
    fs::remove_dir_all(machine.new_profile().join("repository-trust-v1")).unwrap();
    machine.settle(None, never).unwrap();
    assert_eq!(machine.read("terminal-sessions.v1.jsonl"), None);
    assert!(!machine.new_profile().join("repository-trust-v1").exists());

    // Nor does a record that got damaged.
    fs::write(machine.new_profile().join(MIGRATION_RECORD), "{").unwrap();
    machine.settle(None, never).unwrap();
    assert_eq!(machine.read("terminal-sessions.v1.jsonl"), None);
}

/// Where state has a folder of its own, use of the app shows there.
#[test]
fn a_separate_state_folder_counts_as_part_of_the_profile() {
    let machine = Machine::with_beta_1();
    let state = machine.root.path().join("state");
    put(&state, "agent-session-state.json", "{}");
    let outcome = migrate_profile_with(
        &machine.old(),
        &machine.new_profile(),
        &state,
        None,
        &|| Ok(()),
        &|_| Ok(()),
    );
    assert_eq!(outcome, Ok(ProfileMigrationOutcome::TargetAlreadyExists));
    assert_eq!(machine.read("tools.json"), None);
}

#[test]
fn the_space_a_copy_needs_depends_on_what_the_file_system_shares() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "p/notes", "12345");
    put(dir.path(), "p/a.sqlite", "1234567");
    let bytes = |beside: &Path| {
        CopyPlan::new(&dir.path().join("p"), &["notes".into(), "a.sqlite".into()])
            .unwrap()
            .bytes(beside)
    };
    let elsewhere = Path::new("/dev");
    assert!(!copies_share_blocks(dir.path(), elsewhere));
    assert_eq!(bytes(elsewhere), 12);
    // With a log, SQLite copies from a copy.
    put(dir.path(), "p/a.sqlite-wal", "123");
    assert_eq!(bytes(elsewhere), 5 + 14);
    if copies_share_blocks(dir.path(), dir.path()) {
        assert_eq!(bytes(dir.path()), 7);
    }
}

/// Whatever is answered, approvals the new profile already has stay as they are.
#[test]
fn approvals_waylode_already_has_are_never_touched() {
    for (proof, answer) in [
        (None, MigrationAnswer::BringOver),
        (None, MigrationAnswer::Keep),
        (Some("agent-session-state.json"), MigrationAnswer::Quit),
    ] {
        let machine = Machine::with_beta_1();
        let store = machine.new_profile().join("repository-trust-v1");
        put(&store, "mine.repository.json", "given in Waylode");
        if let Some(proof) = proof {
            put(&machine.new_profile(), proof, "{}");
        }
        let before = Machine::contents(&store);
        machine.settle(None, |_| answer).unwrap();
        assert_eq!(Machine::contents(&store), before, "{answer:?}");
    }
}

/// A person who keeps the settings in a dotfiles folder and links to them.
#[cfg(unix)]
#[test]
fn what_links_point_to_is_copied_and_the_rest_is_named() {
    use std::os::unix::fs::symlink;
    let machine = Machine::with_beta_1();
    let (old, dotfiles) = (machine.old(), machine.root.path().join("dotfiles"));
    put(&dotfiles, "tools.json", "from dotfiles");
    put(&dotfiles, "mods/one.json", "a mod");
    put(&dotfiles, "approval.json", "planted");
    fs::remove_file(old.join("tools.json")).unwrap();
    symlink("../dotfiles/tools.json", old.join("tools.json")).unwrap();
    symlink(dotfiles.join("mods"), old.join("mods")).unwrap();
    symlink("nowhere", old.join("broken")).unwrap();
    symlink(&old, old.join("agent-mailbox/loop")).unwrap();
    symlink(
        dotfiles.join("approval.json"),
        old.join("repository-trust-v1/b.repository.json"),
    )
    .unwrap();
    machine.settle(None, never).unwrap();

    let new = machine.new_profile();
    assert_eq!(machine.read("tools.json").unwrap(), "from dotfiles");
    assert_eq!(machine.read("mods/one.json").unwrap(), "a mod");
    for copied in ["tools.json", "mods", "mods/one.json"] {
        assert!(!fs::symlink_metadata(new.join(copied)).unwrap().is_symlink());
    }
    // So what Waylode saves stays in its own folder.
    fs::write(new.join("tools.json"), "changed").unwrap();
    assert_eq!(
        fs::read_to_string(dotfiles.join("tools.json")).unwrap(),
        "from dotfiles"
    );
    assert!(machine
        .read("repository-trust-v1/a.repository.json")
        .is_some());
    assert!(!new.join("repository-trust-v1/b.repository.json").exists());

    let record = MigrationRecord::read(&new).unwrap().unwrap();
    assert_eq!(record.links, ["mods", "tools.json"]);
    assert_eq!(
        record.left,
        [
            "agent-mailbox/loop",
            "broken",
            "repository-trust-v1/b.repository.json"
        ]
    );
    let said = machine.notice().unwrap();
    for name in record.links.iter().chain(&record.left) {
        assert!(said.contains(name.as_str()), "{said}");
    }

    // An approvals folder that is itself a link is not followed either.
    let machine = Machine::with_beta_1();
    let approvals = machine.old().join("repository-trust-v1");
    fs::rename(&approvals, machine.root.path().join("away")).unwrap();
    symlink(machine.root.path().join("away"), &approvals).unwrap();
    machine.settle(None, never).unwrap();
    assert!(!machine.new_profile().join("repository-trust-v1").exists());
    assert!(machine
        .notice()
        .unwrap()
        .contains("You'll be asked to approve your repositories again."));
}

/// The board is declined before the answer is recorded, so that a start stopped
/// in between asks again instead of bringing the tasks.
#[test]
fn going_on_without_the_old_profile_declines_the_board_first() {
    let machine = Machine::with_beta_1();
    let new = machine.new_profile();
    let dirs = [&*machine.old(), &*new, &*new];
    let crash = |bring: bool| {
        assert!(!bring);
        assert_eq!(machine.state(), None);
        Err("crash".into())
    };
    settle_profile(dirs, Some("keep"), &crash, never).unwrap_err();
    assert_eq!(machine.state(), None, "still open");
    settle_profile(dirs, Some("keep"), &|_| Ok(()), never).unwrap();
    assert_eq!(machine.state(), Some(MigrationState::Skipped));
}

#[test]
fn each_dialog_says_what_it_costs_and_names_the_choices() {
    use MigrationAnswer::{BringOver, Keep, Quit, Retry};
    let retry = [
        ("Try Again", Retry),
        ("Continue Without It", Keep),
        ("Quit", Quit),
    ];
    let unclear = [
        ("Bring Over", BringOver),
        ("Keep What's Here", Keep),
        ("Quit", Quit),
    ];
    for (problem, detail, choices) in [
        (
            MigrationProblem::Blocked("pid 4711".into()),
            "pid 4711",
            retry,
        ),
        (
            MigrationProblem::Failed("disk full".into()),
            "disk full",
            retry,
        ),
        (
            MigrationProblem::Unclear("/new/Waylode".into()),
            "/new/Waylode",
            unclear,
        ),
    ] {
        let question = problem.question();
        assert_eq!(question.choices, choices, "{problem:?}");
        assert!(question.title.starts_with("Waylode — "));
        for said in [
            "You'll be asked to approve your repositories again.",
            detail,
        ] {
            assert!(question.message.contains(said), "{}", question.message);
        }
    }
}

/// Whatever brings the profile over takes back an earlier decline of the board,
/// before the move counts as done and while no other start can look.
#[test]
fn every_finished_move_takes_back_a_decline_and_going_without_makes_one() {
    use MigrationAnswer::{BringOver, Keep};
    let settle = |machine: &Machine, setting, answer: Option<MigrationAnswer>| {
        let new = machine.new_profile();
        let told = RefCell::new(Vec::new());
        let board = |bring| {
            assert!(!MigrationRecord::settled(&new).unwrap());
            assert_eq!(MigrationLock::is_held(&new), bring);
            told.borrow_mut().push(bring);
            Ok(())
        };
        settle_profile([&machine.old(), &new, &new], setting, &board, |problem| {
            answer.unwrap_or_else(|| never(problem))
        })
        .unwrap();
        told.into_inner()
    };
    // A start that simply works, or is told to.
    for setting in [None, Some("bring")] {
        let machine = Machine::with_beta_1();
        assert_eq!(settle(&machine, setting, None), [true]);
        assert!(settle(&machine, Some("bring"), None).is_empty(), "done");
    }
    // Asked, and either answer lets the tasks come.
    for answer in [BringOver, Keep] {
        let machine = Machine::with_beta_1();
        put(&machine.new_profile(), "unknown.json", "{}");
        assert_eq!(settle(&machine, None, Some(answer)), [true], "{answer:?}");
    }
    let machine = Machine::with_beta_1();
    assert_eq!(settle(&machine, Some("keep"), None), [false]);
    assert!(settle(&machine, Some("bring"), None).is_empty(), "settled");

    // One that cannot be taken back leaves the move open.
    let machine = Machine::with_beta_1();
    let new = machine.new_profile();
    let refuse = || Err("no".to_string());
    migrate_profile_with(&machine.old(), &new, &new, None, &refuse, &|_| Ok(())).unwrap_err();
    assert_eq!(machine.state(), Some(MigrationState::Moving));
    assert_eq!(settle(&machine, None, None), [true]);
}

#[cfg(unix)]
#[test]
fn a_link_whose_target_cannot_be_copied_is_named() {
    use std::os::unix::fs::{symlink, PermissionsExt as _};
    let locked = fs::Permissions::from_mode(0o000);
    for (link, target) in [("mods", "mods"), ("keys.json", "keys.json")] {
        let machine = Machine::with_beta_1();
        let dotfiles = machine.root.path().join("dotfiles");
        fs::create_dir_all(dotfiles.join("mods")).unwrap();
        put(&dotfiles, "keys.json", "{}");
        symlink(dotfiles.join(target), machine.old().join(link)).unwrap();
        fs::set_permissions(dotfiles.join(target), locked.clone()).unwrap();
        let error = machine.migrate().unwrap_err();
        fs::set_permissions(dotfiles.join(target), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(error.contains(&format!("{link}, a link to ")), "{error}");
        assert_eq!(machine.state(), None);
    }
}
