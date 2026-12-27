// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The pairwise merge read against real worktrees: two lanes' committed edits
//! to the same lines conflict (one lane detached), disjoint edits are clean,
//! the object database is untouched, and nothing that did not run reads clean.

use super::*;
use crate::test_support::{git_in, repo_with_worktrees, write};
use std::path::{Path, PathBuf};

/// Commits `file` with `content` in `dir`.
fn commit_file(dir: &Path, file: &str, content: &str) {
    write(dir, file, content);
    git_in(dir, &["add", "-A"]);
    git_in(dir, &["commit", "-q", "-m", file]);
}

/// Every file under `<repo>/.git/objects` with its size and bytes, in path
/// order.
fn object_store(repo: &Path) -> Vec<(String, u64, Vec<u8>)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                out.push((name, bytes.len() as u64, bytes));
            }
        }
    }
    let root = repo.join(".git").join("objects");
    let mut out = Vec::new();
    walk(&root, &root, &mut out);
    out.sort();
    out
}

fn find<'a>(read: &'a MergeConflicts, a: &Path, b: &Path) -> &'a PairVerdict {
    let is = |path: &str, dir: &Path| crate::insights::same_path(path, dir);
    read.items
        .iter()
        .find(|p| (is(&p.a_path, a) && is(&p.b_path, b)) || (is(&p.a_path, b) && is(&p.b_path, a)))
        .unwrap_or_else(|| panic!("no pair for {a:?} and {b:?} in {read:?}"))
}

fn lanes(count: usize) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>) {
    let (main, parent, linked) = repo_with_worktrees(count);
    (main, parent, linked)
}

#[test]
fn the_same_lines_edited_in_two_lanes_conflict_and_disjoint_edits_are_clean() {
    let (main, _parent, linked) = lanes(3);
    let root = main.path().canonicalize().unwrap();
    // Lane 0 stays on its branch; lane 1 is detached. Both change the one line
    // of `seed.txt`, differently. Lane 2 adds a file of its own.
    commit_file(&linked[0], "seed.txt", "from lane 0");
    git_in(&linked[1], &["switch", "-q", "--detach"]);
    commit_file(&linked[1], "seed.txt", "from lane 1");
    commit_file(&linked[2], "elsewhere.txt", "lane 2");
    let before = object_store(&root);
    assert!(!before.is_empty());

    let read = merge_conflicts(root.to_str().unwrap());

    assert!(read.ok, "{read:?}");
    assert!(!read.truncated);
    // The main checkout and three lanes: six pairs total, all on distinct HEADs.
    // Only (lane 0, lane 1) overlap on `seed.txt`; the other five pairs are
    // proven path-disjoint relative to `main` and skipped before ODB merge-tree.
    assert_eq!(read.worktrees, 4);
    assert_eq!(read.pairs_total, 6, "{read:?}");
    assert_eq!(read.pairs_checked, 1, "{read:?}");
    assert_eq!(read.disjoint_skipped, 5, "{read:?}");
    let conflicted = find(&read, &linked[0], &linked[1]);
    assert_eq!(
        conflicted.verdict,
        MergeCandidate::Conflict {
            paths: vec!["seed.txt".to_string()],
            paths_total: 1
        },
        "{conflicted:?}"
    );
    // Lane 1 is detached and is still compared.
    assert_eq!(read.conflict, 1, "{read:?}");
    assert_eq!(read.clean + read.conflict + read.unknown, 1);
    assert_eq!(read.unknown, 0, "{read:?}");
    assert!(
        object_store(&root) == before,
        "the repository's object store changed"
    );
}

#[test]
fn a_pair_cap_makes_the_answer_a_floor_and_says_so() {
    let (main, _parent, linked) = lanes(3);
    let root = main.path().canonicalize().unwrap();
    // All three linked lanes modify `seed.txt`, producing 3 overlapping
    // candidate pairs so a cap of 2 truncates the candidate set.
    for (n, lane) in linked.iter().enumerate() {
        commit_file(lane, "seed.txt", &format!("work from lane {n}"));
    }

    let read = merge_conflicts_within(root.to_str().unwrap(), 2, Duration::from_secs(120));

    assert!(!read.ok, "{read:?}");
    assert!(read.truncated);
    assert_eq!(read.pairs_total, 6);
    assert_eq!(read.disjoint_skipped, 3);
    assert_eq!(read.pairs_checked, 2);
    assert_eq!(read.items.len(), 2);
    assert!(read.error.contains("cap of 2"), "{}", read.error);
    // The floor never claims more than it merged.
    assert_eq!(read.clean + read.conflict + read.unknown, 2);
}

