// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The words of a discard. Ported from `src/lib/files/discardPreview.ts`.

use crate::wire::{DiscardKind, DiscardPlan, Discarded, LeftFile};

/// Where the app keeps what was discarded.
pub const STASH_PLACE: &str = "Work view, \"Remotes, submodules and stash\", Stash";
const MAX_NAMED_LEFT: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: &'static str,
    pub message: String,
    pub confirm: String,
}

fn files(count: usize, of: &str) -> String {
    format!("{count} {of}{}", if count == 1 { "file" } else { "files" })
}

pub fn left_lines(left: &[LeftFile]) -> Vec<String> {
    let mut lines: Vec<String> = left
        .iter()
        .take(MAX_NAMED_LEFT)
        .map(|it| format!("• {}: {}", it.path, it.reason))
        .collect();
    if left.len() > MAX_NAMED_LEFT {
        lines.push(format!("…and {} more", left.len() - MAX_NAMED_LEFT));
    }
    lines
}

/// Names every file the discard takes, before it takes any.
pub fn confirm(plan: &DiscardPlan) -> Question {
    let (added, changed): (Vec<_>, Vec<_>) = plan
        .files
        .iter()
        .partition(|it| it.kind == DiscardKind::New);
    let mut lines = vec![format!("In {}", plan.checkout)];
    if !added.is_empty() {
        lines.push(String::new());
        lines.push(format!("{} will be deleted:", files(added.len(), "new ")));
        lines.extend(added.iter().map(|it| format!("• {}", it.path)));
    }
    if !changed.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "{} will lose {} unstaged changes:",
            files(changed.len(), "changed "),
            if changed.len() == 1 { "its" } else { "their" }
        ));
        lines.extend(changed.iter().map(|it| match it.kind {
            DiscardKind::Deleted => format!("• {} (deleted, comes back)", it.path),
            _ => format!("• {}", it.path),
        }));
    }
    if !plan.left.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "{} will be left as {}:",
            files(plan.left.len(), ""),
            if plan.left.len() == 1 {
                "it is"
            } else {
                "they are"
            }
        ));
        lines.extend(left_lines(&plan.left));
    }
    lines.push(String::new());
    lines.push(format!(
        "What is discarded is first saved as one stash entry. To bring it back: {STASH_PLACE}, Apply."
    ));
    lines.push(
        "The entry also records what is staged in other files, so Apply can bring that back too. \
         All checkouts of this repository share one Stash list."
            .into(),
    );
    Question {
        title: if changed.is_empty() {
            "Delete new files"
        } else {
            "Discard changes"
        },
        message: lines.join("\n"),
        confirm: match (changed.len(), added.len()) {
            (0, new) => format!("Delete {}", files(new, "new ")),
            (old, 0) => format!("Discard {}", files(old, "")),
            (old, new) => format!("Discard {}, delete {new} new", files(old, "")),
        },
    }
}

/// For a file Git cannot put in a stash entry first.
pub fn confirm_unsaved(path: &str, left: &[LeftFile]) -> Question {
    let mut lines = vec![
        format!("Discard all uncommitted changes to {path}? This cannot be undone."),
        String::new(),
        "They can't be saved as a stash entry first:".into(),
    ];
    lines.extend(left_lines(left));
    Question {
        title: "Discard changes",
        message: lines.join("\n"),
        confirm: "Discard changes".into(),
    }
}

pub fn done(done: &Discarded) -> String {
    let deleted = match done.new_files {
        0 => String::new(),
        n => format!(", deleting {}", files(n, "new ")),
    };
    let staged = if done.holds_staged {
        " The entry also holds the staged changes of other files: applying it can conflict with them or bring back their older staged version."
    } else {
        ""
    };
    format!(
        "Discarded {}{deleted}. To bring {} back: {STASH_PLACE}, Apply on \"{}\".{staged}",
        files(done.discarded, ""),
        if done.discarded == 1 { "it" } else { "them" },
        done.stash_message
    )
}

