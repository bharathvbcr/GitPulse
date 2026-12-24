// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Every verdict against what `git merge-tree` says of the same two commits:
//! cases made by hand for each rule, and random histories for the ones nobody
//! thought of. A pair left to git is counted, so a run that answered nothing
//! cannot pass.

use super::*;
use crate::test_support::{git_in, git_repo, git_stdout};
use gix::objs::Kind;
use std::collections::BTreeMap;
use std::time::Duration;

const FILE: u32 = 0o100644;
const EXECUTABLE: u32 = 0o100755;
const SYMLINK: u32 = 0o120000;
const SUBMODULE: u32 = 0o160000;

/// Path to mode and content (a submodule's content is only a name for it).
type Files = BTreeMap<String, (u32, Vec<u8>)>;

/// A repository whose commits are written straight into its object database.
struct Lab {
    dir: tempfile::TempDir,
    store: gix::odb::loose::Store,
    written: std::cell::RefCell<HashSet<Oid>>,
    commits: usize,
}

impl Lab {
    fn new() -> Self {
        let dir = git_repo();
        let store =
            gix::odb::loose::Store::at(dir.path().join(".git/objects"), gix::hash::Kind::Sha1);
        Self {
            dir,
            store,
            written: Default::default(),
            commits: 0,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, kind: Kind, bytes: &[u8]) -> Oid {
        let oid = gix::objs::compute_hash(gix::hash::Kind::Sha1, kind, bytes).unwrap();
        if self.written.borrow_mut().insert(oid) {
            self.store.write_buf(kind, bytes).unwrap();
        }
        oid
    }

    fn tree(&self, files: &Files, under: &str) -> Oid {
        let mut entries: BTreeMap<Vec<u8>, (u32, String, Oid)> = BTreeMap::new();
        let inside = files
            .range(under.to_string()..)
            .take_while(|(path, _)| path.starts_with(under));
        for (path, (mode, content)) in inside {
            let rest = &path[under.len()..];
            if let Some((directory, _)) = rest.split_once('/') {
                let key = format!("{directory}/").into_bytes();
                entries.entry(key).or_insert_with(|| {
                    let below = self.tree(files, &format!("{under}{directory}/"));
                    (0o040000, directory.to_string(), below)
                });
            } else {
                let oid = if *mode == SUBMODULE {
                    gix::objs::compute_hash(gix::hash::Kind::Sha1, Kind::Commit, content).unwrap()
                } else {
                    self.write(Kind::Blob, content)
                };
                entries.insert(rest.as_bytes().to_vec(), (*mode, rest.to_string(), oid));
            }
        }
        let mut raw = Vec::new();
        for (mode, name, oid) in entries.values() {
            raw.extend_from_slice(format!("{mode:o} {name}\0").as_bytes());
            raw.extend_from_slice(oid.as_slice());
        }
        self.write(Kind::Tree, &raw)
    }

    fn commit(&mut self, files: &Files, parents: &[&str]) -> String {
        self.commits += 1;
        let mut raw = format!("tree {}\n", self.tree(files, ""));
        for parent in parents {
            raw.push_str(&format!("parent {parent}\n"));
        }
        // The number keeps two commits of one tree and parent apart.
        let who = format!(
            "Lab <lab@example.invalid> {} +0000",
            1_700_000_000 + self.commits
        );
        raw.push_str(&format!(
            "author {who}\ncommitter {who}\n\n{}\n",
            self.commits
        ));
        self.write(Kind::Commit, raw.as_bytes()).to_string()
    }

    /// Two commits on one base.
    fn fork(&mut self, base: &Files, a: &Files, b: &Files) -> (String, String) {
        let base = self.commit(base, &[]);
        (self.commit(a, &[&base]), self.commit(b, &[&base]))
    }

    fn answers(&self, pairs: &[(String, String)]) -> Vec<Option<MergeCandidate>> {
        self.answers_and_routes(pairs).0
    }

    /// The answers, and which way each pair took.
    fn answers_and_routes(
        &self,
        pairs: &[(String, String)],
    ) -> (Vec<Option<MergeCandidate>>, Vec<&'static str>) {
        let pairs: Vec<(&str, &str)> = pairs.iter().map(|(a, b)| (&a[..], &b[..])).collect();
        let deadline = Instant::now() + Duration::from_secs(600);
        // Not through `answer`: a failure there is only `None`s.
        without_lazy_fetch(|| {
            let mut call = Call::start(self.path(), &pairs, deadline)?;
            let answers = call.run(&pairs)?;
            let mut routes = Vec::new();
            for (a, b) in &pairs {
                let (a, b) = (call.heads[*a], call.heads[*b]);
                routes.push(match call.plan(a, b)? {
                    None => "whole",
                    Some(Planned::Parts { .. }) => "files",
                    Some(Planned::Contained(_) | Planned::Unrelated) => "history",
                });
            }
            Ok::<_, String>((answers, routes))
        })
        .unwrap()
    }

    /// What git says of each pair, read here and not by the code under test.
    /// `None` is a pair git fails on, which ends the whole run it is in. `renames`
    /// is whether it looks for them, as it does unless told otherwise.
    fn git_says(
        &self,
        pairs: &[(String, String)],
        renames: bool,
    ) -> Vec<Option<(MergeCandidate, String)>> {
        let stdin: String = pairs.iter().map(|(a, b)| format!("{a} {b}\n")).collect();
        let args = [
            "-c",
            if renames {
                "merge.renames=true"
            } else {
                "merge.renames=false"
            },
            "merge-tree",
            "--stdin",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
        ];
        let run = git_captured_with_stdin_timeout(
            self.path(),
            &args,
            stdin.as_bytes(),
            Duration::from_secs(600),
        )
        .unwrap();
        if !run.success {
            if let [pair] = pairs {
                let why = String::from_utf8_lossy(&run.stderr);
                println!("git fails on {pair:?}: {}", why.trim());
                return vec![None];
            }
            let (left, right) = pairs.split_at(pairs.len() / 2);
            return [self.git_says(left, renames), self.git_says(right, renames)].concat();
        }
        let text = String::from_utf8(run.stdout).unwrap();
        // `<status> NUL <tree> NUL (<path> NUL)* NUL`
        let mut fields = text.split('\0');
        let said: Vec<Option<(MergeCandidate, String)>> = pairs
            .iter()
            .map(|_| {
                let clean = fields.next() == Some("1");
                let tree = fields.next().unwrap().to_string();
                let paths: Vec<String> = fields
                    .by_ref()
                    .take_while(|path| !path.is_empty())
                    .map(str::to_string)
                    .collect();
                // Git can conflict and name no path; such a pair must be left
                // to it, which `check` sees to: no answer here has none.
                assert!(!clean || paths.is_empty());
                let verdict = if clean {
                    MergeCandidate::Clean { tree: tree.clone() }
                } else {
                    let paths_total = paths.len();
                    MergeCandidate::Conflict { paths, paths_total }
                };
                Some((verdict, tree))
            })
            .collect();
        assert_eq!(
            fields.collect::<String>(),
            "",
            "git said more than it was asked"
        );
        said
    }

    /// Checks every answer, and returns how many were clean, conflicting, left to git,
    /// and left to it with no rename that matters. A pair that git merges otherwise when it looks for no renames has one that
    /// matters, and must be left to it: a right answer there is only luck.
    fn check(&self, pairs: &[(String, String)], label: &str) -> [usize; 4] {
        let mut counts = [0; 4];
        let (answers, routes) = self.answers_and_routes(pairs);
        let mut taken: BTreeMap<&str, usize> = BTreeMap::new();
        for route in routes {
            *taken.entry(route).or_default() += 1;
        }
        if pairs.len() > 1 {
            println!("{label}: ways taken {taken:?}");
        }
        assert_eq!(answers.len(), pairs.len());
        let (with, without) = (self.git_says(pairs, true), self.git_says(pairs, false));
        let mut hang_on_renames = 0;
        for (((pair, mine), git), plain) in pairs.iter().zip(answers).zip(with).zip(without) {
            if git != plain {
                hang_on_renames += 1;
                assert_eq!(mine, None, "{label}: {pair:?} hangs on a rename");
            }
            let Some((git, tree)) = git else {
                assert_eq!(mine, None, "{label}: git has no answer for {pair:?}");
                counts[2] += 1;
                continue;
            };
            match mine {
                None => counts[2] += 1,
                Some(MergeCandidate::Clean { tree: mine }) => {
                    assert!(
                        matches!(git, MergeCandidate::Clean { .. }),
                        "{label}: {pair:?} was called clean and git says {git:?}"
                    );
                    assert!(
                        mine.is_empty() || mine == tree,
                        "{label}: {pair:?} tree {mine}"
                    );
                    counts[0] += 1;
                }
                Some(mine) => {
                    assert_ne!(mine, conflicts_in(&[]).unwrap(), "{label}: {pair:?}");
                    assert_eq!(mine, git, "{label}: {pair:?}");
                    counts[1] += 1;
                }
            }
        }
        if pairs.len() > 1 {
            println!("{label}: {hang_on_renames} hang on a rename");
        }
        counts[3] = counts[2] - hang_on_renames;
        counts
    }

    /// The answer for one fork, checked against git.
    fn one(&mut self, base: &Files, a: &Files, b: &Files) -> Option<MergeCandidate> {
        let pairs = [self.fork(base, a, b)];
        self.check(&pairs, "one");
        // Either order is the same question.
        let turned = [(pairs[0].1.clone(), pairs[0].0.clone())];
        self.check(&turned, "one, turned round");
        self.answers(&pairs).remove(0)
    }
}

/// [`answer`], with a refusal to answer as no verdict for any pair.
fn verdicts(lab: &Lab, pairs: &[(&str, &str)], deadline: Instant) -> Vec<Option<MergeCandidate>> {
    answer(lab.path(), pairs, deadline).unwrap_or_else(|_| vec![None; pairs.len()])
}

fn files(all: &[(&str, &str)]) -> Files {
    all.iter()
        .map(|(path, text)| (path.to_string(), (FILE, text.as_bytes().to_vec())))
        .collect()
}

/// `count` lines nobody else has, with the ones in `changed` replaced.
fn lines(name: &str, count: usize, changed: &[(usize, &str)]) -> String {
    (0..count)
        .map(|at| match changed.iter().find(|(line, _)| *line == at) {
            Some((_, text)) => format!("{text}\n"),
            None => format!("{name} line {at}\n"),
        })
        .collect()
}

fn conflicts_in(paths: &[&str]) -> Option<MergeCandidate> {
    Some(MergeCandidate::Conflict {
        paths: paths.iter().map(|p| p.to_string()).collect(),
        paths_total: paths.len(),
    })
}

fn is_clean(answer: &Option<MergeCandidate>) -> bool {
    matches!(answer, Some(MergeCandidate::Clean { .. }))
}

#[test]
fn edits_to_one_file_merge_or_conflict_as_git_merges_them() {
    let mut lab = Lab::new();
    let base = files(&[("a.txt", &lines("a", 20, &[])), ("b.txt", "b\n")]);
    let top = files(&[("a.txt", &lines("a", 20, &[(1, "top")])), ("b.txt", "b\n")]);
    let end = files(&[("a.txt", &lines("a", 20, &[(18, "end")])), ("b.txt", "b\n")]);
    let other = files(&[
        ("a.txt", &lines("a", 20, &[(1, "other")])),
        ("b.txt", "b\n"),
    ]);
    assert!(is_clean(&lab.one(&base, &top, &end)));
    assert_eq!(lab.one(&base, &top, &other), conflicts_in(&["a.txt"]));
}

#[test]
fn a_commit_that_contains_the_other_is_clean_with_its_own_tree() {
    let mut lab = Lab::new();
    let first = lab.commit(&files(&[("a", "1\n")]), &[]);
    let tree = files(&[("a", "2\n")]);
    let second = lab.commit(&tree, &[&first]);
    let third = lab.commit(&tree, &[&second]);
    let pairs = [(first.clone(), third.clone()), (third, first)];
    let clean = Some(MergeCandidate::Clean {
        tree: lab.tree(&tree, "").to_string(),
    });
    assert_eq!(lab.answers(&pairs), [clean.clone(), clean]);
    assert_eq!(lab.check(&pairs, "contained"), [2, 0, 0, 0]);
}

#[test]
fn unrelated_histories_are_unknown_beside_pairs_that_are_answered() {
    let mut lab = Lab::new();
    let base = files(&[("a", "1\n")]);
    let (a, b) = lab.fork(&base, &files(&[("a", "2\n")]), &files(&[("a", "3\n")]));
    let alone = lab.commit(&files(&[("z", "z\n")]), &[]);
    let answers = lab.answers(&[(a.clone(), b), (a, alone)]);
    let refused = Some(MergeCandidate::Unknown {
        reason: "refusing to merge unrelated histories".into(),
    });
    assert_eq!(answers, [conflicts_in(&["a"]), refused]);
}

#[test]
fn a_file_changed_here_and_deleted_there_conflicts_unless_it_may_be_renamed() {
    let mut lab = Lab::new();
    let old = lines("old", 20, &[]);
    let base = files(&[("d/old.txt", &old), ("keep", "k\n")]);
    let changed = files(&[
        ("d/old.txt", &lines("old", 20, &[(2, "changed")])),
        ("keep", "k\n"),
    ]);
    let gone = files(&[("keep", "k\n")]);
    let conflict = conflicts_in(&["d/old.txt"]);
    assert_eq!(lab.one(&base, &changed, &gone), conflict);
    // A new file that is nothing like it does not change that.
    let other = files(&[("e/new.txt", &lines("other", 20, &[])), ("keep", "k\n")]);
    assert_eq!(lab.one(&base, &changed, &other), conflict);

    let renamed = files(&[
        ("e/new.txt", &lines("old", 20, &[(15, "and edited")])),
        ("keep", "k\n"),
    ]);
    assert_eq!(lab.one(&base, &changed, &renamed), None);

    // Renamed, and edited on the line the other side edited.
    let clash = files(&[
        ("e/new.txt", &lines("old", 20, &[(2, "clash")])),
        ("keep", "k\n"),
    ]);
    assert_eq!(lab.one(&base, &changed, &clash), None);
    // Nobody else touched it, so where it went is of no matter.
    assert!(is_clean(&lab.one(
        &base,
        &files_with(&base, "more"),
        &renamed
    )));
}

fn files_with(base: &Files, path: &str) -> Files {
    let mut files = base.clone();
    files.insert(path.into(), (FILE, b"more\n".to_vec()));
    files
}

#[test]
fn one_file_renamed_two_ways_is_left_to_git() {
    let mut lab = Lab::new();
    let text = lines("f", 20, &[]);
    let base = files(&[("f", &text), ("keep", "k\n")]);
    let one = files(&[("g", &text), ("keep", "k\n")]);
    let two = files(&[("h", &text), ("keep", "k\n")]);
    assert_eq!(lab.one(&base, &one, &two), None);
}

#[test]
fn a_file_added_to_a_directory_the_other_side_renamed_is_left_to_git() {
    let mut lab = Lab::new();
    let (x, y) = (lines("x", 20, &[]), lines("y", 20, &[]));
    let base = files(&[("old/x", &x), ("old/y", &y), ("keep", "k\n")]);
    let moved = files(&[("new/x", &x), ("new/y", &y), ("keep", "k\n")]);
    let added = files(&[
        ("old/x", &x),
        ("old/y", &y),
        ("old/z", "z\n"),
        ("keep", "k\n"),
    ]);
    assert_eq!(lab.one(&base, &moved, &added), None);
}

/// Inputs that once got another answer than git's, by what each turns on: the
/// merge base and the two sides.
fn once_wrong() -> Vec<(&'static str, [Files; 3])> {
    let mut all = once_wrong_in_small();
    // Enough directories changed on one side for git's table of them to grow.
    let text = lines("m", 40, &[]);
    let near = lines("m", 40, &[(5, "near")]);
    let far = lines("m", 40, &[(30, "far"), (33, "farther")]);
    let edited = lines("m", 40, &[(5, "other")]);
    let with_many = |some: &[(&str, &str)], content: &str| {
        let mut all = files(some);
        for at in 0..60 {
            all.insert(format!("w{at:02}/f"), (FILE, content.as_bytes().to_vec()));
        }
        all
    };
    let split = |one: &str, two: &str| {
        let [p, q] = [format!("{one}/p"), format!("{two}/q")];
        let [near_at, far_at] = [format!("{one}/Makefile"), format!("{two}/Makefile")];
        with_many(
            &[(&p, "p\n"), (&q, "q\n"), (&near_at, &near), (&far_at, &far)],
            "after\n",
        )
    };
    let old = |makefile: &str| {
        let some = [
            ("old/p", "p\n"),
            ("old/q", "q\n"),
            ("old/Makefile", makefile),
        ];
        with_many(&some, "before\n")
    };
    for (what, one, two) in [
        ("a lost directory went two ways", "api", "ui"),
        ("a lost directory went two ways, turned round", "ui", "api"),
    ] {
        all.push((what, [old(&text), split(one, two), old(&edited)]));
    }
    // Which of two identical files moved decides whether another's name is unique.
    let twin_moves = |one: &str, two: &str, foo: &str| {
        let [one, two] = [format!("{one}/foo"), format!("{two}/bar")];
        with_many(&[(&one, "x\n"), (&two, "x\n"), ("foo", foo)], "before\n")
    };
    let q = lines("m", 40, &[(5, "n"), (6, "n"), (7, "n")]);
    let best = lines("m", 40, &[(30, "best")]);
    let moved = with_many(
        &[("zzz", "x\n"), ("q/foo", &q), ("other", &best)],
        "after\n",
    );
    let edited = lines("m", 40, &[(30, "edited")]);
    for (what, one, two) in [
        ("which twin moved decides a name", "api", "ui"),
        ("which twin moved decides a name, turned round", "ui", "api"),
    ] {
        let sides = [text.as_str(), edited.as_str()].map(|foo| twin_moves(one, two, foo));
        let [base, other] = sides;
        all.push((what, [base, moved.clone(), other]));
    }
    all
}

fn once_wrong_in_small() -> Vec<(&'static str, [Files; 3])> {
    let x = lines("x", 20, &[]);
    let m = lines("x", 20, &[(3, "m3"), (7, "m7"), (11, "m11")]);
    let x_edited = lines("x", 20, &[(19, "edited")]);
    let (y, text) = (lines("y", 20, &[]), lines("s", 20, &[]));
    let near = lines("x", 20, &[(1, "near")]);
    let far = lines("x", 20, &[(1, "a"), (5, "b"), (9, "c"), (13, "d")]);
    let keep = ("keep", "k\n");
    let gone = files(&[keep]);

    let both = files(&[("x", &x), ("m", &m), keep]);
    let twice = files(&[("t", &m), ("u", &m), keep]);
    let landing = files(&[("D/x", &x), ("D/y", &m), ("E/z/in", "in\n"), keep]);
    let mut added = landing.clone();
    added.insert("D/z".into(), (FILE, b"z\n".to_vec()));
    let linked = |first: &str| {
        let mut all = files(&[("L", &format!("{first}\ndocs/x")), keep]);
        all.insert("s".into(), (SYMLINK, b"docs/x".to_vec()));
        all
    };
    let old_mode = |path: &str, text: &str| {
        let mut all = gone.clone();
        all.insert(path.into(), (0o100664, text.as_bytes().to_vec()));
        all
    };
    vec![
        (
            "a second copy is where an edited file went",
            [
                both.clone(),
                files(&[("x", &x_edited), ("m", &m), keep]),
                twice.clone(),
            ],
        ),
        (
            "a second copy is where a deleted file went",
            [both.clone(), files(&[("m", &m), keep]), twice],
        ),
        (
            "both sides move something to one name",
            [
                both,
                files(&[("t", &x), ("m", &m), keep]),
                files(&[("t", &m), keep]),
            ],
        ),
        (
            "a directory stands where a file would be taken along to",
            [
                landing,
                files(&[("E/x", &x), ("E/y", &m), ("E/z/in", "in\n"), keep]),
                added,
            ],
        ),
        (
            "a directory is kept by a file nobody moved",
            [
                files(&[("D/x", &y), ("D/same.c", &x), ("D/other", "o\n"), keep]),
                files(&[
                    ("D/other", "o\n"),
                    ("E/x", &y),
                    ("E/same.c", &far),
                    ("F/same.c", &near),
                    keep,
                ]),
                gone.clone(),
            ],
        ),
        (
            "the order of the sides decides",
            [
                files(&[("c/s/z", &text), keep]),
                files(&[("c/s/s/z", &text), ("c/s/new", "new\n"), keep]),
                files(&[("c/z", &text), keep]),
            ],
        ),
        (
            "a link holds the bytes of a file",
            [linked("#"), files(&[("G", "docs/x"), keep]), linked("%")],
        ),
        (
            "a renamed file had an old mode",
            [
                old_mode("old.c", &x),
                files(&[("new.c", &x_edited), keep]),
                gone.clone(),
            ],
        ),
        (
            "a renamed file got an old mode",
            [
                files(&[("old.c", &x), keep]),
                old_mode("new.c", &x),
                files(&[("old.c", &x_edited), keep]),
            ],
        ),
    ]
}

#[test]
fn inputs_that_once_got_another_answer_get_gits() {
    let mut lab = Lab::new();
    for (what, [base, a, b]) in once_wrong() {
        println!("{what}: {:?}", lab.one(&base, &a, &b));
    }
}

#[test]
fn likeness_is_scored_as_git_scores_it() {
    let mut random = Random::new(11);
    let mut lab = Lab::new();
    // Words too short to tell apart: git's hash runs out of values, and files
    // with nothing in common come out as half alike.
    let words = |random: &mut Random, count: usize| -> String {
        (0..count)
            .map(|_| format!("{:07x}\n", random.below(1 << 28)))
            .collect()
    };
    let mut cases = vec![
        (lines("a", 50, &[]), lines("a", 50, &[(3, "x"), (30, "y")])),
        ("one\r\ntwo\r\nthree\r\n".into(), "one\ntwo\nthree\n".into()),
        (
            "no newline at the end".into(),
            "no newline at the end\n".into(),
        ),
        ("x".repeat(300), "x".repeat(290)),
        (words(&mut random, 60_000), words(&mut random, 60_000)),
    ];
    for _ in 0..12 {
        let text = random_text(&mut random, 3);
        let times = random.below(6);
        let other = edit(&mut random, text.as_bytes(), times);
        cases.push((text, String::from_utf8(other).unwrap()));
    }
    let mut scored = 0;
    for (old, new) in cases {
        let base = lab.commit(&files(&[("old", &old)]), &[]);
        let side = lab.commit(&files(&[("new", &new)]), &[&base]);
        let args = ["diff", "--raw", "-M1%", "-l0", &base, &side];
        let said = git_stdout(lab.path(), &args);
        // `:<modes> <ids> R<score>\told\tnew`, or a deletion and an addition.
        let Some((_, percent)) = said.split_once(" R") else {
            continue;
        };
        let percent: u64 = percent[..3].parse().unwrap();
        assert_eq!(
            plan::score(old.as_bytes(), new.as_bytes()) * 100 / 60_000,
            percent,
            "{said}"
        );
        scored += 1;
    }
    assert!(scored > 8, "git paired only {scored}");
}

#[test]
fn a_batch_that_does_not_name_its_own_collisions_answers_none_of_them() {
    let said = |clean: bool, paths: &[&str]| BatchAnswer {
        clean,
        tree: String::new(),
        paths: paths.iter().map(|path| path.as_bytes().to_vec()).collect(),
    };
    let one = plan::flat_name(1);
    let ids = [0, 1];
    assert_eq!(
        collisions_that_merge(&ids, &said(false, &[&one])),
        Some(vec![(0, true), (1, false)])
    );
    assert_eq!(
        collisions_that_merge(&ids, &said(true, &[])),
        Some(vec![(0, true), (1, true)])
    );
    // A conflict nowhere, one somewhere else, and one in a clean merge.
    assert_eq!(collisions_that_merge(&ids, &said(false, &[])), None);
    let other = plan::flat_name(7);
    assert_eq!(collisions_that_merge(&ids, &said(false, &[&other])), None);
    assert_eq!(collisions_that_merge(&ids, &said(true, &[&one])), None);
}

#[test]
fn modes_conflict_only_when_both_sides_add_the_file() {
    let mut lab = Lab::new();
    let base = files(&[("run", "x\n"), ("keep", "k\n")]);
    let mut executable = base.clone();
    executable.get_mut("run").unwrap().0 = EXECUTABLE;
    let edited = files(&[("run", "y\n"), ("keep", "k\n")]);
    assert!(is_clean(&lab.one(&base, &executable, &edited)));

    let none = files(&[("keep", "k\n")]);
    assert_eq!(lab.one(&none, &executable, &base), conflicts_in(&["run"]));
}

#[test]
fn links_submodules_and_a_file_against_a_directory_are_left_to_git() {
    let mut lab = Lab::new();
    let kept = files(&[("keep", "k\n")]);
    for mode in [SYMLINK, SUBMODULE] {
        let with = |content: &str| {
            let mut files = kept.clone();
            files.insert("it".into(), (mode, content.as_bytes().to_vec()));
            files
        };
        let pair = [lab.fork(&with("1"), &with("2"), &with("3"))];
        assert_eq!(lab.answers(&pair), [None], "{mode:o}");
        // Changed on one side only, there is nothing to decide.
        assert!(is_clean(&lab.one(&with("1"), &with("2"), &with("1"))));
    }
    let file = files(&[("keep", "k\n"), ("it", "a file\n")]);
    let directory = files(&[("keep", "k\n"), ("it/in", "a directory\n")]);
    assert_eq!(lab.one(&kept, &file, &directory), None);
}

#[test]
fn a_binary_file_changed_on_both_sides_conflicts() {
    let mut lab = Lab::new();
    let with = |byte: u8| {
        let mut content = vec![0u8; 400];
        content[if byte == 1 { 0 } else { 399 }] = byte;
        Files::from([("image".to_string(), (FILE, content))])
    };
    assert_eq!(
        lab.one(&with(0), &with(1), &with(2)),
        conflicts_in(&["image"])
    );
}

#[test]
fn merge_attributes_decide_a_path_as_they_do_in_git() {
    let mut lab = Lab::new();
    std::fs::write(
        lab.path().join(".gitattributes"),
        "*.log merge=union\n*.lock -merge\n*.svg binary\n",
    )
    .unwrap();
    let with = |name: &str, change: &[(usize, &str)]| files(&[(name, &lines("l", 20, change))]);
    for (name, end, answered) in [
        // Union takes both sides of what would conflict: git's to say.
        ("a.log", 1, false),
        // Never merged, though the edits are far apart.
        ("a.lock", 18, true),
        ("a.svg", 18, true),
        ("a.txt", 18, true),
    ] {
        let answer = lab.one(
            &with(name, &[]),
            &with(name, &[(1, "one")]),
            &with(name, &[(end, "two")]),
        );
        assert_eq!(answer.is_some(), answered, "{name}: {answer:?}");
        if answered {
            assert_eq!(is_clean(&answer), name == "a.txt", "{name}: {answer:?}");
        }
    }
}

#[test]
fn attributes_come_from_where_a_merge_reads_them() {
    let mut lab = Lab::new();
    let ignored = lab.path().join(".gitattributes");
    std::fs::write(&ignored, "*.lock -merge\n").unwrap();
    git_in(lab.path(), &["add", ".gitattributes"]);
    std::fs::remove_file(&ignored).unwrap();
    let with = |change: &[(usize, &str)]| files(&[("a.lock", &lines("l", 20, change))]);
    let (base, one, two) = (with(&[]), with(&[(1, "one")]), with(&[(18, "two")]));
    // Only the index has it, and a merge does not look there.
    assert!(is_clean(&lab.one(&base, &one, &two)));

    // A pattern for the name a collision is given here, and not for its path.
    std::fs::write(&ignored, "0* -merge\n").unwrap();
    assert_eq!(lab.one(&base, &one, &two), None);
}

/// A file with a NUL byte is binary to git, unless an attribute says that it is
/// text, and then a CR before a LF does not count towards a rename.
#[test]
fn a_rename_that_only_an_attribute_makes_one_is_seen() {
    for attribute in ["* diff\n", "* -diff\n", ""] {
        let mut lab = Lab::new();
        std::fs::write(lab.path().join(".gitattributes"), attribute).unwrap();
        let keep = ("keep", "k\n");
        let crlf = "\0ab\r\ncdef\r\nmore of it\r\n";
        let base = files(&[("o", crlf), keep]);
        let renamed = files(&[("n", &crlf.replace('\r', "")), keep]);
        // `check` sees to it that these are left to git where it finds a rename.
        lab.one(&base, &renamed, &files(&[keep]));
        let edited = files(&[("o", &crlf.replace("cdef", "cdefg")), keep]);
        lab.one(&base, &renamed, &edited);
    }
}

#[test]
fn a_file_left_without_its_twin_may_still_be_renamed() {
    let mut lab = Lab::new();
    let x = lines("x", 20, &[]);
    let keep = ("keep", "k\n");
    let base = files(&[("d/a", &x), ("d/b", &x), keep]);
    let near = lines("x", 20, &[(4, "near")]);
    let as_near = lines("x", 20, &[(9, "naer")]);
    let side = files(&[("e/a", &x), ("e/one", &near), ("f/two", &as_near), keep]);
    let edited = lines("x", 20, &[(15, "edited")]);
    let other = files(&[("d/a", &x), ("d/b", &edited), keep]);
    assert_eq!(lab.one(&base, &side, &other), None);
}

#[test]
fn a_setting_is_read_as_git_reads_it() {
    let all = b"merge.x.driver\nd\0merge.renormalize\nfalse\0merge.renormalize\0diff.renames\n\0";
    assert_eq!(setting(all, "merge.renormalize"), Some(&b"true"[..]));
    assert_eq!(setting(all, "diff.renames"), Some(&b""[..]));
    assert_eq!(setting(all, "merge.x"), None);
    assert_eq!(setting(b"", "merge.default"), None);

    // Another file than the repository's own, as a system's settings are.
    let mut lab = Lab::new();
    let more = lab.path().join(".git").join("more");
    std::fs::write(&more, "[merge]\n\trenormalize\n").unwrap();
    git_in(lab.path(), &["config", "include.path", "more"]);
    let base = files(&[("a", "1\n")]);
    let (a, b) = lab.fork(&base, &files(&[("a", "2\n")]), &files(&[("a", "3\n")]));
    let deadline = Instant::now() + Duration::from_secs(60);
    assert_eq!(verdicts(&lab, &[(&a, &b)], deadline), [None]);
}

#[test]
fn settings_that_change_every_merge_leave_all_of_them_to_git() {
    for (key, value) in [("merge.renormalize", "true"), ("merge.default", "union")] {
        let mut lab = Lab::new();
        git_in(lab.path(), &["config", key, value]);
        let base = files(&[("a", "1\n")]);
        let (a, b) = lab.fork(&base, &files(&[("a", "2\n")]), &files(&[("a", "3\n")]));
        let deadline = Instant::now() + Duration::from_secs(60);
        assert_eq!(verdicts(&lab, &[(&a, &b)], deadline), [None], "{key}");
    }
}

#[test]
fn history_with_replaced_commits_is_left_to_git() {
    let mut lab = Lab::new();
    let base = files(&[("a", "1\n")]);
    let (a, b) = lab.fork(&base, &files(&[("a", "2\n")]), &files(&[("a", "3\n")]));
    let deadline = Instant::now() + Duration::from_secs(60);
    assert_eq!(
        verdicts(&lab, &[(&a, &b)], deadline),
        [conflicts_in(&["a"])]
    );
    git_in(lab.path(), &["replace", &a, &b]);
    assert_eq!(verdicts(&lab, &[(&a, &b)], deadline), [None]);
    // Packed, there is no file of its own to see.
    git_in(lab.path(), &["pack-refs", "--all"]);
    assert_eq!(verdicts(&lab, &[(&a, &b)], deadline), [None]);
}

#[test]
fn a_deadline_that_has_passed_gives_no_verdict() {
    let mut lab = Lab::new();
    let base = files(&[("a", "1\n")]);
    let (a, b) = lab.fork(&base, &files(&[("a", "2\n")]), &files(&[("a", "3\n")]));
    assert_eq!(verdicts(&lab, &[(&a, &b)], Instant::now()), [None]);
}

#[test]
fn a_merge_git_could_not_run_gives_no_verdict() {
    let mut lab = Lab::new();
    // Content no other test merges, so that no remembered answer covers it.
    let base = files(&[("a", "unrun 1\n")]);
    let (a, b) = lab.fork(
        &base,
        &files(&[("a", "unrun 2\n")]),
        &files(&[("a", "unrun 3\n")]),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    for refused in ["merge-tree", "check-attr", "rev-list"] {
        let answers = crate::engine::process::with_forced_spawn_failure_of(refused, || {
            verdicts(&lab, &[(&a, &b)], deadline)
        });
        assert_eq!(answers, [None], "{refused}");
    }
    // Once it can run, the refusals have not been remembered.
    assert_eq!(
        verdicts(&lab, &[(&a, &b)], deadline),
        [conflicts_in(&["a"])]
    );
}

#[test]
fn a_shared_collision_is_put_to_git_once_and_remembered() {
    let mut lab = Lab::new();
    let base = files(&[("shared", "remember 1\n")]);
    let root = lab.commit(&base, &[]);
    let sides = |lab: &mut Lab, text: &str| -> Vec<String> {
        (0..4)
            .map(|at| {
                let own = format!("own-{text}-{at}");
                let shared = format!("remember {text}\n");
                lab.commit(&files(&[("shared", &shared), (&own, "x\n")]), &[&root])
            })
            .collect()
    };
    let (left, right) = (sides(&mut lab, "left"), sides(&mut lab, "right"));
    let pairs: Vec<(String, String)> = left
        .iter()
        .flat_map(|a| right.iter().map(move |b| (a.clone(), b.clone())))
        .collect();
    let named: Vec<(&str, &str)> = pairs.iter().map(|(a, b)| (&a[..], &b[..])).collect();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut call = Call::start(lab.path(), &named, deadline).unwrap();
    let first = call.run(&named).unwrap();
    assert_eq!(
        call.planner.contents().len(),
        1,
        "sixteen pairs, one collision"
    );
    assert_eq!(first, vec![conflicts_in(&["shared"]); 16]);

    let again = crate::engine::process::with_forced_spawn_failure_of("merge-tree", || {
        verdicts(&lab, &named, deadline)
    });
    assert_eq!(again, first, "no merge was needed the second time");
}

#[test]
fn two_merge_bases_are_merged_first_and_more_are_left_to_git() {
    let mut lab = Lab::new();
    let text = |changes: &[(usize, &str)]| files(&[("f", &lines("f", 40, changes))]);
    let root = lab.commit(&text(&[]), &[]);
    let one = lab.commit(&text(&[(5, "one")]), &[&root]);
    let two = lab.commit(&text(&[(30, "two")]), &[&root]);
    let both = [(5, "one"), (30, "two")];
    let with = |line: usize, change: &'static str| {
        let mut changes = both.to_vec();
        changes.push((line, change));
        text(&changes)
    };
    // Each merges both, the other way round, and goes on.
    let a = lab.commit(&with(15, "a"), &[&one, &two]);
    let b = lab.commit(&with(20, "b"), &[&two, &one]);
    let c = lab.commit(&with(20, "c"), &[&two, &one]);
    let bases = git_stdout(lab.path(), &["merge-base", "--all", &a, &b]);
    assert_eq!(bases.lines().count(), 2, "not a criss-cross");
    let pairs = [(a.clone(), b.clone()), (b, c)];
    assert_eq!(lab.check(&pairs, "criss-cross"), [1, 1, 0, 0]);

    let three = lab.commit(&text(&[(10, "three")]), &[&root]);
    let a = lab.commit(&with(15, "a"), &[&one, &two, &three]);
    let b = lab.commit(&with(20, "b"), &[&three, &two, &one]);
    assert_eq!(lab.answers(&[(a, b)]), [None]);
}

/// The two merge bases left something different of `d/p`, and neither side has it.
/// Git keeps the original in the base it makes, and finds it renamed.
#[test]
fn what_two_merge_bases_disagree_on_may_have_been_renamed() {
    for mode in [SYMLINK, SUBMODULE] {
        let mut lab = Lab::new();
        let with = |some: &[(&str, &str)]| {
            let mut files = files(&[("keep", "k\n")]);
            for (path, content) in some {
                files.insert(path.to_string(), (mode, content.as_bytes().to_vec()));
            }
            files
        };
        let root = lab.commit(&with(&[("d/p", "one")]), &[]);
        let changed = lab.commit(&with(&[("d/p", "two")]), &[&root]);
        let deleted = lab.commit(&with(&[]), &[&root]);
        let a = lab.commit(&with(&[("q", "one")]), &[&changed, &deleted]);
        let b = lab.commit(&with(&[]), &[&changed, &deleted]);
        let pairs = [(a.clone(), b.clone()), (b, a)];
        assert_eq!(
            lab.check(&pairs, "disagreeing bases"),
            [0, 0, 2, 0],
            "{mode:o}"
        );
    }
}

/// Random histories in which two merge bases disagree on one entry, and the sides
/// drop it, restore it, or have something like it elsewhere.
fn fuzz_disagreeing_bases(seed: u64, count: usize) -> [usize; 4] {
    let mut random = Random::new(seed);
    let mut lab = Lab::new();
    let origin = lab.commit(&Files::new(), &[]);
    let mut pairs = Vec::new();
    for _ in 0..count {
        let mode = [FILE, SYMLINK, SUBMODULE][random.below(3)];
        let version = |at: usize| (mode, lines("p", 12, &[(at, "own")]).into_bytes());
        let plain = files(&[("keep", "k\n")]);
        let with = |path: &str, at: usize| {
            let mut files = plain.clone();
            files.insert(path.into(), version(at));
            files
        };
        let root = lab.commit(&with("d/p", 0), &[&origin]);
        let one = lab.commit(&with("d/p", 1), &[&root]);
        let other = match random.below(3) {
            0 => with("d/p", 2),
            _ => plain.clone(),
        };
        let two = lab.commit(&other, &[&root]);
        let mut side = |lab: &mut Lab, parents: &[&str]| {
            let mut files = match random.below(4) {
                0 => with("d/p", random.below(3)),
                1 => files_with(&plain, "d/other"),
                _ => plain.clone(),
            };
            if random.below(2) == 0 {
                let path = random.pick(&["q", "e/q", "d/q"]);
                files.insert(path.into(), version(random.below(4)));
            }
            lab.commit(&files, parents)
        };
        let a = side(&mut lab, &[&one, &two]);
        let b = side(&mut lab, &[&two, &one]);
        pairs.push((a, b));
    }
    lab.check(&pairs, &format!("seed {seed}, disagreeing bases"))
}

#[test]
fn disagreeing_merge_bases_get_the_verdict_git_gives_or_none() {
    let [clean, conflicting, left, _] = fuzz_disagreeing_bases(5, 600);
    assert!(
        clean + conflicting > 20 && left > 20,
        "{clean} {conflicting} {left}"
    );
}

/// Asked for a few heads at a time, the nearest common ancestors are the ones git
/// names when it is given all heads at once, also where there are several.
#[test]
fn common_ancestors_are_the_same_however_many_heads_a_call_names() {
    let mut random = Random::new(11);
    let (mut several, mut none) = (0, 0);
    for round in 0..12 {
        let mut lab = Lab::new();
        let mut ids: Vec<String> = Vec::new();
        for at in 0..26 {
            let mut parents: Vec<String> = Vec::new();
            match round % 3 {
                // Two histories that never meet.
                0 if at > 1 => parents.push(ids[at - 2].clone()),
                // Each commit merges two older ones that do not contain each other,
                // so two neighbours have two nearest common ancestors.
                1 if at > 2 => parents.extend([ids[at - 2].clone(), ids[at - 3].clone()]),
                2 if at > 0 => {
                    for _ in 0..1 + random.below(3) {
                        let parent = &ids[at - 1 - random.below(at.min(5))];
                        if !parents.contains(parent) {
                            parents.push(parent.clone());
                        }
                    }
                }
                _ => {}
            }
            let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
            ids.push(lab.commit(&files(&[("n", &format!("{at}\n"))]), &parents));
        }
        for count in [1, 2, 3, 5, 9] {
            let heads = &ids[ids.len() - count..];
            let mut args = vec!["merge-base", "--octopus", "--all"];
            args.extend(heads.iter().map(String::as_str));
            let limit = Duration::from_secs(60);
            let run = git_captured_with_stdin_timeout(lab.path(), &args, b"", limit).unwrap();
            let mut at_once: Vec<String> = String::from_utf8(run.stdout)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect();
            at_once.sort_unstable();
            several += usize::from(at_once.len() > 1);
            none += usize::from(at_once.is_empty());
            let heads: Vec<Oid> = heads
                .iter()
                .map(|id| Oid::from_hex(id.as_bytes()).unwrap())
                .collect();
            for per_call in [1, 2, 3, 7] {
                let found =
                    common_ancestors(lab.path(), &heads, per_call, Instant::now() + limit).unwrap();
                assert_eq!(found, at_once, "{per_call} of {count} at a time");
            }
        }
    }
    assert!(several > 10 && none > 10, "{several} {none}");
}

#[test]
fn merge_bases_are_the_ones_git_finds() {
    let mut random = Random::new(7);
    for _ in 0..4 {
        let mut lab = Lab::new();
        let mut ids: Vec<String> = Vec::new();
        for at in 0..40 {
            let mut parents: Vec<String> = Vec::new();
            if at > 1 {
                for _ in 0..1 + random.below(3) {
                    let parent = &ids[ids.len() - 1 - random.below(ids.len().min(8))];
                    if !parents.contains(parent) {
                        parents.push(parent.clone());
                    }
                }
            }
            let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
            ids.push(lab.commit(&files(&[("n", &format!("{at}\n"))]), &parents));
        }
        let heads: Vec<Oid> = ids[24..]
            .iter()
            .map(|id| Oid::from_hex(id.as_bytes()).unwrap())
            .collect();
        let deadline = Instant::now() + Duration::from_secs(60);
        let commits = history(lab.path(), &heads, deadline).unwrap();
        let found = plan::merge_bases(&commits, &heads);
        for i in 0..heads.len() {
            for j in i + 1..heads.len() {
                let (a, b) = (heads[i].to_string(), heads[j].to_string());
                let run = git_captured_with_stdin_timeout(
                    lab.path(),
                    &["merge-base", "--all", &a, &b],
                    b"",
                    Duration::from_secs(60),
                )
                .unwrap();
                let mut git: Vec<String> = String::from_utf8(run.stdout)
                    .unwrap()
                    .lines()
                    .map(str::to_string)
                    .collect();
                let mut mine: Vec<String> = found
                    .get(&(i, j))
                    .map(|bases| bases.iter().map(ToString::to_string).collect())
                    .unwrap_or_default();
                git.sort();
                mine.sort();
                assert_eq!(mine, git, "{a} {b}");
            }
        }
    }
}

/// A small xorshift generator, so a failing seed can be run again.
struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % limit
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }
}