#[test]
fn a_deadline_that_has_passed_is_unknown_for_every_pair_never_clean() {
    let (main, _parent, linked) = lanes(2);
    let root = main.path().canonicalize().unwrap();
    commit_file(&linked[0], "a.txt", "a");
    commit_file(&linked[1], "b.txt", "b");

    let read = merge_conflicts_within(root.to_str().unwrap(), MAX_MERGE_PAIRS, Duration::ZERO);

    assert_eq!(read.pairs_checked, read.pairs_total, "{read:?}");
    assert!(read.pairs_total > 0);
    assert_eq!((read.clean, read.conflict), (0, 0), "{read:?}");
    assert_eq!(read.unknown, read.pairs_total);
    assert_eq!(read.not_tried, read.unknown, "no merge was begun");
    for pair in &read.items {
        assert!(
            matches!(&pair.verdict, MergeCandidate::Unknown { reason } if reason.contains("deadline")),
            "{pair:?}"
        );
    }
}

#[test]
fn a_git_failure_is_unknown_and_never_clean() {
    let (main, _parent, linked) = lanes(2);
    let root = main.path().canonicalize().unwrap();
    commit_file(&linked[0], "a.txt", "a");
    commit_file(&linked[1], "b.txt", "b");
    let path = root.to_str().unwrap().to_string();
    // The listing and the partial-clone check run, then every spawn is refused.
    let read = crate::engine::process::with_forced_spawn_failure(|| merge_conflicts(&path));
    assert_eq!(read.clean, 0, "{read:?}");
    assert!(!read.ok, "{read:?}");
}

#[test]
fn lanes_on_one_commit_need_no_merge_and_are_counted_apart() {
    let (main, _parent, _linked) = lanes(2);
    let root = main.path().canonicalize().unwrap();

    let read = merge_conflicts(root.to_str().unwrap());

    assert!(read.ok, "{read:?}");
    assert_eq!(read.worktrees, 3);
    assert_eq!(read.pairs_total, 0);
    assert_eq!(read.same_head_pairs, 3);
    assert!(read.items.is_empty());
}

#[test]
fn a_partial_clone_is_refused_once_for_the_whole_call() {
    let (main, _parent, linked) = lanes(2);
    let root = main.path().canonicalize().unwrap();
    commit_file(&linked[0], "a.txt", "a");
    git_in(&root, &["config", "remote.origin.url", "file:///nowhere"]);
    git_in(&root, &["config", "remote.origin.promisor", "true"]);

    let read = merge_conflicts(root.to_str().unwrap());

    assert!(!read.ok);
    assert!(read.error.contains("partial clone"), "{}", read.error);
    assert!(read.items.is_empty());
}

#[test]
fn a_path_that_is_not_a_repository_is_a_failed_read() {
    let dir = tempfile::tempdir().unwrap();
    let read = merge_conflicts(dir.path().to_str().unwrap());
    assert!(!read.ok);
    assert!(!read.error.is_empty());
    assert_eq!(read.pairs_checked, 0);
}

#[test]
fn lanes_that_move_on_keep_the_merges_already_worked_out() {
    let (main, _parent, linked) = lanes(7);
    let root = main.path().canonicalize().unwrap();
    for (n, lane) in linked.iter().enumerate() {
        commit_file(lane, "seed.txt", &format!("moved on, from lane {n}"));
    }
    let first = merge_conflicts(root.to_str().unwrap());
    assert!(first.ok, "{first:?}");
    assert_eq!((first.conflict, first.pairs_checked), (21, 21), "{first:?}");

    // Every HEAD is new, so no pair was asked about before; every collision is
    // the same as it was.
    for (n, lane) in linked.iter().enumerate() {
        commit_file(lane, &format!("own-{n}.txt"), "work of its own");
    }
    let path = root.to_str().unwrap();
    let second = crate::engine::process::with_forced_spawn_failure_of("merge-tree", || {
        merge_conflicts(path)
    });
    assert!(second.ok, "{second:?}");
    assert_eq!((second.conflict, second.pairs_checked), (21, 21));
    let paths = |read: &MergeConflicts| -> Vec<MergeCandidate> {
        read.items.iter().map(|item| item.verdict.clone()).collect()
    };
    assert_eq!(paths(&first), paths(&second));
}