/// What Git says is still changed after a discard, if it says anything.
pub fn remaining_note(done: &Discarded) -> Option<String> {
    match done.remaining.as_deref() {
        None => Some("Couldn't ask Git whether every file is back to its saved state.".into()),
        Some([]) => None,
        Some(paths) => Some(format!("Git still lists as changed: {}", paths.join(", "))),
    }
}

/// Said instead of asking when a plan takes no file.
pub fn nothing(left: &[LeftFile], path: Option<&str>) -> String {
    match (path, left) {
        (Some(path), _) => format!("Nothing to discard in {path}."),
        (None, []) => "Nothing to discard.".into(),
        (None, left) => format!("Nothing to discard.\n{}", left_lines(left).join("\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::DiscardFile;

    fn file(path: &str, kind: DiscardKind) -> DiscardFile {
        DiscardFile {
            path: path.into(),
            kind,
            token: "t".into(),
        }
    }

    fn left(count: usize) -> Vec<LeftFile> {
        (0..count)
            .map(|i| LeftFile {
                path: format!("s{i}"),
                reason: "it has staged changes as well".into(),
            })
            .collect()
    }

    fn plan(files: Vec<DiscardFile>, left: Vec<LeftFile>) -> DiscardPlan {
        DiscardPlan {
            checkout: "/work/other".into(),
            files,
            left,
        }
    }

    #[test]
    fn names_the_checkout_and_every_file_new_ones_first() {
        use DiscardKind::*;
        let it = confirm(&plan(
            vec![
                file("a.txt", Modified),
                file("-new", New),
                file("sub dir/ü.txt", New),
                file("gone", Deleted),
            ],
            vec![],
        ));
        assert!(it.message.starts_with(
            "In /work/other\n\n2 new files will be deleted:\n• -new\n• sub dir/ü.txt"
        ));
        assert!(it.message.contains(
            "2 changed files will lose their unstaged changes:\n• a.txt\n• gone (deleted, comes back)"
        ));
        assert!(it.message.contains("records what is staged in other files"));
        assert!(!it.message.contains("cannot be undone"));
        assert_eq!(it.confirm, "Discard 2 files, delete 2 new");

        let many: Vec<_> = (0..200).map(|i| file(&format!("f{i}"), New)).collect();
        let it = confirm(&plan(many, vec![]));
        assert_eq!(
            (it.title, it.confirm.as_str()),
            ("Delete new files", "Delete 200 new files")
        );
        assert!((0..200).all(|i| it.message.contains(&format!("• f{i}\n"))));
    }

    #[test]
    fn says_what_is_left_and_counts_past_twenty() {
        let it = confirm(&plan(vec![file("a", DiscardKind::Modified)], left(23)));
        assert!(it
            .message
            .contains("23 files will be left as they are:\n• s0: it has staged changes as well"));
        assert!(it.message.contains("…and 3 more"));
        let it = confirm_unsaved("a b.txt", &left(1));
        assert!(it.message.contains("This cannot be undone.") && it.message.contains("• s0:"));
        assert_eq!(
            nothing(&[], Some("a b.txt")),
            "Nothing to discard in a b.txt."
        );
        assert_eq!(
            nothing(&left(1), None),
            "Nothing to discard.\n• s0: it has staged changes as well"
        );
    }

    #[test]
    fn says_where_the_discarded_files_are() {
        let mut it = Discarded {
            discarded: 3,
            new_files: 1,
            stash_message: "Waylode discard: 3 files from /r".into(),
            stash_oid: Some("o".into()),
            holds_staged: false,
            remaining: Some(vec![]),
        };
        assert_eq!(
            done(&it),
            "Discarded 3 files, deleting 1 new file. To bring them back: Work view, \"Remotes, submodules and stash\", Stash, Apply on \"Waylode discard: 3 files from /r\"."
        );
        assert_eq!(remaining_note(&it), None);
        it.holds_staged = true;
        it.remaining = Some(vec!["a b.txt".into()]);
        assert!(done(&it).contains("bring back their older staged version."));
        assert_eq!(
            remaining_note(&it).unwrap(),
            "Git still lists as changed: a b.txt"
        );
        it.remaining = None;
        assert!(remaining_note(&it).unwrap().starts_with("Couldn't ask Git"));
    }
}
