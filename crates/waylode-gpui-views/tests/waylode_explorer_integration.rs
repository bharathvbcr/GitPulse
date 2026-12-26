// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`WaylodeExplorerBackend`] against real Git repositories.

/// The test home, set up before `main`: this crate links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use gpui::TestAppContext;
use tempfile::TempDir;
use waylode_explorer::formats::FilePreview;
use waylode_explorer::tree::FileStatus;
use waylode_gpui_views::explorer::backend::{
    AtHead, ExplorerBackend, FileChangeKind, FileContent, SaveError,
};
use waylode_gpui_views::explorer::{bind_keys, ExplorerView, WaylodeExplorerBackend};
use waylode_lib::repository_trust::{grant, inspect};

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

fn repository() -> (TempDir, WaylodeExplorerBackend) {
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path();
    git(repo, &["init", "-q"]);
    fs::create_dir(repo.join("src")).expect("mkdir");
    fs::write(repo.join("src/main.rs"), "fn main() {}\n").expect("write");
    fs::write(repo.join("data.csv"), "a,b\n1,2\n").expect("write");
    fs::write(repo.join("raw.bin"), [0u8, 159, 146, 150]).expect("write");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "first"]);
    let path = repo.to_str().expect("utf-8 path").to_string();
    (dir, WaylodeExplorerBackend::new(path))
}

#[test]
fn it_lists_reads_and_describes_a_repository() {
    let (dir, backend) = repository();
    let repo = dir.path();
    fs::write(repo.join("new.txt"), "hello\n").expect("write");
    fs::write(repo.join("src/main.rs"), "fn main() { one(); }\n").expect("write");
    git(repo, &["add", "src/main.rs"]);
    fs::write(repo.join("src/main.rs"), "fn main() { two(); }\n").expect("write");

    let mut files = backend.list_files().expect("files");
    files.sort();
    assert_eq!(files, ["data.csv", "new.txt", "raw.bin", "src/main.rs"]);

    let statuses = backend.statuses().expect("statuses");
    assert_eq!(statuses.get("new.txt"), Some(&FileStatus::Untracked));
    assert_eq!(statuses.get("src/main.rs"), Some(&FileStatus::Modified));
    assert_eq!(statuses.len(), 2);

    let change = backend.change_since_head("src/main.rs").expect("change");
    assert!(change.staged.text.contains("+fn main() { one(); }"));
    assert!(change.unstaged.text.contains("+fn main() { two(); }"));
    assert_eq!(change.staged.truncated, None);

    let FileContent::Text { text, base, .. } = backend.read("src/main.rs").expect("read") else {
        panic!("not text");
    };
    assert_eq!(text, "fn main() { two(); }\n");
    assert!(base.is_some());
    assert!(matches!(
        backend.read("raw.bin").expect("read"),
        FileContent::Binary { size: 4, .. }
    ));
    assert!(backend.read("../outside").is_err());

    let spans = backend.highlight("src/main.rs", &text).expect("highlight");
    assert!(spans
        .iter()
        .any(|s| (s.start, s.end) == (0, 2) && s.kind == "keyword"));

    let FilePreview::Table(table) = backend.preview("data.csv").expect("preview") else {
        panic!("not a table");
    };
    assert_eq!(table.rows, [["1", "2"]]);
}

/// Approves a repository of this test's own, for this process only: the write
/// gate refuses to save in one nobody has approved.
fn trust(repo: &Path) {
    let repo = repo.to_str().expect("utf-8 path");
    let preview = inspect(repo).expect("inspect");
    grant(repo, &preview.identity, false).expect("grant");
}

fn base_of(backend: &WaylodeExplorerBackend, path: &str) -> String {
    match backend.read(path).expect("read") {
        FileContent::Text {
            base: Some(base), ..
        } => base,
        other => panic!("no base in {other:?}"),
    }
}