const DIRECTORIES: [&str; 6] = ["", "a/", "a/s/", "b/", "c/d/", "c/"];
const NAMES: [&str; 4] = ["f", "g", "h", "new"];

fn random_text(random: &mut Random, kind: usize) -> String {
    (0..6 + random.below(6))
        .map(|line| match random.below(9) {
            0 => "}\n".to_string(),
            _ => format!("text {kind} line {line}\n"),
        })
        .collect()
}

fn random_base(random: &mut Random) -> Files {
    let mut files = Files::new();
    for _ in 0..14 {
        let path = format!("{}{}", random.pick(&DIRECTORIES), random.pick(&NAMES));
        let kind = random.below(11);
        let text = random_text(random, kind);
        files.entry(path).or_insert((FILE, text.into_bytes()));
    }
    files
}

fn edit(random: &mut Random, content: &[u8], times: usize) -> Vec<u8> {
    let text = String::from_utf8_lossy(content).into_owned();
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
    for _ in 0..times {
        if lines.is_empty() {
            break;
        }
        let at = random.below(lines.len());
        if random.below(2) == 0 {
            lines[at] = format!("edit {}\n", random.below(4));
        } else {
            lines.insert(at, format!("insert {}\n", random.below(4)));
        }
    }
    lines.concat().into_bytes()
}