#[test]
fn many_pairs_get_the_verdicts_one_merge_each_gives() {
    let (main, _parent, linked) = lanes(8);
    let root = main.path().canonicalize().unwrap();
    let text = |change: usize| -> String {
        (0..40)
            .map(|line| match line == change {
                true => format!("changed for {change}\n"),
                false => format!("line {line}\n"),
            })
            .collect()
    };
    commit_file(&root, "shared.txt", &text(99));
    for (n, lane) in linked.iter().enumerate() {
        git_in(lane, &["merge", "-q", "--ff-only", "main"]);
        // First, so that no two lanes make the same commit in the same second.
        commit_file(lane, &format!("own-{n}.txt"), "work of its own");
        // Four places, two lanes at each: the same edit twice merges, and
        // `seed.txt` is changed by three lanes in three ways.
        commit_file(lane, "shared.txt", &text((n / 2) * 9));
        if n < 3 {
            commit_file(lane, "seed.txt", &format!("many pairs, lane {n}"));
        }
    }
    let before = object_store(&root);
    let read = merge_conflicts(root.to_str().unwrap());
    assert!(object_store(&root) == before, "the object store changed");
    assert!(read.ok, "{read:?}");
    assert_eq!(read.pairs_checked, 28, "{read:?}");
    assert_eq!((read.clean, read.conflict), (25, 3), "{read:?}");
    // Each pair is listed with git's verdict, or not listed and clean to git.
    let heads: Vec<String> = linked
        .iter()
        .map(|lane| crate::test_support::git_stdout(lane, &["rev-parse", "HEAD"]))
        .map(|head| head.trim().to_string())
        .collect();
    for (at, a) in heads.iter().enumerate() {
        for b in &heads[at + 1..] {
            let deadline = Instant::now() + Duration::from_secs(60);
            let git = crate::engine::object_quarantine::merge_tree_candidate(&root, a, b, deadline);
            let listed = read
                .items
                .iter()
                .find(|item| item.a_head == *a && item.b_head == *b)
                .map(|item| &item.verdict);
            match listed {
                Some(verdict) => assert_eq!(*verdict, git),
                None => assert!(matches!(git, MergeCandidate::Clean { .. }), "{git:?}"),
            }
        }
    }
    assert_eq!(read.items.len(), 3, "only the conflicts are listed");
}

#[test]
fn merged_pull_requests_take_no_lane_and_the_newest_come_first() {
    let (main, _parent, _linked) = lanes(0);
    let root = main.path().canonicalize().unwrap();
    git_in(&root, &["update-ref", "refs/waylode/pr/9/head", "HEAD"]);
    for n in [1, 2] {
        git_in(&root, &["switch", "-q", "-c", &format!("pr-{n}"), "main"]);
        commit_file(&root, "seed.txt", &format!("pull request {n}"));
        let name = format!("refs/waylode/pr/{n}/head");
        git_in(&root, &["update-ref", &name, "HEAD"]);
    }
    git_in(&root, &["switch", "-q", "main"]);
    commit_file(&root, "main.txt", "main moves on");

    let read = merge_conflicts(root.to_str().unwrap());

    assert!(read.ok, "{read:?}");
    // `main`, 1 and 2. Number 9 is in `main` already.
    assert_eq!(read.worktrees, 3, "{read:?}");
    let [pair] = &read.items[..] else {
        panic!("one pair overlaps: {read:?}");
    };
    assert_eq!(pair.a_path, "refs/waylode/pr/2/head");
    assert_eq!(pair.b_path, "refs/waylode/pr/1/head");
}

#[test]
fn a_stream_that_is_refused_leaves_the_pairs_to_the_others() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (main, _parent, linked) = lanes(4);
    let root = main.path().canonicalize().unwrap();
    for (n, lane) in linked.iter().enumerate() {
        commit_file(lane, "seed.txt", &format!("refused stream, lane {n}"));
    }
    let heads: Vec<String> = linked
        .iter()
        .map(|lane| crate::test_support::git_stdout(lane, &["rev-parse", "HEAD"]))
        .map(|head| head.trim().to_string())
        .collect();
    let pairs: Vec<(&str, &str)> = heads
        .iter()
        .enumerate()
        .flat_map(|(i, a)| heads[i + 1..].iter().map(move |b| (&a[..], &b[..])))
        .collect();
    let all: Vec<usize> = (0..pairs.len()).collect();
    let deadline = Instant::now() + Duration::from_secs(120);
    let asked = AtomicUsize::new(0);
    // All but one of the streams are refused, at once.
    let merged = merge_with_streams(&pairs, &all, deadline, &|| {
        if asked.fetch_add(1, Ordering::Relaxed) == 0 {
            ObjectQuarantine::open_stream(&root, deadline).map_err(|e| e.to_string())
        } else {
            Err("no slot".to_string())
        }
    });
    assert_eq!(merged.len(), 6);
    for verdict in &merged {
        assert!(
            matches!(verdict, MergeCandidate::Conflict { .. }),
            "{merged:?}"
        );
    }

    let none = merge_with_streams(&pairs, &all, deadline, &|| Err("no slot".to_string()));
    let refused = MergeCandidate::Unknown {
        reason: "no slot".to_string(),
    };
    assert_eq!(none, vec![refused; 6]);
}

