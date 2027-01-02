// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The cases of `patchBuilder.test.ts`, `gitApply.contract.test.ts`,
//! `noNewlineSelection.contract.test.ts` and `selectivePatchPlacement.test.ts`.
//! The last three apply what is built here with real Git.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde::Deserialize;

use super::*;

fn parse(text: &str) -> ParsedDiff {
    ParsedDiff::parse(Arc::from(text))
}

fn rows(diff: &ParsedDiff, kinds: &[LineKind]) -> BTreeSet<usize> {
    (0..diff.lines.len())
        .filter(|at| kinds.contains(&diff.lines[*at].kind))
        .collect()
}

fn changes(diff: &ParsedDiff) -> BTreeSet<usize> {
    rows(diff, &[LineKind::Add, LineKind::Del])
}

fn hunk_rows(diff: &ParsedDiff) -> Vec<usize> {
    (0..diff.lines.len())
        .filter(|at| is_hunk_header(diff, *at))
        .collect()
}

const SAMPLE: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,4 +1,5 @@\n fn main() {\n-    old();\n+    new();\n+    extra();\n }";

#[test]
fn hunk_headers_are_read_and_left_out_counts_are_one() {
    let n = |old_start, old_lines, new_start, new_lines| HunkNumbers {
        old_start,
        old_lines,
        new_start,
        new_lines,
    };
    assert_eq!(
        parse_hunk_header_numbers("@@ -3,4 +9,2 @@ fn main()"),
        n(3, 4, 9, 2)
    );
    assert_eq!(parse_hunk_header_numbers("@@ -1 +1 @@"), n(1, 1, 1, 1));
    assert_eq!(parse_hunk_header_numbers("@@ nonsense"), n(1, 0, 1, 0));
}

#[test]
fn only_a_file_that_is_in_the_index_and_on_disk_can_lose_a_hunk() {
    let id = |head: &[&str]| {
        discardable_worktree_id(&parse(&format!("{}\n@@ -1 +1 @@\n-a\n+b", head.join("\n"))))
    };
    let git = "diff --git a/f b/f";
    assert_eq!(
        id(&[git, "index 422c2b7..19ad5dd 100644", "--- a/f", "+++ b/f"]).as_deref(),
        Some("19ad5dd")
    );
    assert_eq!(
        id(&[git, "index 0000000..19ad5dd", "--- /dev/null", "+++ b/f"]),
        None
    );
    assert_eq!(
        id(&[git, "index 422c2b7..0000000", "--- a/f", "+++ /dev/null"]),
        None
    );
    assert_eq!(id(&["--- /dev/null", "+++ b/f"]), None);
    assert_eq!(
        id(&["index 422c2b7,19ad5dd..0000000", "--- a/f", "+++ b/f"]),
        None
    );
    assert_eq!(id(&["--- a/f", "+++ b/f"]), None);
}