/// Whether `path` would be a file and a directory at once.
fn clashes(files: &Files, path: &str) -> bool {
    files.keys().any(|other| {
        other.starts_with(&format!("{path}/")) || path.starts_with(&format!("{other}/"))
    })
}

/// One to five changes a person might make. `odd` adds links, submodules,
/// binary files, and files where directories were.
fn random_side(random: &mut Random, base: &Files, odd: bool) -> Files {
    let mut files = base.clone();
    for _ in 0..1 + random.below(5) {
        let paths: Vec<String> = files.keys().cloned().collect();
        if paths.is_empty() {
            break;
        }
        let path = paths[random.below(paths.len())].clone();
        let other = format!("{}{}", random.pick(&DIRECTORIES), random.pick(&NAMES));
        match random.below(if odd { 18 } else { 14 }) {
            0..=2 => {
                let entry = files.get_mut(&path).unwrap();
                entry.1 = edit(random, &entry.1.clone(), 1);
            }
            3 | 4 => {
                files.remove(&path);
            }
            5..=7 => {
                let (mode, content) = files.remove(&path).unwrap();
                let free = !files.contains_key(&other) && !clashes(&files, &other);
                let times = random.below(5);
                let to = if free { other } else { path };
                files.insert(to, (mode, edit(random, &content, times)));
            }
            8 | 9 => {
                let from = DIRECTORIES[1 + random.below(5)];
                let to = random.pick(&["m/", "b/", "n/s/", "c/d/"]);
                if !to.starts_with(from) && !from.starts_with(to) {
                    for path in paths.iter().filter(|p| p.starts_with(from)) {
                        let moved = format!("{to}{}", &path[from.len()..]);
                        if !files.contains_key(&moved) && !clashes(&files, &moved) {
                            if let Some(entry) = files.remove(path) {
                                files.insert(moved, entry);
                            }
                        }
                    }
                }
            }
            10 => {
                if !clashes(&files, &other) {
                    let new = edit(random, b"brand\nnew\nfile\n", 2);
                    files.entry(other).or_insert((FILE, new));
                }
            }
            11 => {
                let mode = &mut files.get_mut(&path).unwrap().0;
                *mode = match *mode {
                    FILE => EXECUTABLE,
                    EXECUTABLE => FILE,
                    other => other,
                };
            }
            12 => {
                // A copy, so that one file goes to two places.
                let entry = files[&path].clone();
                if !clashes(&files, &other) {
                    files.entry(other).or_insert(entry);
                }
            }
            13 => {
                let extra = format!("{}extra", random.pick(&DIRECTORIES));
                if !clashes(&files, &extra) {
                    let new = b"brand\nnew\nextra\n".to_vec();
                    files.entry(extra).or_insert((FILE, new));
                }
            }
            14 => {
                let target = format!("target {}", random.below(3));
                files.insert(path, (SYMLINK, target.into_bytes()));
            }
            15 => {
                let commit = format!("commit {}", random.below(3));
                files.insert(path, (SUBMODULE, commit.into_bytes()));
            }
            16 => {
                let (_, content) = files.remove(&path).unwrap();
                files.insert(format!("{path}/in"), (FILE, content));
            }
            _ => {
                let mut binary = vec![0u8; 64];
                binary[random.below(64)] = 1;
                files.insert(path, (FILE, binary));
            }
        }
    }
    files
}

