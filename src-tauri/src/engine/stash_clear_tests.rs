// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::engine::stash::list;
use crate::ipc_error::IpcErrorKind;
use crate::test_support::{git_in, git_stdout, repo_with_worktrees, trust_repo};
use tempfile::TempDir;

struct Fixture {
    main: TempDir,
    _parent: TempDir,
    repo: String,
    linked: String,
}

impl Fixture {
    /// Stashes `subjects` in turn, the second one in a linked worktree.
    fn new(subjects: &[&str]) -> Self {
        let (main, parent, paths) = repo_with_worktrees(1);
        trust_repo(main.path());
        git_in(main.path(), &["config", "user.name", "Tester"]);
        git_in(main.path(), &["config", "user.email", "tester@example.com"]);
        let repo = main.path().to_str().unwrap().to_owned();
        let linked = paths[0].to_str().unwrap().to_owned();
        let at = Self {
            main,
            _parent: parent,
            repo,
            linked,
        };
        for (n, subject) in subjects.iter().enumerate() {
            let dir = if n == 1 { &at.linked } else { &at.repo };
            at.stash_in(dir, subject);
        }
        at
    }

    /// One stash of a staged and an untracked file, both named by it.
    fn stash_in(&self, dir: &str, subject: &str) {
        let dir = Path::new(dir);
        std::fs::write(dir.join("staged.txt"), subject).unwrap();
        git_in(dir, &["add", "staged.txt"]);
        std::fs::write(dir.join("untracked.txt"), subject).unwrap();
        git_in(dir, &["stash", "push", "-q", "-u", "-m", subject]);
    }

    fn on_the_list(&self) -> Vec<(String, String)> {
        let list = list(&self.repo).unwrap();
        assert!(!list.truncated);
        list.entries
            .into_iter()
            .map(|entry| (entry.oid, entry.subject))
            .collect()
    }

    fn oids(&self) -> Vec<String> {
        self.on_the_list().into_iter().map(|(oid, _)| oid).collect()
    }

    fn clear(&self) -> StashesCleared {
        let (_, cleared) =
            clear_with(&self.repo, &self.oids(), &mut |_| Ok(())).expect("the clearing");
        cleared
    }

    fn refs(&self) -> String {
        git_stdout(self.main.path(), &["for-each-ref", BACKUPS])
    }
}

const THREE: [&str; 3] = ["plain", "with \"quotes\" and $(x)", "  # -m spaced"];

#[test]
fn what_was_cleared_comes_back_with_messages_order_and_content() {
    let at = Fixture::new(&THREE);
    let before = at.on_the_list();
    assert_eq!(before.len(), 3);
    let cleared = at.clear();
    assert_eq!(cleared.count, 3);
    assert!(at.on_the_list().is_empty());
    // The stashes are held by the backup alone now.
    git_in(at.main.path(), &["gc", "-q", "--prune=now"]);

    let known = backups(&at.repo).unwrap();
    assert!(!known.truncated);
    assert_eq!(known.backups.len(), 1);
    let backup = &known.backups[0];
    assert_eq!(backup.reference, cleared.backup);
    assert_eq!((backup.count, backup.missing), (3, 3));
    assert_eq!(backup.problem, None);
    assert!(backup.taken_at > 0);

    let (_, back) = bring_back_with(&at.repo, &cleared.backup, &mut |_| Ok(())).unwrap();
    assert_eq!(back.count, 3);
    assert_eq!(at.on_the_list(), before);
    assert_eq!(backups(&at.repo).unwrap().backups[0].missing, 0);
    // The one that was made in the linked worktree.
    git_in(at.main.path(), &["stash", "apply", "-q", "stash@{1}"]);
    for name in ["staged.txt", "untracked.txt"] {
        let text = std::fs::read_to_string(at.main.path().join(name)).unwrap();
        assert_eq!(text, THREE[1], "{name}");
    }
}

#[test]
fn every_line_that_writes_is_asked_about_and_built_here() {
    let at = Fixture::new(&["one", "two"]);
    let mut asked = Vec::new();
    let (_, cleared) = clear_with(&at.repo, &at.oids(), &mut |argv| {
        asked.push(argv.full()[1..3].join(" "));
        Ok(())
    })
    .unwrap();
    bring_back_with(&at.repo, &cleared.backup, &mut |argv| {
        asked.push(argv.full()[1..3].join(" "));
        Ok(())
    })
    .unwrap();
    let begins = [
        "commit-tree",
        "commit-tree",
        "update-ref refs/gitpulse/stash-backup/",
        "update-ref --no-deref",
        "stash store",
        "stash store",
    ];
    assert_eq!(asked.len(), begins.len(), "{asked:?}");
    for (line, begin) in asked.iter().zip(begins) {
        assert!(line.starts_with(begin), "{line} for {begin}");
    }
}