#[test]
fn the_index_id_is_the_side_that_is_changed() {
    let ids = |head: &str| {
        let diff = parse(&format!(
            "diff --git a/f b/f\n{head}\n@@ -1,1 +1,2 @@\n a\n+b"
        ));
        (shown_index_id(&diff, true), shown_index_id(&diff, false))
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    let paths = "--- a/f\n+++ b/f";
    assert_eq!(
        ids(&format!("index 422c2b7..19ad5dd 100644\n{paths}")),
        pair("422c2b7", "19ad5dd")
    );
    assert_eq!(
        ids(&format!("index 422c2b7..19ad5dd\n{paths}")),
        pair("422c2b7", "19ad5dd")
    );
    assert_eq!(
        ids("new file mode 100644\n--- /dev/null\n+++ b/f"),
        pair("0000000", "")
    );
    assert_eq!(ids(paths), pair("", ""));
    assert_eq!(
        ids(&format!("index 422c2b7,19ad5dd..0000000\n{paths}")),
        pair("", "")
    );
    let content = parse("--- a/f\n+++ b/f\n@@ -1,1 +1,1 @@\nindex 1111111..2222222\n");
    assert_eq!(
        shown_index_id(&content, true),
        "",
        "a line of the file is not a header"
    );
}

#[test]
fn the_selected_rows_are_marked_and_nothing_selected_is_no_patch() {
    let diff = parse(SAMPLE);
    let patch = build_file_patch_from_lines(&diff, "WRONG/path.rs", &rows(&diff, &[LineKind::Add]))
        .expect("patch");
    assert_eq!(
        (patch.old_path.as_str(), patch.new_path.as_str()),
        ("src/a.rs", "src/a.rs")
    );
    assert_eq!(patch.hunks.len(), 1);
    let picked: Vec<_> = patch.hunks[0]
        .lines
        .iter()
        .filter(|l| l.is_selected)
        .collect();
    assert!(picked.iter().all(|l| l.line_type == DiffLineType::Addition));
    assert_eq!(picked[0].content, "    new();");
    assert_eq!(picked[1].content, "    extra();");
    let none = build_file_patch_from_lines(&diff, "src/a.rs", &BTreeSet::new());
    assert_eq!(none, None);
    let context = rows(&diff, &[LineKind::Context]);
    assert_eq!(
        build_file_patch_from_lines(&diff, "src/a.rs", &context),
        None
    );
}

#[test]
fn a_carriage_return_and_a_missing_newline_are_kept() {
    let diff = parse("@@ -1,3 +1,3 @@\n-a\r\n+beta\r\n ctx\r\n");
    let patch = build_file_patch_from_lines(&diff, "f", &changes(&diff)).expect("patch");
    let text: Vec<_> = patch.hunks[0]
        .lines
        .iter()
        .map(|l| l.content.as_str())
        .collect();
    assert_eq!(text, ["a\r", "beta\r", "ctx\r"]);
    let marker = "\\ No newline at end of file";
    let diff = parse(&format!(
        "@@ -1,2 +1,2 @@\n-old tail\n{marker}\n+new tail\n{marker}"
    ));
    let patch = build_file_patch_from_lines(&diff, "f", &changes(&diff)).expect("patch");
    assert!(patch.hunks[0].lines.iter().all(|l| l.no_newline));
}

#[test]
fn paths_come_from_the_headers_when_there_are_any() {
    let paths = |text: &str, given: &str| {
        let diff = parse(text);
        let patch = build_file_patch_from_lines(&diff, given, &changes(&diff)).expect("patch");
        (patch.old_path, patch.new_path)
    };
    let both = |path: &str| (path.to_string(), path.to_string());
    let hunk = "@@ -1 +1 @@\n-old\n+new\n";
    assert_eq!(
        paths(&format!("--- a/a/real.rs\n+++ b/a/real.rs\n{hunk}"), "x"),
        both("a/real.rs"),
        "one prefix goes, a folder called a stays"
    );
    let quoted = r#""a/uni\303\251\360\237\216\211.txt""#;
    assert_eq!(
        paths(
            &format!(
                "--- {quoted}\n+++ {}\n{hunk}",
                quoted.replace("\"a/", "\"b/")
            ),
            "x"
        ),
        both("unié🎉.txt")
    );
    assert_eq!(paths(hunk, "a/plain.txt"), both("a/plain.txt"));
    let dated = format!("--- a/t.txt\t2026-01-01 00:00\n+++ b/t.txt\t2026-08-24 00:00\n{hunk}");
    assert_eq!(paths(&dated, "x"), both("t.txt"));
    assert_eq!(
        paths("@@ -1,2 +0,0 @@\n-bye\n-world\n", "gone.txt"),
        ("gone.txt".into(), "/dev/null".into())
    );
    assert_eq!(
        paths(
            "--- /dev/null\n+++ b/fresh.txt\n@@ -0,0 +1,2 @@\n+a\n+b",
            "x"
        ),
        ("/dev/null".into(), "fresh.txt".into())
    );
    let partial = parse("--- a/live.txt\n+++ b/live.txt\n@@ -1,2 +1,2 @@\n keep\n-drop\n+more\n");
    let patch = build_file_patch_from_lines(&partial, "x", &rows(&partial, &[LineKind::Del]));
    assert_eq!(patch.expect("patch").new_path, "live.txt");
}

fn staged_text(raw: &str, kinds: &[LineKind]) -> String {
    let diff = parse(raw);
    let patch = build_file_patch_from_lines(&diff, "f.txt", &rows(&diff, kinds)).expect("patch");
    serialize_selective_patch(&patch, true)
}

#[test]
fn the_missing_newline_marker_follows_the_last_line_of_its_side() {
    let both = [LineKind::Add, LineKind::Del];
    let head = "--- a/eof.txt\n+++ b/eof.txt\n";
    let none = "\\ No newline at end of file\n";
    let case = |body: &str, kinds: &[LineKind], want: &str| {
        assert_eq!(
            staged_text(&format!("{head}{body}"), kinds),
            format!("{head}{want}")
        );
    };
    let edit = format!("@@ -1,2 +1,2 @@\n shared\n-old tail\n{none}+new tail\n{none}");
    case(&edit, &both, &edit);
    case(
        &format!("@@ -1,2 +1,2 @@\n keep\n-gone tail\n{none}+kept tail\n"),
        &[LineKind::Del],
        &format!("@@ -1,2 +1,1 @@\n keep\n-gone tail\n{none}"),
    );
    case(
        &format!("@@ -1,3 +1,3 @@\n-old\n+new\n tail\n{none}"),
        &both,
        &format!("@@ -1,2 +1,2 @@\n-old\n+new\n tail\n{none}"),
    );
    case(
        &format!("@@ -1,2 +1,2 @@\n-old\n+new\n tail\n{none}"),
        &[LineKind::Add],
        &format!("@@ -1,2 +1,3 @@\n old\n+new\n tail\n{none}"),
    );
    let two = format!("@@ -1,2 +1,2 @@\n-a\n+b\n same\n@@ -9,2 +9,2 @@\n-x\n+y\n tail\n{none}");
    case(&two, &both, &two);
    let solo = format!("@@ -1,1 +1,1 @@\n-solo\n{none}+solo too\n{none}");
    case(&solo, &both, &solo);
}

#[test]
fn a_deleted_file_crlf_and_unstaging_are_written_as_git_wants_them() {
    let both = [LineKind::Add, LineKind::Del];
    let gone = "--- a/gone.txt\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-bye\n-cruel world\n";
    assert_eq!(staged_text(gone, &both), gone);
    let crlf = "--- a/c\n+++ b/c\n@@ -1,2 +1,2 @@\n-alpha\r\n+omega\r\n keep\r\n";
    assert_eq!(staged_text(crlf, &both), crlf);
    let diff = parse("--- a/u\n+++ b/u\n@@ -1,1 +1,2 @@\n base\n+added by me\n");
    let patch = build_file_patch_from_lines(&diff, "u", &changes(&diff)).expect("patch");
    assert_eq!(
        serialize_selective_patch(&patch, false),
        "--- a/u\n+++ b/u\n@@ -1,2 +1,1 @@\n base\n-added by me\n"
    );
}

/// The backend's builder reads the same file, so a difference fails one side.
#[test]
fn the_patches_shared_with_the_backend_builder_match() {
    #[derive(Deserialize)]
    struct Case {
        is_staging: bool,
        file_patch: FilePatch,
        patch: String,
    }
    let text = include_str!("../../../../../../src-tauri/src/diff/fixtures/selective_patches.json");
    let cases: Vec<Case> = serde_json::from_str(text).expect("cases");
    assert_eq!(cases.len(), 16);
    for case in cases {
        assert_eq!(
            serialize_selective_patch(&case.file_patch, case.is_staging),
            case.patch
        );
    }
}

fn try_git(folder: &Path, args: &[&str], input: &str) -> Result<String, String> {
    use std::io::Write;
    let mut child = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("git runs");
    let mut stdin = child.stdin.take().expect("stdin");
    // Git may stop reading before the end, and then its own error says why.
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let output = child.wait_with_output().expect("git ends");
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

fn git(folder: &Path, args: &[&str]) -> String {
    try_git(folder, args, "").unwrap_or_else(|error| panic!("git {args:?}: {error}"))
}

fn repo() -> tempfile::TempDir {
    let folder = tempfile::tempdir().expect("folder");
    git(folder.path(), &["init", "-q", "-b", "main"]);
    folder
}

fn write(folder: &Path, text: &str) {
    std::fs::write(folder.join("f"), text).expect("write");
}

/// `head` in the last commit, `index` in the index, `tree` on disk.
fn state(folder: &Path, head: &str, index: &str, tree: &str) {
    write(folder, head);
    git(folder, &["add", "f"]);
    git(folder, &["commit", "-q", "--allow-empty", "-m", "x"]);
    write(folder, index);
    git(folder, &["add", "f"]);
    write(folder, tree);
}

fn apply(folder: &Path, patch: &str) {
    let args = ["apply", "--cached", "--unidiff-zero", "--recount", "-"];
    try_git(folder, &args, patch).unwrap_or_else(|error| panic!("{error}\n{patch}"));
}

fn diff_of(folder: &Path, staged: bool, context: usize) -> ParsedDiff {
    let context = format!("-U{context}");
    let mut args = vec!["diff", &context];
    if staged {
        args.push("--cached");
    }
    args.extend(["--", "f"]);
    parse(&git(folder, &args))
}

fn lines_of(lines: &[String]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn numbered(name: &str, count: usize) -> Vec<String> {
    (0..count).map(|at| format!("{name} {at}")).collect()
}

fn block() -> Vec<String> {
    [
        "{",
        "  a();",
        "  b();",
        "  c();",
        "  value();",
        "  d();",
        "  e();",
        "  f();",
        "}",
    ]
    .map(String::from)
    .to_vec()
}

/// A hunk left out must not send a later one to another copy of its lines.
#[test]
fn a_hunk_lands_on_the_lines_that_were_shown() {
    let folder = repo();
    let at = folder.path();
    let base = [
        numbered("top", 120),
        block(),
        numbered("mid", 91),
        block(),
        numbered("end", 100),
    ]
    .concat();
    let late = 120 + 9 + 91 + 4;
    let mut changed = base.clone();
    changed[late] = "  CHANGED();".into();

    // An earlier hunk that adds lines is left out.
    let mut tree = changed.clone();
    tree.splice(2..2, numbered("new", 100));
    state(at, &lines_of(&base), &lines_of(&base), &lines_of(&tree));
    let diff = diff_of(at, false, 3);
    let last = *hunk_rows(&diff).last().expect("hunk");
    let patch = build_file_patch_for_hunk(&diff, "f", last).expect("patch");
    apply(at, &serialize_selective_patch(&patch, true));
    assert_eq!(git(at, &["show", ":f"]), lines_of(&changed));

    // An earlier hunk that removes lines is left out.
    let mut tree = changed.clone();
    tree.drain(5..105);
    state(at, &lines_of(&base), &lines_of(&base), &lines_of(&tree));
    let diff = diff_of(at, false, 3);
    let last = *hunk_rows(&diff).last().expect("hunk");
    let patch = build_file_patch_for_hunk(&diff, "f", last).expect("patch");
    apply(at, &serialize_selective_patch(&patch, true));
    assert_eq!(git(at, &["show", ":f"]), lines_of(&changed));

    // Two hunks are unstaged, the first of which changes the line count.
    let mut index = changed.clone();
    index.splice(2..2, numbered("new", 100));
    state(at, &lines_of(&base), &lines_of(&index), &lines_of(&index));
    let diff = diff_of(at, true, 3);
    let patch = build_file_patch_from_lines(&diff, "f", &changes(&diff)).expect("patch");
    apply(at, &serialize_selective_patch(&patch, false));
    assert_eq!(git(at, &["show", ":f"]), lines_of(&base));
}

/// What the index must hold, worked out from the selection without a patch.
fn expected(diff: &ParsedDiff, selected: &BTreeSet<usize>, staging: bool, base: &[&str]) -> String {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut from = 0;
    for (at, line) in diff.lines.iter().enumerate() {
        if is_hunk_header(diff, at) {
            let n = parse_hunk_header_numbers(diff.content(at));
            let (start, count) = if staging {
                (n.old_start, n.old_lines)
            } else {
                (n.new_start, n.new_lines)
            };
            let to = if count == 0 { start } else { start - 1 } as usize;
            out.extend(
                base.get(from..to)
                    .unwrap_or_default()
                    .iter()
                    .map(|l| (l.to_string(), true)),
            );
            from = to;
            continue;
        }
        let in_base = match line.kind {
            LineKind::Context => true,
            LineKind::Add => !staging,
            LineKind::Del => staging,
            _ => continue,
        };
        if in_base != selected.contains(&at) {
            out.push((diff.body(at).to_string(), !line.no_newline));
        }
        from += usize::from(in_base);
    }
    out.extend(
        base.get(from..)
            .unwrap_or_default()
            .iter()
            .map(|l| (l.to_string(), true)),
    );
    let last = out.len().saturating_sub(1);
    out.iter()
        .enumerate()
        .map(|(at, (text, newline))| {
            format!("{text}{}", if at < last || *newline { "\n" } else { "" })
        })
        .collect()
}

#[test]
fn every_selection_of_a_file_without_a_last_newline_gives_the_bytes_it_should() {
    let folder = repo();
    let at = folder.path();
    let pairs = [
        ("b\nc", "b\nb\nb"),
        ("a\nb", "c\nc\nc\n"),
        ("c", "c\nc\na\n"),
        ("b", "b\na"),
        ("a\nb", "b\nc\na"),
        ("a\nx\n", "a\nx\ny"),
        ("a\n", "a"),
        ("a", "a\n"),
        ("one\ntwo\nthree", "ONE\ntwo\nthree"),
        ("a\r\nb", "a\r\nB\r\nc"),
    ];
    for (old, new) in pairs {
        for staging in [true, false] {
            let before = if staging { old } else { new };
            state(at, old, before, new);
            let diff = diff_of(at, !staging, 3);
            let changed: Vec<usize> = changes(&diff).into_iter().collect();
            for mask in 1..1usize << changed.len() {
                let selected: BTreeSet<usize> = changed
                    .iter()
                    .enumerate()
                    .filter(|(bit, _)| mask & (1 << bit) != 0)
                    .map(|(_, line)| *line)
                    .collect();
                let patch = build_file_patch_from_lines(&diff, "f", &selected).expect("patch");
                write(at, before);
                git(at, &["add", "f"]);
                apply(at, &serialize_selective_patch(&patch, staging));
                assert_eq!(
                    git(at, &["show", ":f"]),
                    expected(&diff, &selected, staging, &[]),
                    "{old:?} to {new:?}, staging {staging}, rows {selected:?}"
                );
            }
        }
    }
}

/// Files of few distinct lines, so nearly every hunk would also fit elsewhere.
#[test]
fn any_selection_in_a_file_of_repeated_lines_lands_where_it_belongs() {
    let mut seed = 20_261_222u64;
    let mut random = |below: u64| {
        seed = seed * 48_271 % 2_147_483_647;
        (seed % below) as usize
    };
    let folder = repo();
    let at = folder.path();
    let words = ["{", "}", "  a();", ""];
    let mut judged = 0;
    for round in 0..40 {
        let staging = round % 2 == 0;
        let head: Vec<String> = (0..20 + random(40))
            .map(|_| words[random(4)].to_string())
            .collect();
        let mut next = Vec::new();
        for old in &head {
            match random(16) {
                0 => {}
                1 => next.extend([words[random(4)].to_string(), old.clone()]),
                2 => next.push(format!("changed {}", random(3))),
                _ => next.push(old.clone()),
            }
        }
        if head == next {
            continue;
        }
        let base = if staging { &head } else { &next };
        state(at, &lines_of(&head), &lines_of(base), &lines_of(&next));
        let diff = diff_of(at, !staging, random(4));
        let picked: BTreeSet<usize> = changes(&diff)
            .into_iter()
            .filter(|_| random(2) == 0)
            .collect();
        let Some(patch) = build_file_patch_from_lines(&diff, "f", &picked) else {
            continue;
        };
        apply(at, &serialize_selective_patch(&patch, staging));
        let base: Vec<&str> = base.iter().map(String::as_str).collect();
        assert_eq!(
            git(at, &["show", ":f"]),
            expected(&diff, &picked, staging, &base)
        );
        judged += 1;
    }
    assert!(judged > 30, "{judged}");
}

#[test]
fn a_whole_file_can_be_created_and_deleted() {
    let folder = repo();
    let at = folder.path();
    state(at, "a\nb\n", "a\nb\n", "a\nb\n");
    std::fs::remove_file(at.join("f")).expect("removed");
    let diff = diff_of(at, false, 3);
    let patch = build_file_patch_from_lines(&diff, "f", &changes(&diff)).expect("patch");
    apply(at, &serialize_selective_patch(&patch, true));
    assert_eq!(git(at, &["ls-files", "f"]), "");
    let diff = parse("diff --git a/n b/n\nnew file mode 100644\n--- /dev/null\n+++ b/n\n@@ -0,0 +1,2 @@\n+one\n+two\n");
    let last = BTreeSet::from([diff.lines.len() - 1]);
    let patch = build_file_patch_from_lines(&diff, "n", &last).expect("patch");
    apply(at, &serialize_selective_patch(&patch, true));
    assert_eq!(git(at, &["show", ":n"]), "two\n");
}