/// `count` random pairs of one kind of history against git: clean, conflicting
/// left to git, and left to it for nothing.
fn fuzz(seed: u64, count: usize, odd: bool, criss_cross: bool) -> [usize; 4] {
    let mut random = Random::new(seed);
    let mut lab = Lab::new();
    // A common root lets every pair be asked about in one call, as lanes are.
    let root = lab.commit(&Files::new(), &[]);
    let mut pairs = Vec::new();
    for _ in 0..count {
        let base = random_base(&mut random);
        let start = lab.commit(&base, &[&root]);
        let a = random_side(&mut random, &base, odd);
        let b = random_side(&mut random, &base, odd);
        let (a_id, b_id) = (lab.commit(&a, &[&start]), lab.commit(&b, &[&start]));
        if !criss_cross {
            pairs.push((a_id, b_id));
            continue;
        }
        let x = random_side(&mut random, &a, odd);
        let from = if random.below(2) == 0 { &a } else { &b };
        let y = random_side(&mut random, from, odd);
        pairs.push((
            lab.commit(&x, &[&a_id, &b_id]),
            lab.commit(&y, &[&b_id, &a_id]),
        ));
    }
    let label = format!("seed {seed}, odd {odd}, criss-cross {criss_cross}");
    let counts = lab.check(&pairs, &label);
    println!("{label}: clean, conflicting, left to git, for nothing {counts:?}");
    counts
}