#[test]
fn a_list_the_person_did_not_see_is_not_cleared() {
    let at = Fixture::new(&["one", "two"]);
    let seen = at.oids();
    let newest = &seen[..1];
    let other_order: Vec<String> = seen.iter().rev().cloned().collect();
    for shown in [newest, &other_order[..], &[]] {
        let error = clear_with(&at.repo, shown, &mut |_| -> Result<(), CommandError> {
            panic!("asked the gate")
        })
        .unwrap_err();
        assert_eq!(error.kind(), IpcErrorKind::StaleStash);
    }
    assert_eq!(at.oids(), seen);
    assert_eq!(at.refs(), "");
    let part = StashList {
        entries: list(&at.repo).unwrap().entries,
        truncated: true,
    };
    let error = refuse_another_list(&part, &seen).unwrap_err();
    assert!(error.contains("as a whole"), "{error:?}");
}

/// Somebody else stashes while the gate is still thinking.
#[test]
fn a_stash_made_after_the_backup_is_not_lost() {
    let at = Fixture::new(&["one"]);
    let error = clear_with(&at.repo, &at.oids(), &mut |argv| {
        if argv.full()[1..3] == ["update-ref", "--no-deref"] {
            at.stash_in(&at.linked, "late");
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(error.kind(), IpcErrorKind::StaleStash);
    let left = at.on_the_list();
    assert_eq!(left.len(), 2);
    assert!(left[0].1.ends_with("late"));
}

/// The line that deletes the list as `at` shows it now.
fn clearing(at: &Fixture) -> HostCommand {
    HostCommand::git(["update-ref", "--no-deref", "-d", "refs/stash"]).oid(&at.oids()[0])
}

/// Somebody else stashes after the list was compared for the last time.
#[test]
fn git_itself_refuses_when_another_stash_is_on_top() {
    let at = Fixture::new(&["one", "two"]);
    let (seen, clear) = (at.oids(), clearing(&at));
    at.stash_in(&at.linked, "late");
    let with_it = at.on_the_list();
    assert_eq!(with_it.len(), 3);
    let error = delete_list(at.main.path(), &clear, &seen).unwrap_err();
    assert_eq!(error.kind(), IpcErrorKind::StaleStash);
    assert!(error.contains("nothing was cleared"), "{error:?}");
    assert_eq!(at.on_the_list(), with_it);

    // The same when the newest one went away.
    let (shown, clear) = (at.oids(), clearing(&at));
    git_in(at.main.path(), &["stash", "drop", "-q"]);
    let error = delete_list(at.main.path(), &clear, &shown).unwrap_err();
    assert_eq!(error.kind(), IpcErrorKind::StaleStash);
    assert_eq!(at.oids(), seen);

    // A failure that is not about the list keeps its own words.
    let lock = at.main.path().join(".git/refs/stash.lock");
    std::fs::write(&lock, "").unwrap();
    let error = delete_list(at.main.path(), &clearing(&at), &seen).unwrap_err();
    assert_ne!(error.kind(), IpcErrorKind::StaleStash);
    assert_eq!(at.oids(), seen);
}

/// Clearing deletes `refs/stash` itself and no branch.
#[test]
fn the_branch_behind_a_list_is_not_deleted_with_it() {
    let at = Fixture::new(&["one"]);
    let (seen, clear) = (at.oids(), clearing(&at));
    git_in(at.main.path(), &["branch", "keep", &seen[0]]);
    git_in(
        at.main.path(),
        &["symbolic-ref", "refs/stash", "refs/heads/keep"],
    );
    delete_list(at.main.path(), &clear, &seen).unwrap();
    let left = git_stdout(
        at.main.path(),
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/stash",
            "refs/heads/keep",
        ],
    );
    assert_eq!(left.trim(), format!("refs/heads/keep {}", seen[0]));
}

/// A stash further down goes away: before the last comparison that is another
/// list, after it the backup still has every stash.
#[test]
fn a_dropped_stash_further_down_is_in_the_backup() {
    let at = Fixture::new(&THREE);
    let before = at.on_the_list();
    let drop_oldest = || git_in(at.main.path(), &["stash", "drop", "-q", "stash@{2}"]);
    let error = clear_with(&at.repo, &at.oids(), &mut |argv| {
        if argv.full()[1..3] == ["update-ref", "--no-deref"] {
            drop_oldest();
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(error.kind(), IpcErrorKind::StaleStash);
    assert_eq!(at.on_the_list(), before[..2].to_vec());

    let backup = backups(&at.repo).unwrap().backups.remove(0);
    assert_eq!((backup.count, backup.missing), (3, 1));
    delete_list(at.main.path(), &clearing(&at), &at.oids()).unwrap();
    assert!(at.on_the_list().is_empty());
    bring_back_with(&at.repo, &backup.reference, &mut |_| Ok(())).unwrap();
    assert_eq!(at.on_the_list(), before);
}

/// The ref may be packed, and any worktree may ask.
#[test]
fn a_packed_list_is_cleared_from_a_linked_worktree() {
    let at = Fixture::new(&["one", "two"]);
    let before = at.on_the_list();
    git_in(at.main.path(), &["pack-refs", "--all"]);
    assert!(!at.main.path().join(".git/refs/stash").exists());
    let (_, cleared) = clear_with(&at.linked, &at.oids(), &mut |_| Ok(())).unwrap();
    assert_eq!(cleared.count, 2);
    assert!(at.on_the_list().is_empty());
    assert!(list(&at.linked).unwrap().entries.is_empty());

    // Its log went with it: a new stash is the only one.
    at.stash_in(&at.repo, "new");
    assert_eq!(at.oids().len(), 1);
    git_in(at.main.path(), &["stash", "drop", "-q"]);
    bring_back_with(&at.linked, &cleared.backup, &mut |_| Ok(())).unwrap();
    assert_eq!(at.on_the_list(), before);
}

#[test]
fn without_a_backup_nothing_is_cleared() {
    let at = Fixture::new(&["one", "two"]);
    let seen = at.oids();
    // Refused by the gate at each line in turn.
    for refused_at in 1..=4 {
        let mut asked = 0;
        let error = clear_with(&at.repo, &seen, &mut |_| {
            asked += 1;
            if asked == refused_at {
                Err("no".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(error.contains("no"), "{error:?}");
        assert_eq!(at.oids(), seen);
        assert_eq!(at.refs().is_empty(), refused_at < 4);
    }
    // Git makes no commit without a name.
    git_in(at.main.path(), &["config", "user.name", ""]);
    let error = clear_with(&at.repo, &seen, &mut |_| Ok(())).unwrap_err();
    assert!(error.contains("Nothing was cleared"), "{error:?}");
    assert_eq!(at.oids(), seen);
}

#[test]
fn bringing_back_goes_on_where_it_stopped() {
    let at = Fixture::new(&["one", "two"]);
    let before = at.on_the_list();
    let backup = at.clear().backup;
    let mut asked = 0;
    let error = bring_back_with(&at.repo, &backup, &mut |_| {
        asked += 1;
        if asked == 2 {
            Err("no".into())
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    assert!(
        error.contains("1 of 2") && error.contains(&backup),
        "{error:?}"
    );
    assert_eq!(at.on_the_list(), before[1..].to_vec());
    let (_, back) = bring_back_with(&at.repo, &backup, &mut |_| Ok(())).unwrap();
    assert_eq!(back.count, 1);
    assert_eq!(at.on_the_list(), before);
    let error = bring_back_with(&at.repo, &backup, &mut |_| Ok(())).unwrap_err();
    assert_eq!(error.kind(), IpcErrorKind::StaleStash);
}

/// Only what such a chain holds is put on the list.
#[test]
fn only_a_backup_of_the_list_is_brought_back() {
    let at = Fixture::new(&["one"]);
    let stash = at.oids()[0].clone();
    let head = git_stdout(at.main.path(), &["rev-parse", "HEAD"]);
    let other = format!("{BACKUPS}1-abc");
    git_in(at.main.path(), &["update-ref", &other, head.trim()]);
    git_in(at.main.path(), &["branch", "mine", &stash]);
    let odd = format!("{BACKUPS}../../heads/mine");
    for reference in [other.as_str(), "refs/heads/mine", &odd, "HEAD", BACKUPS] {
        bring_back_with(&at.repo, reference, &mut |_| -> Result<(), CommandError> {
            panic!("asked the gate about {reference}")
        })
        .unwrap_err();
    }
    let known = backups(&at.repo).unwrap().backups;
    assert_eq!(known.len(), 1);
    assert!(known[0].problem.is_some() && known[0].missing == 0);
    assert_eq!(at.oids(), [stash]);
}

#[test]
fn only_names_waylode_gives_are_listed() {
    let at = Fixture::new(&["one"]);
    let backup = at.clear().backup;
    let names = [
        "9;id", "9$(id)", "9`id`", "9|id", "9>x", "9&id", "9'x", "9\"x", "9(x)", "9#x", "9g",
        "9/1-abc", "9\u{e9}",
    ];
    // More of them than are shown, and all of them sort before the backup.
    assert!(names.len() > MAX_SHOWN);
    // Written into packed-refs, since Windows takes some of them for no file.
    let git_dir = at.main.path().join(".git");
    let id = git_stdout(at.main.path(), &["rev-parse", &backup]);
    git_in(at.main.path(), &["pack-refs", "--all"]);
    let packed = std::fs::read_to_string(git_dir.join("packed-refs")).unwrap();
    let mut refs: Vec<String> = packed
        .lines()
        .filter(|line| !line.starts_with(['#', '^']))
        .map(str::to_owned)
        .collect();
    refs.extend(names.map(|name| format!("{} {BACKUPS}{name}", id.trim())));
    refs.sort_by(|a, b| {
        a.split_once(' ')
            .unwrap()
            .1
            .cmp(b.split_once(' ').unwrap().1)
    });
    std::fs::write(git_dir.join("packed-refs"), refs.join("\n") + "\n").unwrap();
    assert_eq!(at.refs().lines().count(), names.len() + 1);
    for name in names {
        let planted = format!("{BACKUPS}{name}");
        bring_back_with(&at.repo, &planted, &mut |_| -> Result<(), CommandError> {
            panic!("asked the gate about {planted}")
        })
        .unwrap_err();
    }
    let known = backups(&at.repo).unwrap();
    let shown: Vec<&str> = known.backups.iter().map(|b| b.reference.as_str()).collect();
    assert_eq!(shown, [backup.as_str()]);
    assert!(!known.truncated);
}

/// Neither the branch it points at nor the pointer changes.
#[test]
fn a_list_that_points_at_a_branch_is_left_alone() {
    let at = Fixture::new(&["one", "two"]);
    let before = at.on_the_list();
    let backup = at.clear().backup;
    git_in(at.main.path(), &["branch", "keep"]);
    let branches = || git_stdout(at.main.path(), &["for-each-ref", "refs/heads"]);
    let kept = branches();
    for target in ["refs/heads/keep", "refs/heads/not-there"] {
        git_in(at.main.path(), &["symbolic-ref", "refs/stash", target]);
        let error = bring_back_with(&at.repo, &backup, &mut |_| Ok(())).unwrap_err();
        assert!(error.contains(target), "{error:?}");
        let error = clear_with(&at.repo, &[], &mut |_| -> Result<(), CommandError> {
            panic!("asked the gate about a list at {target}")
        })
        .unwrap_err();
        assert!(error.contains(target), "{error:?}");
        assert_eq!(branches(), kept);
    }

    // What the refusal says to do.
    git_in(at.main.path(), &["symbolic-ref", "--delete", "refs/stash"]);
    assert_eq!(branches(), kept);
    bring_back_with(&at.repo, &backup, &mut |_| Ok(())).unwrap();
    assert_eq!(at.on_the_list(), before);
}

#[test]
fn a_chain_without_its_end_is_not_a_backup() {
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let whole = format!("{b} {a}\0two\0{b}\0one\0{a} {a} {a}\0history\0");
    let saved = parse_backup(&whole).unwrap();
    let subjects: Vec<&str> = saved.iter().map(|s| s.subject.as_str()).collect();
    assert_eq!(subjects, ["two", "one"]);
    for broken in [
        String::new(),
        format!("{b} {a}\0two\0"),
        a.clone(),
        "\0root\0".to_owned(),
        "abc\0short\0".to_owned(),
        format!("{a} {a} {a}\0octopus\0"),
    ] {
        assert_eq!(parse_backup(&broken), None, "{broken:?}");
    }
}
