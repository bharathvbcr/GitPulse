// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a discard takes, in words, before and after. Ported from
//! `src/lib/files/discardPreview.ts`.

use super::Question;
use crate::wire::{DiscardKind, DiscardPlan, Discarded, LeftFile};

const STASH_PLACE: &str = "Work view, \"Remotes, submodules and stash\", Stash";
const MAX_NAMED_LEFT: usize = 20;

fn files(count: usize, of: &str) -> String {
    format!("{count} {of}{}", if count == 1 { "file" } else { "files" })
}

pub fn left_lines(left: &[LeftFile]) -> Vec<String> {
    let mut lines: Vec<String> = left
        .iter()
        .take(MAX_NAMED_LEFT)
        .map(|file| format!("• {}: {}", file.path, file.reason))
        .collect();
    if left.len() > MAX_NAMED_LEFT {
        lines.push(format!("…and {} more", left.len() - MAX_NAMED_LEFT));
    }
    lines
}

pub fn discard_question(plan: &DiscardPlan) -> Question {
    let (added, changed): (Vec<_>, Vec<_>) = plan
        .files
        .iter()
        .partition(|file| file.kind == DiscardKind::New);
    let mut lines = vec![format!("In {}", plan.checkout)];
    if !added.is_empty() {
        lines.push(format!("\n{} will be deleted:", files(added.len(), "new ")));
        lines.extend(added.iter().map(|file| format!("• {}", file.path)));
    }
    if !changed.is_empty() {
        let their = if changed.len() == 1 { "its" } else { "their" };
        lines.push(format!(
            "\n{} will lose {their} unstaged changes:",
            files(changed.len(), "changed ")
        ));
        lines.extend(changed.iter().map(|file| {
            let back = if file.kind == DiscardKind::Deleted {
                " (deleted, comes back)"
            } else {
                ""
            };
            format!("• {}{back}", file.path)
        }));
    }
    if !plan.left.is_empty() {
        let they = if plan.left.len() == 1 {
            "it is"
        } else {
            "they are"
        };
        lines.push(format!(
            "\n{} will be left as {they}:",
            files(plan.left.len(), "")
        ));
        lines.extend(left_lines(&plan.left));
    }
    lines.push(format!("\nWhat is discarded is first saved as one stash entry. To bring it back: {STASH_PLACE}, Apply."));
    lines.push("The entry also records what is staged in other files, so Apply can bring that back too. All checkouts of this repository share one Stash list.".into());
    let (title, confirm) = match (added.len(), changed.len()) {
        (new, 0) => ("Delete new files", format!("Delete {}", files(new, "new "))),
        (0, old) => ("Discard changes", format!("Discard {}", files(old, ""))),
        (new, old) => (
            "Discard changes",
            format!("Discard {}, delete {new} new", files(old, "")),
        ),
    };
    Question {
        title: title.into(),
        message: lines.join("\n"),
        confirm,
        destructive: true,
    }
}

/// The question when nothing can be saved first.
pub fn unsaved_discard_question(path: &str, left: &[LeftFile]) -> Question {
    let message = format!(
        "Discard all uncommitted changes to {path}? This cannot be undone.\n\nThey can't be saved as a stash entry first:\n{}",
        left_lines(left).join("\n")
    );
    Question {
        title: "Discard changes".into(),
        message,
        confirm: "Discard changes".into(),
        destructive: true,
    }
}

pub fn discarded_note(done: &Discarded) -> String {
    let deleted = match done.new_files {
        0 => String::new(),
        new => format!(", deleting {}", files(new, "new ")),
    };
    let them = if done.discarded == 1 { "it" } else { "them" };
    let staged = if done.holds_staged {
        " The entry also holds the staged changes of other files: applying it can conflict with them or bring back their older staged version."
    } else {
        ""
    };
    format!(
        "Discarded {}{deleted}. To bring {them} back: {STASH_PLACE}, Apply on \"{}\".{staged}",
        files(done.discarded, ""),
        done.stash_message
    )
}

/// Warns when Git still lists a file, or could not be asked.
pub fn remaining_note(done: &Discarded) -> Option<String> {
    match &done.remaining {
        None => Some("Couldn't ask Git whether every file is back to its saved state.".into()),
        Some(left) if left.is_empty() => None,
        Some(left) => Some(format!("Git still lists as changed: {}", left.join(", "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::DiscardFile;

    fn plan(files: &[(&str, DiscardKind)]) -> DiscardPlan {
        DiscardPlan {
            checkout: "/work/other".into(),
            files: files
                .iter()
                .map(|(path, kind)| DiscardFile {
                    path: path.to_string(),
                    kind: *kind,
                    token: "t".into(),
                })
                .collect(),
            left: Vec::new(),
        }
    }

    #[test]
    fn the_question_names_the_checkout_and_every_file() {
        let asked = format!(
            "{:?}",
            discard_question(&plan(&[
                ("a.txt", DiscardKind::Modified),
                ("-new", DiscardKind::New),
                ("gone", DiscardKind::Deleted),
            ]))
        );
        for part in [
            "In /work/other\\n\\n1 new file will be deleted:\\n• -new",
            "2 changed files will lose their unstaged changes:\\n• a.txt\\n• gone (deleted, comes back)",
            "All checkouts of this repository share one Stash list.",
            "Discard 2 files, delete 1 new",
        ] {
            assert!(asked.contains(part), "{part} is not in {asked}");
        }
        let many: Vec<String> = (0..200).map(|at| format!("f{at}")).collect();
        let many: Vec<_> = many
            .iter()
            .map(|path| (path.as_str(), DiscardKind::New))
            .collect();
        let asked = format!("{:?}", discard_question(&plan(&many)));
        assert!(asked.contains("Delete 200 new files") && asked.contains("• f199"));
        assert!(!asked.contains("more"));
    }

    #[test]
    fn files_that_stay_are_named_and_counted_past_twenty() {
        let left: Vec<LeftFile> = (0..23)
            .map(|at| LeftFile {
                path: format!("s{at}"),
                reason: "it has staged changes as well".into(),
            })
            .collect();
        let lines = left_lines(&left);
        assert_eq!(lines[0], "• s0: it has staged changes as well");
        assert_eq!((lines.len(), lines[20].as_str()), (21, "…and 3 more"));
        let asked = format!("{:?}", unsaved_discard_question("s0", &left[..1]));
        assert!(asked.contains("This cannot be undone."));
    }

    #[test]
    fn the_result_says_where_the_changes_went() {
        let mut done = Discarded {
            discarded: 3,
            new_files: 1,
            stash_message: "Waylode discard".into(),
            remaining: Some(Vec::new()),
            ..Discarded::default()
        };
        assert_eq!(
            discarded_note(&done),
            "Discarded 3 files, deleting 1 new file. To bring them back: Work view, \"Remotes, submodules and stash\", Stash, Apply on \"Waylode discard\"."
        );
        assert_eq!(remaining_note(&done), None);
        done.holds_staged = true;
        assert!(discarded_note(&done).contains("older staged version"));
        done.remaining = None;
        assert!(remaining_note(&done).is_some_and(|note| note.starts_with("Couldn't ask")));
    }
}