/// `count` relatives of each input in [`once_wrong`]: a few of the changes a
/// person might make, to the base (and so to every side) and to each side.
fn fuzz_relatives(seed: u64, count: usize) -> [usize; 4] {
    let mut random = Random::new(seed);
    let mut all = [0; 4];
    for (what, case) in once_wrong() {
        let mut lab = Lab::new();
        let root = lab.commit(&Files::new(), &[]);
        let mut pairs = Vec::new();
        for _ in 0..count {
            let [mut base, mut a, mut b] = case.clone();
            // Something that moves about beside what the case is about.
            for (path, entry) in random_base(&mut random).into_iter().take(random.below(5)) {
                let path = format!("beside/{path}");
                for side in [&mut base, &mut a, &mut b] {
                    if !clashes(side, &path) {
                        side.entry(path.clone()).or_insert_with(|| entry.clone());
                    }
                }
            }
            if random.below(3) > 0 {
                a = random_side(&mut random, &a, false);
            }
            if random.below(3) > 0 {
                b = random_side(&mut random, &b, false);
            }
            let start = lab.commit(&base, &[&root]);
            pairs.push((lab.commit(&a, &[&start]), lab.commit(&b, &[&start])));
        }
        let counts = lab.check(&pairs, &format!("seed {seed}, {what}"));
        for (sum, count) in all.iter_mut().zip(counts) {
            *sum += count;
        }
    }
    println!("seed {seed}, relatives: clean, conflicting, left to git, for nothing {all:?}");
    all
}