#[test]
fn it_saves_through_the_guard_and_only_over_what_was_read() {
    let (dir, backend) = repository();
    trust(dir.path());
    let file = dir.path().join("src/main.rs");
    assert_eq!(backend.save_unavailable(), None);
    let opened = base_of(&backend, "src/main.rs");
    let saved = backend
        .save("src/main.rs", "fn main() { a(); }\n", Some(&opened), false)
        .expect("save");
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "fn main() { a(); }\n"
    );
    assert_eq!(
        saved.base,
        base_of(&backend, "src/main.rs"),
        "the next save goes from here"
    );
    // This repository has no write gate to ask, and that is said.
    let note = saved.note.expect("a note");
    assert!(note.starts_with("Saved, but not checked"), "{note}");

    // Another program writes: neither way of saving may replace its bytes
    // under the old name.
    fs::write(&file, "theirs\n").expect("write");
    let theirs = base_of(&backend, "src/main.rs");
    for overwrite in [false, true] {
        let refused = backend.save("src/main.rs", "mine\n", Some(&saved.base), overwrite);
        let Err(SaveError::ChangedOnDisk { actual, .. }) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(actual, theirs);
        assert_eq!(fs::read_to_string(&file).expect("read"), "theirs\n");
    }
    // Agreeing to replace that version does.
    backend
        .save("src/main.rs", "mine\n", Some(&theirs), true)
        .expect("overwrite");
    assert_eq!(fs::read_to_string(&file).expect("read"), "mine\n");
}

#[test]
fn it_never_writes_past_the_guard() {
    let (dir, backend) = repository();
    let base = base_of(&backend, "src/main.rs");
    let refused = backend.save("src/main.rs", "gone\n", Some(&base), true);
    assert!(
        matches!(refused, Err(SaveError::Refused(_))),
        "nobody approved this repository: {refused:?}"
    );
    trust(dir.path());
    // Without a base any bytes would be replaced.
    let refused = backend.save("src/main.rs", "gone\n", None, true);
    assert!(matches!(refused, Err(SaveError::Refused(_))));
    for path in ["../escape.txt", ".git/config"] {
        let refused = backend.save(path, "x", Some("0"), true);
        assert!(matches!(refused, Err(SaveError::Refused(_))), "{path}");
    }
    assert!(!dir
        .path()
        .parent()
        .expect("parent")
        .join("escape.txt")
        .exists());
    let on_disk = fs::read_to_string(dir.path().join("src/main.rs")).expect("read");
    assert_eq!(on_disk, "fn main() {}\n");
}

fn head(repo: &Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .expect("git");
    String::from_utf8(out.stdout)
        .expect("utf-8")
        .trim()
        .to_string()
}

#[test]
fn it_reads_committed_versions_blame_and_history_across_a_rename() {
    let (dir, backend) = repository();
    let repo = dir.path();
    let first = head(repo);
    fs::write(repo.join("src/main.rs"), "fn main() {}\nfn two() {}\n").expect("write");
    git(repo, &["commit", "-qam", "second"]);
    let second = head(repo);
    git(repo, &["mv", "src/main.rs", "src/app.rs"]);

    // Staged under a new name: HEAD has it under the old one.
    let text = AtHead::Is("fn main() {}\nfn two() {}\n".to_string());
    assert_eq!(backend.text_at_head("src/app.rs").expect("text"), text);
    let AtHead::Is(blame) = backend.blame_at_head("src/app.rs").expect("blame") else {
        panic!("no blame");
    };
    let commits: Vec<&str> = blame.iter().map(|line| line.commit.as_str()).collect();
    assert_eq!(commits, [first.as_str(), second.as_str()]);
    assert_eq!(blame[1].content, "fn two() {}");
    assert_eq!(blame[1].author, "t");
    assert_eq!(
        blame[1].previous,
        Some((first.clone(), "src/main.rs".to_string()))
    );

    git(repo, &["commit", "-qm", "third"]);
    let page = backend.history("src/app.rs", None, 0, 2).expect("history");
    assert!(page.has_more);
    assert_eq!(page.revision.as_deref(), Some(head(repo).as_str()));
    let rest = backend
        .history("src/app.rs", page.revision.as_deref(), 2, 2)
        .expect("history");
    assert!(!rest.has_more);
    let all: Vec<_> = page.entries.iter().chain(&rest.entries).collect();
    let told: Vec<_> = all
        .iter()
        .map(|entry| (entry.summary.as_str(), entry.path.as_str(), entry.change))
        .collect();
    assert_eq!(
        told,
        [
            ("third", "src/app.rs", FileChangeKind::Renamed),
            ("second", "src/main.rs", FileChangeKind::Modified),
            ("first", "src/main.rs", FileChangeKind::Added),
        ]
    );
    assert_eq!(all[0].previous_path.as_deref(), Some("src/main.rs"));
    assert_eq!(all[1].counts, Some((1, 0)));

    let old = |commit: &str| match backend.read_at("src/main.rs", commit).expect("read") {
        FileContent::Text { text, .. } => text,
        other => panic!("{other:?}"),
    };
    assert_eq!(old(&first), "fn main() {}\n");
    assert_eq!(old(&format!("{second}^")), "fn main() {}\n");
    assert_eq!(
        backend
            .blame_at("src/main.rs", &first)
            .expect("blame")
            .len(),
        1
    );
    assert_eq!(backend.commit_summary(&second).expect("summary"), "second");
}

