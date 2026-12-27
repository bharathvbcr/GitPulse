// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! File history read from real temporary repositories.

use super::*;
use crate::engine::budget;
use crate::engine::git_cli::git_with_stdin;
use crate::procguard::LockedSpawn;
use crate::test_support::{pinned_git_command, trust_repo};
use std::cell::Cell;

struct Repo {
    dir: tempfile::TempDir,
    clock: Cell<i64>,
}

impl Repo {
    fn new() -> Self {
        let repo = Self {
            dir: tempfile::tempdir().unwrap(),
            clock: Cell::new(1_700_000_000),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.name", "Ada Example"]);
        repo.git(&["config", "user.email", "ada@example.com"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        // Windows cannot prove who owns a repository, so there an unapproved one is refused.
        trust_repo(repo.dir.path());
        repo
    }

    fn path(&self) -> &str {
        self.dir.path().to_str().unwrap()
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        let date = format!("@{} +0000", self.clock.get());
        pinned_git_command()
            .args(args)
            .current_dir(self.dir.path())
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output_locked()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.clock.set(self.clock.get() + 100);
        self.git(&["add", "-A"]);
        self.git(&[
            "commit",
            "-q",
            "--allow-empty",
            "--allow-empty-message",
            "-m",
            message,
        ]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn merge(&self, message: &str, branch: &str) {
        self.clock.set(self.clock.get() + 100);
        self.git(&["merge", "-q", "--no-ff", "-m", message, branch]);
    }

    fn page(&self, path: &str, limit: u32, skip: u32) -> FileHistoryPage {
        get_file_history(self.path(), path, None, Some(limit), Some(skip)).unwrap()
    }

    fn all(&self, path: &str) -> FileHistoryPage {
        self.page(path, MAX_LIMIT, 0)
    }
}

/// `count` numbered lines, with some of them replaced.
fn lines(count: usize, edits: &[(usize, &str)]) -> String {
    (1..=count)
        .map(|n| match edits.iter().find(|(at, _)| *at == n) {
            Some((_, text)) => format!("{text}\n"),
            None => format!("line {n}\n"),
        })
        .collect()
}

fn summaries(page: &FileHistoryPage) -> Vec<&str> {
    page.entries.iter().map(|e| e.summary.as_str()).collect()
}

fn changes(page: &FileHistoryPage) -> Vec<(&str, &str)> {
    page.entries
        .iter()
        .map(|e| (e.summary.as_str(), e.change.as_str()))
        .collect()
}

/// add, edit, rename, edit, with unrelated commits between each.
fn renamed_repo() -> Repo {
    let repo = Repo::new();
    repo.write("old.txt", lines(30, &[]));
    repo.commit("add");
    repo.write("noise", "1");
    repo.commit("noise 1");
    repo.write("old.txt", lines(30, &[(3, "three")]));
    repo.commit("edit old");
    repo.write("noise", "2");
    repo.commit("noise 2");
    std::fs::create_dir(repo.dir.path().join("src")).unwrap();
    repo.git(&["mv", "old.txt", "src/new.txt"]);
    repo.write("src/new.txt", lines(31, &[(3, "three")]));
    repo.commit("rename");
    repo.write("noise", "3");
    repo.commit("noise 3");
    repo.write("src/new.txt", lines(31, &[(3, "three"), (4, "four")]));
    repo.commit("edit new");
    repo
}

#[test]
fn every_field_is_reported_and_a_rename_is_crossed() {
    let repo = renamed_repo();
    let page = repo.all("src/new.txt");
    assert_eq!(
        changes(&page),
        [
            ("edit new", "modified"),
            ("rename", "renamed"),
            ("edit old", "modified"),
            ("add", "added"),
        ]
    );
    let rename = &page.entries[1];
    assert_eq!(rename.path, "src/new.txt");
    assert_eq!(rename.previous_path.as_deref(), Some("old.txt"));
    assert_eq!((rename.additions, rename.deletions), (Some(1), Some(0)));
    assert_eq!(rename.author, "Ada Example");
    assert_eq!(rename.timestamp, 1_700_000_500);
    assert_eq!(rename.commit_id, repo.git(&["rev-parse", "HEAD~2"]));
    let first = &page.entries[3];
    assert_eq!(
        (first.path.as_str(), &first.previous_path),
        ("old.txt", &None)
    );
    assert_eq!((first.additions, first.deletions), (Some(30), Some(0)));
    assert_eq!(page.revision, Some(repo.git(&["rev-parse", "HEAD"])));
    assert!(!page.has_more && !page.shallow);
}

/// The pages git's own `--skip` gets wrong here: skipping two repeated the
/// second commit, and skipping three found nothing.
#[test]
fn pages_of_every_size_join_into_the_whole_list() {
    let repo = renamed_repo();
    let whole = repo.all("src/new.txt").entries;
    assert_eq!(whole.len(), 4);
    for limit in 1..=5_u32 {
        let mut joined = Vec::new();
        loop {
            let page = repo.page("src/new.txt", limit, joined.len() as u32);
            assert!(page.entries.len() <= limit as usize);
            joined.extend(page.entries);
            assert_eq!(page.has_more, joined.len() < whole.len(), "limit {limit}");
            if !page.has_more {
                break;
            }
        }
        assert_eq!(joined, whole, "limit {limit}");
    }
    let past = repo.page("src/new.txt", 5, 40);
    assert!(past.entries.is_empty() && !past.has_more);
    let far = repo.page("src/new.txt", 5, u32::MAX);
    assert!(far.entries.is_empty() && !far.has_more);
}

#[test]
fn a_page_is_clamped_and_says_there_is_more() {
    let repo = Repo::new();
    for n in 0..=MAX_LIMIT {
        repo.write("f", n.to_string());
        repo.commit(&n.to_string());
    }
    for (limit, expected) in [
        (Some(u32::MAX), MAX_LIMIT),
        (None, DEFAULT_LIMIT),
        (Some(0), 1),
    ] {
        let page = get_file_history(repo.path(), "f", None, limit, None).unwrap();
        assert_eq!(page.entries.len(), expected as usize, "{limit:?}");
        assert!(page.has_more, "{limit:?}");
    }
    let end = repo.page("f", 10, MAX_LIMIT);
    assert_eq!(changes(&end), [("0", "added")]);
    assert!(!end.has_more);
}

#[test]
fn a_page_continued_from_its_revision_ignores_newer_commits() {
    let repo = renamed_repo();
    let first = repo.page("src/new.txt", 2, 0);
    repo.write("src/new.txt", "rewritten\n");
    repo.commit("arrived in between");
    let next = get_file_history(
        repo.path(),
        "src/new.txt",
        first.revision.as_deref(),
        Some(2),
        Some(2),
    )
    .unwrap();
    assert_eq!(summaries(&next), ["edit old", "add"]);
}

#[test]
fn history_starts_at_the_revision_asked_for() {
    let repo = renamed_repo();
    let at = |path, revision| get_file_history(repo.path(), path, Some(revision), None, None);
    assert_eq!(
        summaries(&at("old.txt", "HEAD~3").unwrap()),
        ["edit old", "add"]
    );
    assert_eq!(summaries(&at("src/new.txt", "main").unwrap()).len(), 4);
    // The file had another name then.
    assert!(at("src/new.txt", "HEAD~3").unwrap().entries.is_empty());
    for bad in ["nope", "--all", "a..b", "HEAD:old.txt", ""] {
        assert!(at("old.txt", bad).is_err(), "{bad:?}");
    }
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let error = at("old.txt", &tree).unwrap_err();
    assert!(error.contains("could not be read as a commit"), "{error:?}");
}

#[cfg(unix)]
#[test]
fn awkward_names_are_literal_paths() {
    let repo = Repo::new();
    let names = [
        "with space.txt",
        "quote\"s'.txt",
        "naïve 日本.txt",
        "a*[b]?.txt",
        "-dash.txt",
        ":(glob)x.txt",
        "tab\tand\nline.txt",
        "back\\slash.txt",
    ];
    // What the glob would also match if it were one.
    repo.write("abb1.txt", "decoy\n");
    repo.commit("decoy");
    for name in names {
        repo.write(name, format!("{name}\n"));
        repo.commit(&format!("add {name}").replace(['\n', '\t'], " "));
        repo.write(name, format!("{name}\nmore\n"));
        repo.commit("edit");
    }
    for name in names {
        let page = repo.all(name);
        assert_eq!(page.entries.len(), 2, "{name:?}");
        assert!(page.entries.iter().all(|entry| entry.path == name));
        assert_eq!(page.entries[0].additions, Some(1), "{name:?}");
        assert_eq!(page.entries[1].change, "added", "{name:?}");
    }
    // And across a rename between two of them.
    repo.git(&["mv", "--", "-dash.txt", "to [x].txt"]);
    repo.commit("rename");
    let page = repo.all("to [x].txt");
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].previous_path.as_deref(), Some("-dash.txt"));
}

#[test]
fn a_path_is_read_as_git_spells_it() {
    let repo = renamed_repo();
    assert_eq!(repo.all("./src//new.txt").entries.len(), 4);
    for bad in ["", ".", "../x", "/etc/passwd", ".git/config", "a\0b"] {
        assert!(
            get_file_history(repo.path(), bad, None, None, None).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn only_a_merge_unlike_every_parent_is_listed() {
    let repo = Repo::new();
    repo.write("f", lines(40, &[]));
    repo.commit("add");
    // One side only.
    repo.git(&["checkout", "-q", "-b", "one"]);
    repo.write("f", lines(40, &[(1, "one")]));
    repo.commit("side edit");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("other", "x");
    repo.commit("other");
    repo.merge("merge one side", "one");
    // Both sides, no conflict.
    repo.git(&["checkout", "-q", "-b", "two"]);
    repo.write("f", lines(40, &[(1, "one"), (10, "ten")]));
    repo.commit("side ten");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("f", lines(40, &[(1, "one"), (30, "thirty")]));
    repo.commit("main thirty");
    repo.merge("merge both sides", "two");
    let page = repo.all("f");
    assert_eq!(
        changes(&page),
        [
            ("merge both sides", "modified"),
            ("main thirty", "modified"),
            ("side ten", "modified"),
            ("side edit", "modified"),
            ("add", "added"),
        ]
    );
    // Counted against the first parent.
    assert_eq!(
        (page.entries[0].additions, page.entries[0].deletions),
        (Some(1), Some(1))
    );
    // The same list plain `git log` gives.
    let git = repo.git(&["log", "--format=%s", "--", "f"]);
    assert_eq!(summaries(&page), git.lines().collect::<Vec<_>>());
    // Unlisted merges never shorten a page.
    let paged = repo.page("f", 4, 0);
    assert_eq!(paged.entries.len(), 4);
    assert!(paged.has_more);
}

#[test]
fn a_conflict_resolved_in_a_merge_is_listed() {
    let repo = Repo::new();
    repo.write("f", "base\n");
    repo.commit("add");
    repo.git(&["checkout", "-q", "-b", "side"]);
    repo.write("f", "side\n");
    repo.commit("side");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("f", "main\n");
    repo.commit("main");
    assert!(!repo.run(&["merge", "-q", "side"]).status.success());
    repo.write("f", "resolved\n");
    repo.commit("resolve");
    assert_eq!(
        summaries(&repo.all("f")),
        ["resolve", "main", "side", "add"]
    );
}

/// The branch's own commits, on both sides of the rename, are still found after
/// the merge that brought the new name in.
#[test]
fn a_rename_that_arrived_by_merge_is_followed() {
    let repo = Repo::new();
    repo.write("old", lines(40, &[]));
    repo.commit("add");
    repo.git(&["checkout", "-q", "-b", "side"]);
    repo.git(&["mv", "old", "new"]);
    repo.commit("side rename");
    repo.write("new", lines(40, &[(2, "two")]));
    repo.commit("side edit");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("other", "x");
    repo.commit("other");
    repo.merge("merge", "side");
    repo.write("new", lines(40, &[(2, "two"), (9, "nine")]));
    repo.commit("tip");
    assert_eq!(
        changes(&repo.all("new")),
        [
            ("tip", "modified"),
            ("side edit", "modified"),
            ("side rename", "renamed"),
            ("add", "added"),
        ]
    );
}

/// A listed merge that renames relative to its first parent names that parent's
/// path, and the walk goes on under the name git is following.
#[test]
fn a_listed_merge_that_renames_names_its_first_parents_path() {
    let repo = Repo::new();
    repo.write("old", lines(40, &[]));
    repo.commit("add");
    repo.git(&["checkout", "-q", "-b", "side"]);
    repo.git(&["mv", "old", "new"]);
    repo.commit("side rename");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("old", lines(40, &[(30, "thirty")]));
    repo.commit("main edit");
    repo.merge("merge", "side");
    let page = repo.all("new");
    assert_eq!(
        changes(&page)[..2],
        [("merge", "renamed"), ("side rename", "renamed")]
    );
    assert_eq!(page.entries[0].previous_path.as_deref(), Some("old"));
    assert_eq!(page.entries[0].path, "new");
    assert_eq!(page.entries.last().unwrap().change, "added");
    // Counted against the first parent, where only the name changed.
    assert_eq!(
        (page.entries[0].additions, page.entries[0].deletions),
        (Some(0), Some(0))
    );
    // Paged, the merge takes its place like any other commit.
    let joined: Vec<_> = (0..page.entries.len() as u32)
        .flat_map(|skip| repo.page("new", 1, skip).entries)
        .collect();
    assert_eq!(joined, page.entries);
    assert!(repo.page("new", 1, 0).has_more);
}

/// Several such merges in one history: each is settled on its own.
#[test]
fn merges_that_only_carry_a_rename_in_stay_out_beside_one_that_changes_it() {
    let repo = Repo::new();
    repo.write("old name", lines(40, &[]));
    repo.commit("add");
    repo.git(&["branch", "quiet"]);
    repo.git(&["branch", "busy"]);
    repo.git(&["mv", "old name", "new [x]"]);
    repo.commit("rename");
    // Brings the rename into a branch that left the file alone.
    repo.git(&["checkout", "-q", "quiet"]);
    repo.write("other", "x");
    repo.commit("other");
    repo.merge("carry", "main");
    // And into one that edited it under the old name.
    repo.git(&["checkout", "-q", "busy"]);
    repo.write("old name", lines(40, &[(30, "thirty")]));
    repo.commit("busy edit");
    repo.merge("combine", "quiet");
    let page = repo.all("new [x]");
    let git = repo.git(&["log", "--format=%s", "--", ":(literal)new [x]"]);
    assert_eq!(git.lines().collect::<Vec<_>>(), ["combine", "rename"]);
    assert_eq!(summaries(&page), ["combine", "rename", "add"]);
    assert_eq!(page.entries[0].previous_path.as_deref(), Some("old name"));
}

#[test]
fn a_binary_file_has_no_line_counts() {
    let repo = Repo::new();
    repo.write("b.bin", b"a\0b");
    repo.commit("add");
    repo.write("b.bin", b"a\0c");
    repo.commit("edit");
    repo.git(&["mv", "b.bin", "c.bin"]);
    repo.commit("rename");
    let page = repo.all("c.bin");
    assert_eq!(page.entries.len(), 3);
    for entry in &page.entries {
        assert_eq!(
            (entry.additions, entry.deletions),
            (None, None),
            "{entry:?}"
        );
    }
    assert_eq!(page.entries[0].change, "renamed");
}

#[test]
fn deleted_and_recreated_files_keep_their_history() {
    let repo = Repo::new();
    repo.write("f", "one\n");
    repo.write("keep", "k\n");
    repo.commit("add");
    repo.git(&["rm", "-q", "f"]);
    repo.commit("delete");
    repo.write("keep", "kk\n");
    repo.commit("later");
    let gone = repo.all("f");
    assert_eq!(changes(&gone), [("delete", "deleted"), ("add", "added")]);
    assert_eq!(
        (gone.entries[0].additions, gone.entries[0].deletions),
        (Some(0), Some(1))
    );
    repo.write("f", "something else entirely\n");
    repo.commit("again");
    assert_eq!(summaries(&repo.all("f")), ["again", "delete", "add"]);
}

#[test]
fn a_copy_is_followed_to_its_source() {
    let repo = Repo::new();
    repo.write("a", lines(30, &[]));
    repo.commit("add");
    repo.write("b", lines(30, &[]));
    repo.commit("copy");
    let page = repo.all("b");
    assert_eq!(changes(&page), [("copy", "copied"), ("add", "added")]);
    assert_eq!(page.entries[0].previous_path.as_deref(), Some("a"));
    assert_eq!(page.entries[1].path, "a");
}

#[cfg(unix)]
#[test]
fn mode_and_type_changes_are_listed() {
    let repo = Repo::new();
    repo.write("f", "one\n");
    repo.commit("add");
    repo.git(&["update-index", "--chmod=+x", "f"]);
    repo.git(&["commit", "-q", "-m", "mode"]);
    std::fs::remove_file(repo.dir.path().join("f")).unwrap();
    std::os::unix::fs::symlink("elsewhere", repo.dir.path().join("f")).unwrap();
    repo.commit("link");
    let page = repo.all("f");
    assert_eq!(
        changes(&page),
        [
            ("link", "type_changed"),
            ("mode", "modified"),
            ("add", "added")
        ]
    );
    assert_eq!(
        (page.entries[1].additions, page.entries[1].deletions),
        (Some(0), Some(0))
    );
}

#[test]
fn a_folder_is_an_error_but_a_file_that_replaced_one_is_not() {
    let repo = Repo::new();
    repo.write("dir/a", "1\n");
    repo.write("dir/b", "2\n");
    repo.commit("folder");
    let error = get_file_history(repo.path(), "dir", None, None, None).unwrap_err();
    assert!(error.contains("'dir' is a folder"), "{error:?}");
    repo.git(&["rm", "-rq", "dir"]);
    repo.write("dir", "now a file\n");
    repo.commit("file");
    assert_eq!(changes(&repo.all("dir")), [("file", "added")]);
}

#[test]
fn nothing_recorded_is_an_empty_page_and_not_an_error() {
    let repo = Repo::new();
    repo.write("f", "one\n");
    let unborn = repo.all("f");
    assert_eq!(unborn, FileHistoryPage::default());
    assert!(get_file_history(repo.path(), "f", Some("HEAD"), None, None).is_err());
    repo.commit("add");
    repo.write("untracked", "x\n");
    for path in ["untracked", "never/was"] {
        let page = repo.all(path);
        assert!(
            page.entries.is_empty() && !page.has_more && !page.shallow,
            "{path}"
        );
        assert!(page.revision.is_some());
    }
}

#[test]
fn a_damaged_head_and_a_missing_object_are_errors() {
    let repo = renamed_repo();
    let parent = repo.git(&["rev-parse", "HEAD~4"]);
    let object = repo
        .dir
        .path()
        .join(".git/objects")
        .join(&parent[..2])
        .join(&parent[2..]);
    std::fs::remove_file(object).unwrap();
    let error = get_file_history(repo.path(), "src/new.txt", None, None, None).unwrap_err();
    assert!(error.contains("File history unavailable"), "{error:?}");
    repo.write(".git/refs/heads/main", "garbage\n");
    assert!(get_file_history(repo.path(), "src/new.txt", None, None, None).is_err());
}

#[test]
fn a_shallow_clone_says_its_history_is_cut() {
    let origin = renamed_repo();
    origin.write("late", "x\n");
    origin.commit("add late");
    let clone = Repo {
        dir: tempfile::tempdir().unwrap(),
        clock: Cell::new(0),
    };
    let url = format!("file://{}", origin.path());
    clone.git(&["clone", "-q", "--depth", "2", &url, "."]);
    trust_repo(clone.dir.path());
    let page = clone.all("src/new.txt");
    assert_eq!(changes(&page), [("edit new", "added")]);
    assert!(page.shallow && !page.has_more);
    // Added inside what the clone holds: nothing is missing.
    let late = clone.all("late");
    assert_eq!(changes(&late), [("add late", "added")]);
    assert!(!late.shallow);
    // Deleted before the edge, or never there: this clone cannot tell.
    let unknown = clone.all("old.txt");
    assert!(unknown.entries.is_empty() && unknown.shallow);
}

/// Settings that change what `git log` prints must not reach the parser.
#[test]
fn a_repositorys_own_log_settings_change_nothing() {
    let repo = renamed_repo();
    let before = repo.all("src/new.txt");
    for (key, value) in [
        ("log.showRoot", "false"),
        ("log.showSignature", "true"),
        ("log.diffMerges", "first-parent"),
        ("log.decorate", "full"),
        ("log.date", "relative"),
        ("diff.renames", "false"),
        ("diff.relative", "true"),
        ("diff.noprefix", "true"),
        ("color.ui", "always"),
        ("format.pretty", "oneline"),
    ] {
        repo.git(&["config", key, value]);
    }
    // One of these names a program git could run, which a person approves.
    trust_repo(repo.dir.path());
    assert_eq!(repo.all("src/new.txt"), before);
}

#[test]
fn odd_commit_text_keeps_its_place() {
    let repo = Repo::new();
    repo.write("f", "1\n");
    repo.commit("");
    repo.write("f", "2\n");
    repo.commit(":100644 100644 a b M\tx 1\t2\tf \u{1} é");
    let page = repo.all("f");
    assert_eq!(
        summaries(&page),
        [":100644 100644 a b M\tx 1\t2\tf \u{1} é", ""]
    );
}

/// The stream may be cut anywhere: every split gives the same page.
#[test]
fn a_date_git_cannot_read_does_not_cost_the_other_commits() {
    let repo = Repo::new();
    repo.write("f", "1\n");
    let mut parent = repo.commit("first");
    let authors = [
        "a <a@b>",
        "a <a@b> -5 +0000",
        "a <a@b> 1700000000",
        "a <a@b> 99999999999999999999 +0000",
        "a <a@b> 9000000000000000 +0000",
    ];
    for (n, author) in authors.iter().enumerate() {
        repo.write("f", format!("{n} changed\n"));
        repo.git(&["add", "-A"]);
        let tree = repo.git(&["write-tree"]);
        let object = repo.dir.path().join(".git/odd-commit");
        std::fs::write(
            &object,
            format!(
                "tree {tree}\nparent {parent}\nauthor {author}\n\
                 committer a <a@b> {} +0000\n\nodd {n}\n",
                1_700_001_000 + n
            ),
        )
        .unwrap();
        let object = object.to_str().unwrap();
        parent = repo.git(&["hash-object", "-t", "commit", "-w", "--literally", object]);
        repo.git(&["update-ref", "HEAD", &parent]);
    }
    let page = repo.all("f");
    assert_eq!(
        summaries(&page),
        ["odd 4", "odd 3", "odd 2", "odd 1", "odd 0", "first"]
    );
    // Zero is what both editors show as an unknown date.
    let dates: Vec<i64> = page.entries.iter().map(|entry| entry.timestamp).collect();
    assert_eq!(dates[..5], [0; 5]);
    assert!(dates[5] > 0);
}

/// The followed log prints every merge, so a file with one old commit makes git
/// write far more than the page holds.
#[test]
fn merges_that_left_the_file_alone_do_not_use_up_the_read() {
    let repo = Repo::new();
    let subject = "m".repeat(64 * 1024);
    let mut import = String::from(
        "blob\nmark :1\ndata 2\nx\n\ncommit refs/heads/main\nmark :2\n\
         committer a <a@b> 1700000000 +0000\ndata 3\nadd\nM 100644 :1 f\n\n",
    );
    for mark in 3..300 {
        import.push_str(&format!(
            "commit refs/heads/main\nmark :{mark}\ncommitter a <a@b> {} +0000\n\
             data {}\n{subject}\nfrom :{}\nmerge :2\n\n",
            1_700_000_000 + mark,
            subject.len(),
            mark - 1
        ));
    }
    assert!(import.len() > budget::MAX_PULSE_BYTES);
    git_with_stdin(
        repo.dir.path(),
        &["fast-import", "--quiet"],
        import.as_bytes(),
    )
    .unwrap();
    let page = repo.all("f");
    assert_eq!(changes(&page), [("add", "added")]);
    assert!(!page.has_more);
}

#[test]
fn records_split_across_reads_parse_the_same() {
    let id = "a".repeat(40);
    let log = format!(
        "\u{1}{id}\0Ada\05\0merge\0\0\02\t0\tnew\0::100644 100644 100644 a b c MM\0new\0new\0new\0\
         \u{1}{id}\0Ada\04\0untouched merge\0\0\0\
         \u{1}{id}\0Ada\03\0rename\0\0\n:100644 100644 a b R097\0old\0new\01\t0\t\0old\0new\0\
         \u{1}{id}\0Ada\02\0add\0\0\n:000000 100644 0 a A\0old\0-\t-\told\0"
    );
    let read = |chunk: usize| {
        let mut reader = LogReader::new("new", 0, 10);
        for part in log.as_bytes().chunks(chunk) {
            reader.output(OutputStream::Stdout, part);
        }
        reader.finish();
        assert_eq!(reader.failure, None);
        reader.entries
    };
    let whole = read(log.len());
    assert_eq!(whole.len(), 3);
    assert_eq!(whole[0].additions, Some(2));
    assert_eq!((whole[2].path.as_str(), whole[2].additions), ("old", None));
    for chunk in 1..40 {
        assert_eq!(read(chunk), whole, "chunk {chunk}");
    }
    let mut cut = LogReader::new("new", 0, 10);
    cut.output(OutputStream::Stdout, &log.as_bytes()[..log.len() - 3]);
    cut.finish();
    assert!(cut.failure.is_some());
}

/// Prints the time of a first page and a whole history of the file named by
/// `FILE_HISTORY_BENCH=<repo>:<path>`.
#[test]
#[ignore = "a measurement on a repository named by the environment"]
fn time_a_long_lived_file() {
    let target = std::env::var("FILE_HISTORY_BENCH").expect("FILE_HISTORY_BENCH=<repo>:<path>");
    let (repo, path) = target.split_once(':').unwrap();
    for limit in [20, 50, MAX_LIMIT] {
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let page = get_file_history(repo, path, None, Some(limit), None).unwrap();
            println!(
                "{path} limit {limit}: {} commits, more {}, shallow {}, {:?}",
                page.entries.len(),
                page.has_more,
                page.shallow,
                started.elapsed()
            );
        }
    }
}