#[test]
fn relatives_of_inputs_that_once_went_wrong_get_gits_answer_or_none() {
    // Nearly all of these hang on a rename. `check` compares the few that do not.
    let [clean, conflicting, left, _] = fuzz_relatives(4, 30);
    assert!(
        clean + conflicting > 10 && left > 100,
        "{clean} {conflicting} {left}"
    );
}

#[test]
fn random_merges_get_the_verdict_git_gives() {
    let [clean, conflicting, left, for_nothing] = fuzz(1, 400, false, false);
    assert!(left > 30, "too few of these hang on a rename");
    // Files that are alike and not a rename, and conflicts git names no path for.
    assert!(for_nothing < 20, "{for_nothing} left to git for nothing");
    assert!(clean > 30 && conflicting > 30, "{clean} {conflicting}");
}

#[test]
fn random_merges_with_odd_entries_get_the_verdict_git_gives_or_none() {
    let [clean, conflicting, left, _] = fuzz(2, 500, true, false);
    assert!(clean > 25 && conflicting > 25, "{clean} {conflicting}");
    assert!(left > 0, "no odd entry met another");
}

#[test]
fn random_criss_cross_merges_get_the_verdict_git_gives_or_none() {
    let [clean, conflicting, ..] = fuzz(3, 160, false, true);
    assert!(clean + conflicting > 25, "{clean} {conflicting}");
}

#[test]
#[ignore = "thousands of merges: run it after changing the planner"]
fn many_random_merges_get_the_verdict_git_gives() {
    // Another range to look further: `MERGE_FUZZ_SEED=200`.
    let from = std::env::var("MERGE_FUZZ_SEED").map_or(100, |seed| seed.parse().unwrap());
    for seed in from..from + 4 {
        fuzz_relatives(seed, 150);
        fuzz_disagreeing_bases(seed, 1000);
        fuzz(seed, 100, true, true);
        fuzz(seed, 1000, false, false);
        fuzz(seed, 1000, true, false);
        fuzz(seed, 200, false, true);
    }
}
