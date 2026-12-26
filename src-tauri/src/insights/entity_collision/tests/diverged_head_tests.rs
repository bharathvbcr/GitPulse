// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Two worktrees of one repository whose HEADs hold different versions of the
//! file: the same line number is then not the same line, and what a branch has
//! already committed conflicts as surely as what it has not.

use super::*;
use crate::test_support::{git_in, git_stdout, trust_repo, write};
use std::path::{Path, PathBuf};

/// A repository on `main` and a worktree on `other`, both at one commit that
/// holds `RUST_TEXT`.
struct Pair {
    dir: tempfile::TempDir,
}

impl Pair {
    fn new() -> Self {
        let pair = Self {
            dir: tempfile::tempdir().expect("tempdir"),
        };
        let main = pair.main();
        std::fs::create_dir(&main).expect("main worktree");
        git_in(&main, &["init", "-b", "main"]);
        write(&main, FILE, RUST_TEXT);
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "base"]);
        let other = pair.other().to_string_lossy().into_owned();
        git_in(&main, &["worktree", "add", "-b", "other", &other]);
        trust_repo(&pair.other());
        pair
    }

    fn main(&self) -> PathBuf {
        self.dir.path().join("main")
    }

    fn other(&self) -> PathBuf {
        self.dir.path().join("other")
    }

    /// The verdict on the two worktrees as they stand, and on `main` about to
    /// replace `old`.
    fn verdicts(&self, old: &str) -> (EntityCollisionVerdict, EntityCollisionVerdict) {
        let party = |path: PathBuf| CollisionParty {
            path: path.to_string_lossy().into_owned(),
            branch: None,
            agent_kind: "claude".into(),
        };
        let (main, other) = (party(self.main()), party(self.other()));
        let standing = classify_overlapping_path(&CollisionItem {
            path: FILE.into(),
            worktrees: vec![main.clone(), other.clone()],
            entity: None,
        });
        let incoming = classify_incoming(FILE, &[other], &main, &replacing(old));
        (standing, incoming)
    }

    /// Whether git conflicts on the two working files over their shared commit.
    fn conflicts(&self) -> bool {
        let text = |path: PathBuf| std::fs::read_to_string(path.join(FILE)).unwrap();
        git_merge_conflicts(FILE, RUST_TEXT, &text(self.main()), &text(self.other()))
    }
}

/// Commits `text`, and indexes it with `shift` lines added above `foo`.
fn commit(worktree: &Path, text: &str, shift: u32) {
    write(worktree, FILE, text);
    git_in(worktree, &["commit", "-am", "change"]);
    index(worktree, text, shift);
}

fn index(worktree: &Path, text: &str, shift: u32) {
    let symbols: Vec<_> = rust_symbols()
        .into_iter()
        .map(|(name, qualified, kind, start, end)| match name {
            "foo" | "bar" => (name, qualified, kind, start + shift, end + shift),
            "lib.rs" => (name, qualified, kind, start, end + shift),
            _ => (name, qualified, kind, start, end),
        })
        .collect();
    let head = git_stdout(worktree, &["rev-parse", "HEAD"]);
    codeintel_tests::seed_file_symbols(worktree, head.trim(), FILE, text, &symbols);
}

/// `RUST_TEXT` with four comment lines between `impl B` and `foo`.
fn shifted() -> String {
    (0..4).fold(RUST_TEXT.to_string(), |text, _| {
        insert_after(&text, 14, "// note")
    })
}

/// `other` committed four lines above `foo`, so its line 21 (`    let x = 1;`)
/// is the line `main` numbers 17. Compared by their own numbers, the two
/// edits of one line read as four lines apart; the symbols are renamed here so
/// that only the lines can tell.
#[test]
fn one_line_numbered_differently_by_each_head_is_still_contended() {
    let pair = Pair::new();
    index(&pair.main(), RUST_TEXT, 0);
    let renamed = shifted().replace("fn foo()", "fn renamed()");
    write(&pair.other(), FILE, &renamed);
    git_in(&pair.other(), &["commit", "-am", "rename and shift"]);
    let head = git_stdout(&pair.other(), &["rev-parse", "HEAD"]);
    codeintel_tests::seed_file_symbols(
        &pair.other(),
        head.trim(),
        FILE,
        &renamed,
        &[
            ("renamed", "lib.rs::renamed", "Function", 20, 22),
            ("bar", "lib.rs::bar", "Function", 24, 26),
        ],
    );
    write(
        &pair.other(),
        FILE,
        &renamed.replace("    let x = 1;", "    let x = 8;"),
    );
    write(
        &pair.main(),
        FILE,
        &replace_line(RUST_TEXT, 17, "    let x = 9;"),
    );
    assert!(pair.conflicts());
    let (standing, incoming) = pair.verdicts("    let x = 9;");
    for v in [standing, incoming] {
        assert_eq!(v.kind, EntityCollisionKind::ContendedLine, "{v:?}");
        assert!(v.contended_lines.contains(&(17, 18)), "{v:?}");
        assert!(hook_asks(&v));
    }
}

/// The edit that conflicts is already committed; what `other` holds dirty is
/// elsewhere.
#[test]
fn a_symbol_the_other_branch_already_committed_is_shared() {
    let pair = Pair::new();
    index(&pair.main(), RUST_TEXT, 0);
    let committed = replace_line(RUST_TEXT, 17, "    let x = 8;");
    commit(&pair.other(), &committed, 0);
    write(
        &pair.other(),
        FILE,
        &replace_line(&committed, 7, "        A // x"),
    );
    write(
        &pair.main(),
        FILE,
        &replace_line(RUST_TEXT, 17, "    let x = 9;"),
    );
    assert!(pair.conflicts());
    let (standing, incoming) = pair.verdicts("    let x = 9;");
    for v in [standing, incoming] {
        assert_eq!(v.kind, EntityCollisionKind::SharedSymbol, "{v:?}");
        assert_eq!(v.shared_symbols, vec!["foo".to_string()]);
        assert!(hook_asks(&v));
    }
}