/// A git before 2.49 gets a process for each merge, so the spawn gate refuses
/// the merge and not the stream.
#[cfg(unix)]
#[test]
fn a_merge_that_is_refused_does_not_spend_the_other_pairs() {
    let (main, _parent, linked) = lanes(2);
    let root = main.path().canonicalize().unwrap();
    let heads: Vec<String> = linked
        .iter()
        .enumerate()
        .map(|(n, lane)| {
            commit_file(lane, "seed.txt", &format!("refused merge, lane {n}"));
            crate::test_support::git_stdout(lane, &["rev-parse", "HEAD"])
                .trim()
                .to_string()
        })
        .collect();
    // One pair for each worker, then pairs that say so if anyone gets to them.
    let mut pairs = vec![(&heads[0][..], &heads[1][..]); MERGE_STREAMS];
    pairs.resize(40, ("not a commit", "nor this"));
    let all: Vec<usize> = (0..pairs.len()).collect();
    let deadline = Instant::now() + Duration::from_secs(120);
    let merged = crate::engine::process::with_forced_deferral(|| {
        merge_with_streams(&pairs, &all, deadline, &|| {
            crate::engine::git_cli::with_git_that_holds_merge_answers(|| {
                ObjectQuarantine::open_stream(&root, deadline).map_err(|e| e.to_string())
            })
        })
    });
    assert_eq!(merged.len(), 40);
    for verdict in &merged {
        assert!(
            matches!(verdict, MergeCandidate::Unknown { reason }
                if crate::engine::process::is_deferred_under_load(reason)),
            "{verdict:?}"
        );
    }
}