#[test]
fn an_uncommitted_file_is_told_from_one_that_cannot_be_read() {
    let (dir, backend) = repository();
    fs::write(dir.path().join("new.txt"), "x\n").expect("write");
    let nothing = backend.text_at_head("new.txt").expect("text");
    assert_eq!(nothing, AtHead::NotCommitted);
    let nothing = backend.blame_at_head("new.txt").expect("blame");
    assert_eq!(nothing, AtHead::NotCommitted);
    let none = backend.history("new.txt", None, 0, 10).expect("history");
    assert_eq!((none.entries.len(), none.has_more), (0, false));
    assert_eq!(
        backend.text_at_head("raw.bin").expect("text"),
        AtHead::NotText
    );

    fs::remove_dir_all(dir.path().join(".git/objects")).expect("remove");
    assert!(backend.text_at_head("data.csv").is_err());
    assert!(backend.blame_at_head("data.csv").is_err());
    assert!(backend.history("data.csv", None, 0, 10).is_err());
}

/// Typing, saving, a conflict and an old version, through the view.
#[gpui::test]
fn the_view_saves_and_goes_back_in_a_real_repository(cx: &mut TestAppContext) {
    let (dir, backend) = repository();
    trust(dir.path());
    let file = dir.path().join("src/main.rs");
    cx.update(bind_keys);
    let (view, cx) =
        cx.add_window_view(|window, cx| ExplorerView::new(Arc::new(backend), window, cx));
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| {
        view.open_file("src/main.rs", true, true, window, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("// a");
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(&file).expect("read"),
        "// a\nfn main() {}\n"
    );
    let changes = view.read_with(cx, |view, cx| {
        let margin = view.beside("src/main.rs")?.margin.read(cx);
        Some(margin.changes()?.marks.len())
    });
    assert_eq!(changes, Some(1), "one block since the last commit");

    fs::write(&file, "theirs\n").expect("write");
    cx.simulate_input("b");
    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert_eq!(fs::read_to_string(&file).expect("read"), "theirs\n");
    assert!(cx.debug_bounds("conflict").is_some());

    cx.simulate_keystrokes("alt-shift-[");
    cx.run_until_parked();
    let old = view.read_with(cx, |view, cx| {
        let group = view.groups().active_group().id();
        let editor = view.shown_editor(group, "src/main.rs", cx)?;
        let document = editor.read(cx).document().read(cx);
        Some(document.buffer()?.text())
    });
    assert_eq!(old.as_deref(), Some("fn main() {}\n"));
    assert!(cx.debug_bounds("old-version").is_some());
}

#[test]
fn a_project_without_agents_has_nobody_to_send_to() {
    let (_dir, backend) = repository();
    assert_eq!(backend.agents().expect("agents"), []);
    assert!(backend.send_to_agent("nobody", "hello").is_err());
}
