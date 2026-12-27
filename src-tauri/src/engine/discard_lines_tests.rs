// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::Path;

use super::*;
use crate::diff::{UnifiedDiffHunk, UnifiedDiffLine};
use crate::engine::git_cli::git_text;
use crate::test_support::git_in;

const FILE: &str = "notes one.txt";

fn repo(content: &str) -> tempfile::TempDir {
    let dir = crate::test_support::git_repo();
    git_in(dir.path(), &["config", "core.autocrlf", "false"]);
    write(dir.path(), content);
    git_in(dir.path(), &["add", "-A"]);
    git_in(dir.path(), &["commit", "-q", "-m", "base"]);
    dir
}

fn write(root: &Path, content: &str) {
    std::fs::write(root.join(FILE), content).unwrap();
}

fn read(root: &Path) -> String {
    std::fs::read_to_string(root.join(FILE)).unwrap()
}

fn root(dir: &tempfile::TempDir) -> &str {
    dir.path().to_str().unwrap()
}

/// What the page sends: Git's own diff with the changed rows whose text is in
/// `chosen` selected (as `+text` or `-text`), and the id of its new side.
fn shown(dir: &Path, chosen: &[&str]) -> (FilePatch, String) {
    let diff = git_text(dir, &["diff", "--", FILE]).unwrap();
    let mut id = String::new();
    let mut hunks: Vec<UnifiedDiffHunk> = Vec::new();
    for row in diff.split_terminator('\n') {
        if let Some(ids) = row.strip_prefix("index ") {
            let (_, new) = ids.split(' ').next().unwrap().split_once("..").unwrap();
            id = new.to_string();
        } else if let Some(ranges) = row.strip_prefix("@@ -") {
            let (old, new) = ranges
                .split(" @@")
                .next()
                .unwrap()
                .split_once(" +")
                .unwrap();
            let range = |text: &str| {
                let (start, count) = text.split_once(',').unwrap_or((text, "1"));
                (start.parse::<u32>().unwrap(), count.parse::<u32>().unwrap())
            };
            let ((old_start, old_lines), (new_start, new_lines)) = (range(old), range(new));
            hunks.push(UnifiedDiffHunk {
                old_start,
                old_lines,
                new_start,
                new_lines,
                header: row.to_string(),
                lines: Vec::new(),
            });
        } else if let Some(hunk) = hunks.last_mut() {
            let line_type = match row.as_bytes()[0] {
                b'+' => DiffLineType::Addition,
                b'-' => DiffLineType::Deletion,
                b'\\' => {
                    hunk.lines.last_mut().unwrap().no_newline = true;
                    continue;
                }
                _ => DiffLineType::Context,
            };
            hunk.lines.push(UnifiedDiffLine {
                line_type,
                old_line_no: None,
                new_line_no: None,
                content: row[1..].to_string(),
                is_selected: chosen.contains(&row),
                no_newline: false,
            });
        }
    }
    let patch = FilePatch {
        old_path: FILE.into(),
        new_path: FILE.into(),
        hunks,
    };
    (patch, id)
}

fn discard_chosen(dir: &tempfile::TempDir, chosen: &[&str]) -> Result<String, CommandError> {
    let (patch, id) = shown(dir.path(), chosen);
    discard(root(dir), &patch, &id)
}

fn undo_token(dir: &tempfile::TempDir, token: &str) -> Result<(), CommandError> {
    undo(root(dir), &find(root(dir), token)?)
}

#[test]
fn a_part_of_a_hunk_goes_and_undo_brings_exactly_it_back() {
    let dir = repo("1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15");
    let edited = "new\n1\n2\nadded a\nadded b  \n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\nend";
    // Whitespace fixing is configured, and must not touch what comes back.
    git_in(dir.path(), &["config", "apply.whitespace", "fix"]);
    for (chosen, left) in [
        // The unselected additions around it stay.
        (
            &["+added b  "][..],
            "new\n1\n2\nadded a\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\nend",
        ),
        // A removed line comes back while its replacement stays.
        (
            &["-3", "+added b  "],
            "new\n1\n2\n3\nadded a\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\nend",
        ),
        // The last line, which has no newline, in the second hunk only.
        (
            &["-15", "+end"],
            "new\n1\n2\nadded a\nadded b  \n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15",
        ),
    ] {
        write(dir.path(), edited);
        let token = discard_chosen(&dir, chosen).unwrap();
        assert_eq!(read(dir.path()), left, "{chosen:?}");
        undo_token(&dir, &token).unwrap();
        assert_eq!(read(dir.path()), edited, "{chosen:?}");
        assert!(undo_token(&dir, &token).is_err(), "an undo runs once");
    }
}