/// Different HEADs are not by themselves a reason to ask, which a headless
/// agent reads as a refusal: neither when the file is the same in both, nor
/// when it differs, whether or not the merge base is indexed, and though a
/// committed change (the import) lies in no symbol.
#[test]
fn separate_symbols_stay_a_notice_across_heads() {
    let pair = Pair::new();
    index(&pair.main(), RUST_TEXT, 0);
    write(&pair.other(), "unrelated.txt", "x\n");
    git_in(&pair.other(), &["add", "unrelated.txt"]);
    git_in(&pair.other(), &["commit", "-m", "unrelated"]);
    index(&pair.other(), RUST_TEXT, 0);
    write(
        &pair.other(),
        FILE,
        &replace_line(RUST_TEXT, 7, "        A // x"),
    );
    write(
        &pair.main(),
        FILE,
        &replace_line(RUST_TEXT, 21, "    let y = 9;"),
    );
    let quiet = |pair: &Pair| {
        assert!(!pair.conflicts());
        let (standing, incoming) = pair.verdicts("    let y = 9;");
        for v in [standing, incoming] {
            assert_eq!(v.kind, EntityCollisionKind::DisjointSymbols, "{v:?}");
            assert!(!hook_asks(&v));
        }
    };
    quiet(&pair);

    // Now both branches have committed to the file since they parted.
    let pair = Pair::new();
    let ours = insert_after(RUST_TEXT, 17, "    let z = 3;");
    write(&pair.main(), FILE, &ours);
    git_in(&pair.main(), &["commit", "-am", "ours"]);
    let head = git_stdout(&pair.main(), &["rev-parse", "HEAD"]);
    codeintel_tests::seed_file_symbols(
        &pair.main(),
        head.trim(),
        FILE,
        &ours,
        &[
            ("foo", "lib.rs::foo", "Function", 16, 19),
            ("bar", "lib.rs::bar", "Function", 21, 23),
        ],
    );
    let theirs = replace_line(RUST_TEXT, 1, "use std::io;");
    commit(&pair.other(), &theirs, 0);
    write(
        &pair.other(),
        FILE,
        &replace_line(&theirs, 7, "        A // x"),
    );
    write(
        &pair.main(),
        FILE,
        &ours.replace("    let y = 2;", "    let y = 9;"),
    );
    quiet(&pair);
}

/// Two branches that each committed the same change hold the same file, so it is
/// not something they both have open, whatever a third worktree's HEAD holds.
#[test]
fn a_change_two_branches_both_hold_is_not_shared_because_a_third_lacks_it() {
    let pair = Pair::new();
    let third = pair.dir.path().join("third");
    git_in(
        &pair.main(),
        &["worktree", "add", "-b", "third", &third.to_string_lossy()],
    );
    trust_repo(&third);
    index(&pair.main(), RUST_TEXT, 0);
    let same = replace_line(RUST_TEXT, 17, "    let x = 8;");
    commit(&pair.other(), &same, 0);
    write(&third, "unrelated.txt", "x\n");
    git_in(&third, &["add", "unrelated.txt"]);
    commit(&third, &same, 0);
    for (worktree, text, line, new) in [
        (pair.main(), RUST_TEXT, 12, "        B // m"),
        (pair.other(), same.as_str(), 7, "        A // o"),
        (third.clone(), same.as_str(), 21, "    let y = 9;"),
    ] {
        write(&worktree, FILE, &replace_line(text, line, new));
    }
    let verdict = classify_overlapping_path(&CollisionItem {
        path: FILE.into(),
        worktrees: [pair.main(), pair.other(), third]
            .iter()
            .map(|path| CollisionParty {
                path: path.to_string_lossy().into_owned(),
                branch: None,
                agent_kind: "claude".into(),
            })
            .collect(),
        entity: None,
    });
    assert_eq!(
        verdict.kind,
        EntityCollisionKind::DisjointSymbols,
        "{verdict:?}"
    );
}

/// Two histories with nothing in common have no version to compare on. That is
/// not an answer, so it asks.
#[test]
fn unrelated_histories_are_file_level_and_ask() {
    let pair = Pair::new();
    index(&pair.main(), RUST_TEXT, 0);
    let theirs = shifted();
    git_in(&pair.other(), &["switch", "--orphan", "alone"]);
    write(&pair.other(), FILE, &theirs);
    git_in(&pair.other(), &["add", FILE]);
    git_in(&pair.other(), &["commit", "-m", "alone"]);
    index(&pair.other(), &theirs, 4);
    write(
        &pair.other(),
        FILE,
        &replace_line(&theirs, 7, "        A // x"),
    );
    write(
        &pair.main(),
        FILE,
        &replace_line(RUST_TEXT, 21, "    let y = 9;"),
    );
    let (standing, incoming) = pair.verdicts("    let y = 9;");
    for v in [standing, incoming] {
        assert_eq!(v.kind, EntityCollisionKind::FileLevel, "{v:?}");
        assert!(v.reason.contains("no common commit"), "{}", v.reason);
        assert!(!v.index_stale() && hook_asks(&v));
    }
}