#[test]
fn a_changed_merge_attribute_is_not_answered_from_memory() {
    let (main, _parent, linked) = lanes(2);
    let root = main.path().canonicalize().unwrap();
    commit_file(&linked[0], "seed.txt", "attributes, lane 0\n");
    commit_file(&linked[1], "seed.txt", "attributes, lane 1\n");
    let path = root.to_str().unwrap();
    let before = merge_conflicts(path);
    assert_eq!((before.conflict, before.clean), (1, 0), "{before:?}");

    let info = root.join(".git").join("info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("attributes"), "seed.txt merge=union\n").unwrap();
    let after = merge_conflicts(path);
    assert_eq!((after.conflict, after.clean), (0, 1), "{after:?}");

    std::fs::remove_file(info.join("attributes")).unwrap();
    assert_eq!(merge_conflicts(path).conflict, 1);

    // One that was never added to the repository.
    let beside = root.join(".gitattributes");
    std::fs::write(&beside, "seed.txt merge=union\n").unwrap();
    assert_eq!(merge_conflicts(path).clean, 1, "an untracked file");

    // A pattern that fits the name in another case only.
    std::fs::write(&beside, "SEED.TXT merge=union\n").unwrap();
    git_in(&root, &["config", "core.ignorecase", "false"]);
    assert_eq!(merge_conflicts(path).conflict, 1, "case counts");
    git_in(&root, &["config", "core.ignorecase", "true"]);
    assert_eq!(merge_conflicts(path).clean, 1, "case does not count");

    // The user's own, by a path that starts at the repository.
    std::fs::remove_file(&beside).unwrap();
    std::fs::write(root.join("mine"), "seed.txt merge=union\n").unwrap();
    git_in(&root, &["config", "core.attributesFile", "mine"]);
    assert_eq!(merge_conflicts(path).clean, 1, "a relative path");
    std::fs::write(root.join("mine"), "").unwrap();
    assert_eq!(merge_conflicts(path).conflict, 1, "a relative path");

    // Attributes that come from a tree.
    std::fs::write(&beside, "seed.txt merge=union\n").unwrap();
    git_in(&root, &["add", ".gitattributes"]);
    let tree = crate::test_support::git_stdout(&root, &["write-tree"]);
    git_in(&root, &["reset", "-q"]);
    std::fs::remove_file(&beside).unwrap();
    assert_eq!(merge_conflicts(path).conflict, 1);
    git_in(&root, &["config", "attr.tree", tree.trim()]);
    let said = crate::test_support::git_stdout(&root, &["check-attr", "merge", "seed.txt"]);
    if said.trim().ends_with("union") {
        assert_eq!(merge_conflicts(path).clean, 1, "a tree of attributes");
    }
}

#[test]
fn what_a_merge_driver_said_is_not_remembered() {
    let (main, _parent, linked) = lanes(2);
    let root = main.path().canonicalize().unwrap();
    commit_file(&linked[0], "seed.txt", "driver, lane 0\n");
    commit_file(&linked[1], "seed.txt", "driver, lane 1\n");
    let program = root.join(".git").join("driver.sh");
    std::fs::write(&program, "exit 1\n").unwrap();
    let command = format!("sh '{}'", program.display());
    git_in(&root, &["config", "merge.program.driver", &command]);
    let info = root.join(".git").join("info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("attributes"), "seed.txt merge=program\n").unwrap();

    let path = root.to_str().unwrap();
    assert_eq!(merge_conflicts(path).conflict, 1);
    std::fs::write(&program, "exit 0\n").unwrap();
    assert_eq!(merge_conflicts(path).clean, 1);
}

/// Git names other paths for this pair when its sides are turned round.
#[test]
fn a_pair_turned_round_is_another_question() {
    let main = crate::test_support::git_repo();
    let root = main.path().canonicalize().unwrap();
    let text: String = (0..20).map(|line| format!("s line {line}\n")).collect();
    let commit = |files: &[(&str, &str)]| -> String {
        git_in(&root, &["rm", "-rqf", "--ignore-unmatch", "."]);
        for (path, content) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-qm", "turned round"]);
        let head = crate::test_support::git_stdout(&root, &["rev-parse", "HEAD"]);
        head.trim().to_string()
    };
    let base = commit(&[("c/s/z", &text), ("keep", "k\n")]);
    let a = commit(&[("c/s/s/z", &text), ("c/s/new", "new\n"), ("keep", "k\n")]);
    git_in(&root, &["checkout", "-q", "--detach", &base]);
    let b = commit(&[("c/z", &text), ("keep", "k\n")]);

    let deadline = Instant::now() + Duration::from_secs(120);
    let git = |a: &str, b: &str| {
        crate::engine::object_quarantine::merge_tree_candidate(&root, a, b, deadline)
    };
    let (one, other) = (git(&a, &b), git(&b, &a));
    assert_ne!(one, other, "the order no longer matters to git");
    for _ in 0..2 {
        assert_eq!(
            verdicts(&root, &[(&a, &b)], deadline),
            std::slice::from_ref(&one)
        );
        assert_eq!(
            verdicts(&root, &[(&b, &a)], deadline),
            std::slice::from_ref(&other)
        );
    }
}

#[test]
fn a_merge_beside_submodules_or_programs_is_not_kept() {
    let main = crate::test_support::git_repo();
    let root = main.path().canonicalize().unwrap();
    let commit = |path: &str, content: &str| -> String {
        std::fs::write(root.join(path), content).unwrap();
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-qm", path]);
        let head = crate::test_support::git_stdout(&root, &["rev-parse", "HEAD"]);
        head.trim().to_string()
    };
    let plain = commit("plain", "p\n");
    // As `git add` records a repository inside this one: with no `.gitmodules`.
    let entry = format!("160000,{plain},deep/down/sub");
    git_in(&root, &["update-index", "--add", "--cacheinfo", &entry]);
    git_in(&root, &["commit", "-qm", "a submodule"]);
    let with = crate::test_support::git_stdout(&root, &["rev-parse", "HEAD"]);
    let with = with.trim();
    let deadline = Instant::now() + Duration::from_secs(60);
    let settings = merge_settings(&root, deadline).expect("settings");
    assert!(settings.keeps_whole_merge((&plain, &plain)));
    assert!(!settings.keeps_whole_merge((&plain, with)));
    assert!(!settings.keeps_whole_merge((with, &plain)));
    assert!(!settings.keeps_whole_merge((&plain, "not a commit")));

    git_in(&root, &["config", "merge.renormalize", "true"]);
    let settings = merge_settings(&root, deadline).expect("settings");
    assert!(!settings.keeps_whole_merge((&plain, &plain)));
    git_in(&root, &["config", "merge.renormalize", "false"]);
    let settings = merge_settings(&root, deadline).expect("settings");
    assert!(settings.keeps_whole_merge((&plain, &plain)));

    git_in(&root, &["config", "merge.program.driver", "true"]);
    let settings = merge_settings(&root, deadline).expect("settings");
    assert!(!settings.keeps_whole_merge((&plain, &plain)));
}