#[test]
fn the_selected_copy_of_a_repeated_block_is_the_one_that_changes() {
    let block = "{\n a\n b\n c\n}\n";
    let dir = repo(&block.repeat(4));
    let with = |copies: [bool; 4]| -> String {
        copies
            .iter()
            .map(|added| block.replace(" b\n", if *added { " b\n x\n" } else { " b\n" }))
            .collect()
    };
    write(dir.path(), &with([true, false, false, true]));
    let (mut patch, id) = shown(dir.path(), &["+ x"]);
    for line in &mut patch.hunks[0].lines {
        line.is_selected = false;
    }
    let token = discard(root(&dir), &patch, &id).unwrap();
    assert_eq!(read(dir.path()), with([true, false, false, false]));
    undo_token(&dir, &token).unwrap();
    assert_eq!(read(dir.path()), with([true, false, false, true]));
}

#[test]
fn a_file_changed_after_the_diff_is_left_alone() {
    let dir = repo("a\nb\n");
    write(dir.path(), "a\nx\nb\n");
    let (patch, id) = shown(dir.path(), &["+x"]);
    write(dir.path(), "a\nx\nb\nmore\n");
    let refused = discard(root(&dir), &patch, &id).unwrap_err();
    assert!(refused.contains("Nothing was changed"), "{refused:?}");
    for unsaid in ["", "000", "0000000"] {
        assert!(discard(root(&dir), &patch, unsaid).is_err(), "{unsaid:?}");
    }
    assert_eq!(read(dir.path()), "a\nx\nb\nmore\n");
}

#[test]
fn a_refused_undo_keeps_newer_edits_names_the_lines_and_can_be_tried_again() {
    let dir = repo("a\nb\n");
    write(dir.path(), "a\nx\nb\n");
    let token = discard_chosen(&dir, &["+x"]).unwrap();
    write(dir.path(), "a\nb\nlater\n");
    let refused = undo_token(&dir, &token).unwrap_err();
    assert_eq!(read(dir.path()), "a\nb\nlater\n");
    let oid = token.split(':').next().unwrap();
    assert!(
        refused.contains(&format!("git cat-file -p {oid}")),
        "{refused:?}"
    );
    assert!(git_text(dir.path(), &["cat-file", "-p", oid])
        .unwrap()
        .contains("-x\n"));
    write(dir.path(), "a\nb\n");
    undo_token(&dir, &token).unwrap();
    assert_eq!(read(dir.path()), "a\nx\nb\n");
}

#[test]
fn two_discards_are_undone_last_first() {
    let dir = repo("a\nb\n");
    write(dir.path(), "x\na\ny\nb\n");
    let first = discard_chosen(&dir, &["+x"]).unwrap();
    let second = discard_chosen(&dir, &["+y"]).unwrap();
    assert_eq!(read(dir.path()), "a\nb\n");
    assert!(undo_token(&dir, &first).is_err());
    undo_token(&dir, &second).unwrap();
    undo_token(&dir, &first).unwrap();
    assert_eq!(read(dir.path()), "x\na\ny\nb\n");
}

#[test]
fn a_token_is_only_good_in_its_own_repository() {
    let (dir, other) = (repo("a\n"), repo("a\n"));
    write(dir.path(), "a\nx\n");
    let token = discard_chosen(&dir, &["+x"]).unwrap();
    assert!(find(root(&other), &token).is_err());
    assert!(find(root(&dir), "nonsense").is_err());
    find(root(&dir), &token).unwrap();
}

#[test]
fn what_cannot_come_back_as_it_was_is_refused() {
    let dir = repo("a\nb\n");
    write(dir.path(), "a\n");
    let (patch, id) = shown(dir.path(), &["-b"]);

    let mut unreadable = patch.clone();
    unreadable.hunks[0].lines[1].content = "\u{FFFD}".into();
    let mut renamed = patch.clone();
    renamed.old_path = "other.txt".into();
    let mut added = patch.clone();
    added.old_path = "/dev/null".into();
    for refused in [&unreadable, &renamed, &added] {
        assert!(discard(root(&dir), refused, &id).is_err());
    }
    assert_eq!(read(dir.path()), "a\n");

    // Git would write every line ending of the file as LF.
    git_in(dir.path(), &["config", "core.autocrlf", "input"]);
    write(dir.path(), "a\r\n");
    assert!(discard(root(&dir), &patch, &id).is_err());
    assert_eq!(read(dir.path()), "a\r\n");
}
