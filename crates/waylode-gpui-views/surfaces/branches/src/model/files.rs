// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Changed files: how they are counted, ignored and discarded. Ports of
//! `fileStatus.ts`, `ignoreRules.ts`, `formatPath.ts` and `discardPreview.ts`
//! in `src/lib/files`, and of the bar of `Sidebar.svelte`.

use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::widgets::Tone;
use waylode_gpui_views::kit::DialogSpec;

use crate::wire::{DiscardKind, DiscardPlan, Discarded, FileStatus, LeftFile};

pub fn is_untracked(code: &str) -> bool {
    matches!(code.replace(' ', "").as_str(), "?" | "??")
}

/// The two columns are independent: a file can be staged and changed again.
pub fn has_unstaged(file: &FileStatus) -> bool {
    let code = file.status_code.as_bytes();
    !file.is_staged || matches!(code, [_, tree] if *tree != b' ' && *tree != b'?')
}

/// Lines added and deleted on one side of the index.
pub fn churn(file: &FileStatus, staged: bool) -> (usize, usize) {
    let (added, deleted) = if staged {
        (file.staged_additions, file.staged_deletions)
    } else {
        (file.unstaged_additions, file.unstaged_deletions)
    };
    (
        added.unwrap_or(file.additions),
        deleted.unwrap_or(file.deletions),
    )
}

/// The paths a change of the index names: a rename is its two paths.
pub fn index_paths<'a>(files: impl IntoIterator<Item = &'a FileStatus>) -> Vec<String> {
    let mut paths = Vec::new();
    for file in files {
        for path in std::iter::once(&file.path).chain(&file.old_path) {
            if !paths.contains(path) {
                paths.push(path.clone());
            }
        }
    }
    paths
}

pub fn split_path(path: &str) -> (String, String) {
    let path = path.replace('\\', "/");
    match path.rfind('/') {
        Some(at) => (path[..=at].to_string(), path[at + 1..].to_string()),
        None => (String::new(), path),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
    pub additions: usize,
    pub deletions: usize,
    pub dirty: usize,
    /// Files whose lines could not all be counted.
    pub understated: usize,
}

pub fn summarize(files: &[FileStatus]) -> Summary {
    let mut sum = Summary {
        dirty: files.len(),
        ..Summary::default()
    };
    for file in files {
        if file.is_conflicted {
            sum.conflicted += 1;
        } else if is_untracked(&file.status_code) {
            sum.untracked += 1;
        } else {
            sum.staged += usize::from(file.is_staged);
            sum.unstaged += usize::from(has_unstaged(file));
        }
        sum.additions += file.additions;
        sum.deletions += file.deletions;
        sum.understated += usize::from(!file.warnings.is_empty());
    }
    sum
}

impl Summary {
    /// The parts of the bar: what, how many, which colour.
    pub fn segments(&self) -> Vec<(String, usize, Tone)> {
        let conflict = if self.conflicted == 1 {
            "conflict"
        } else {
            "conflicts"
        };
        [
            ("staged", self.staged, Tone::Ok),
            ("unstaged", self.unstaged, Tone::Warn),
            ("untracked", self.untracked, Tone::Info),
            (conflict, self.conflicted, Tone::Danger),
        ]
        .into_iter()
        .filter(|(_, count, _)| *count > 0)
        .map(|(name, count, tone)| (format!("{count} {name}"), count, tone))
        .collect()
    }

    pub fn label(&self) -> String {
        let parts: Vec<_> = self.segments().into_iter().map(|part| part.0).collect();
        if parts.is_empty() {
            "No uncommitted changes".to_string()
        } else {
            parts.join(", ")
        }
    }

    pub fn lines_title(&self) -> String {
        let all = "Total added / deleted lines across all changed files";
        if self.understated == 0 {
            return all.to_string();
        }
        format!(
            "{all} — at least this much: {} couldn't be fully counted",
            plural(self.understated, "file", "files")
        )
    }
}

/// A line for `.gitignore` that a changed file can add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreRule {
    pub label: String,
    pub pattern: String,
}

/// A name as `.gitignore` reads it literally.
fn literal(name: &str) -> String {
    let kept = name.trim_end_matches(' ');
    let mut out = String::new();
    for c in kept.chars() {
        if r"\*?[]".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out.push_str(&"\\ ".repeat(name.len() - kept.len()));
    out
}

pub fn ignore_rules(path: &str) -> Vec<IgnoreRule> {
    if path.is_empty() || path.chars().any(|c| c.is_control() || c == '\u{fffd}') {
        return Vec::new();
    }
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let mut rules = vec![IgnoreRule {
        label: "Ignore this file".to_string(),
        pattern: format!("/{}", literal(path)),
    }];
    if let Some(dot) = name
        .rfind('.')
        .filter(|dot| *dot > 0 && dot + 1 < name.len())
    {
        let extension = &name[dot..];
        rules.push(IgnoreRule {
            label: format!("Ignore all {extension} files"),
            pattern: format!("*{}", literal(extension)),
        });
    }
    if !folder.is_empty() {
        rules.push(IgnoreRule {
            label: format!("Ignore folder {folder}/"),
            pattern: format!("/{}/", literal(folder)),
        });
    }
    rules
}

/// Where the person finds a discarded change again.
pub const STASH_PLACE: &str = "Work view, \"Remotes, submodules and stash\", Stash";
const NAMED_LEFT: usize = 20;

fn files(count: usize, of: &str) -> String {
    plural(count, &format!("{of}file"), &format!("{of}files"))
}

pub fn left_lines(left: &[LeftFile]) -> Vec<String> {
    let mut lines: Vec<_> = left
        .iter()
        .take(NAMED_LEFT)
        .map(|file| format!("• {}: {}", file.path, file.reason))
        .collect();
    if left.len() > NAMED_LEFT {
        lines.push(format!("…and {} more", left.len() - NAMED_LEFT));
    }
    lines
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: &'static str,
    pub message: String,
    pub confirm: String,
}

impl Question {
    pub fn spec(self) -> DialogSpec {
        DialogSpec::confirm(self.title, self.message, self.confirm).destructive()
    }
}

pub fn discard_question(plan: &DiscardPlan) -> Question {
    let (added, changed): (Vec<_>, Vec<_>) = plan
        .files
        .iter()
        .partition(|file| file.kind == DiscardKind::New);
    let mut lines = vec![format!("In {}", plan.checkout)];
    if !added.is_empty() {
        lines.push(String::new());
        lines.push(format!("{} will be deleted:", files(added.len(), "new ")));
        lines.extend(added.iter().map(|file| format!("• {}", file.path)));
    }
    if !changed.is_empty() {
        let whose = if changed.len() == 1 { "its" } else { "their" };
        lines.push(String::new());
        lines.push(format!(
            "{} will lose {whose} unstaged changes:",
            files(changed.len(), "changed ")
        ));
        lines.extend(changed.iter().map(|file| match file.kind {
            DiscardKind::Deleted => format!("• {} (deleted, comes back)", file.path),
            _ => format!("• {}", file.path),
        }));
    }
    if !plan.left.is_empty() {
        let as_is = if plan.left.len() == 1 {
            "it is"
        } else {
            "they are"
        };
        lines.push(String::new());
        lines.push(format!(
            "{} will be left as {as_is}:",
            files(plan.left.len(), "")
        ));
        lines.extend(left_lines(&plan.left));
    }
    lines.extend([
        String::new(),
        format!("What is discarded is first saved as one stash entry. To bring it back: {STASH_PLACE}, Apply."),
        "The entry also records what is staged in other files, so Apply can bring that back too. All checkouts of this repository share one Stash list.".to_string(),
    ]);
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

/// For a file whose changes no stash entry can hold.
pub fn unsaved_discard_question(path: &str, left: &[LeftFile]) -> Question {
    let mut lines = vec![
        format!("Discard all uncommitted changes to {path}? This cannot be undone."),
        String::new(),
        "They can't be saved as a stash entry first:".to_string(),
    ];
    lines.extend(left_lines(left));
    Question {
        title: "Discard changes",
        message: lines.join("\n"),
        confirm: "Discard changes".to_string(),
    }
}

pub fn discarded(done: &Discarded) -> String {
    let deleted = match done.new_files {
        0 => String::new(),
        new => format!(", deleting {}", files(new, "new ")),
    };
    let staged = if done.holds_staged {
        " The entry also holds the staged changes of other files: applying it can conflict with them or bring back their older staged version."
    } else {
        ""
    };
    let them = if done.discarded == 1 { "it" } else { "them" };
    format!(
        "Discarded {}{deleted}. To bring {them} back: {STASH_PLACE}, Apply on \"{}\".{staged}",
        files(done.discarded, ""),
        done.stash_message
    )
}

/// What is still changed afterwards, or that it is not known.
pub fn discard_warning(done: &Discarded) -> Option<String> {
    match done.remaining.as_deref() {
        None => Some("Couldn't ask Git whether every file is back to its saved state.".into()),
        Some([]) => None,
        Some(left) => Some(format!("Git still lists as changed: {}", left.join(", "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::DiscardFile;
    use std::process::{Command, Stdio};

    fn file(path: &str, code: &str, staged: bool) -> FileStatus {
        FileStatus {
            path: path.into(),
            status_code: code.into(),
            is_staged: staged,
            additions: 3,
            deletions: 1,
            ..Default::default()
        }
    }

    #[test]
    fn a_file_staged_and_changed_again_is_on_both_lists() {
        assert!(has_unstaged(&file("a", "MM", true)));
        assert!(!has_unstaged(&file("a", "M ", true)));
        assert!(!has_unstaged(&file("a", "M", true)));
        assert!(has_unstaged(&file("a", " M", false)));
        assert!(has_unstaged(&file("a", "??", false)));
        let both = FileStatus {
            staged_additions: Some(1),
            unstaged_deletions: Some(0),
            ..file("a", "MM", true)
        };
        assert_eq!(churn(&both, true), (1, 1));
        assert_eq!(churn(&both, false), (3, 0));
    }

    #[test]
    fn the_summary_counts_each_kind_once() {
        let files = [
            file("a", "MM", true),
            file("b", "M ", true),
            file("c", "??", false),
            FileStatus {
                is_conflicted: true,
                warnings: vec!["binary".into()],
                ..file("d", "UU", false)
            },
        ];
        let sum = summarize(&files);
        assert_eq!(
            (sum.staged, sum.unstaged, sum.untracked, sum.conflicted),
            (2, 1, 1, 1)
        );
        assert_eq!((sum.dirty, sum.additions, sum.deletions), (4, 12, 4));
        assert_eq!(sum.label(), "2 staged, 1 unstaged, 1 untracked, 1 conflict");
        assert!(sum.lines_title().contains("at least this much: 1 file"));
        assert_eq!(summarize(&[]).label(), "No uncommitted changes");
    }

    #[test]
    fn a_rename_is_unstaged_with_both_its_paths() {
        let renamed = FileStatus {
            old_path: Some("old".into()),
            ..file("new", "R ", true)
        };
        assert_eq!(
            index_paths([&renamed, &file("old", "M ", true)]),
            ["new", "old"]
        );
    }

    fn patterns(path: &str) -> Vec<String> {
        ignore_rules(path)
            .into_iter()
            .map(|rule| rule.pattern)
            .collect()
    }

    #[test]
    fn a_file_offers_itself_its_extension_and_its_folder() {
        assert_eq!(
            ignore_rules("dist/assets/app.min.js")
                .into_iter()
                .map(|rule| (rule.label, rule.pattern))
                .collect::<Vec<_>>(),
            [
                (
                    "Ignore this file".to_string(),
                    "/dist/assets/app.min.js".to_string()
                ),
                ("Ignore all .js files".to_string(), "*.js".to_string()),
                (
                    "Ignore folder dist/assets/".to_string(),
                    "/dist/assets/".to_string()
                ),
            ]
        );
        for path in [".env", "Makefile", "odd."] {
            assert_eq!(patterns(path).len(), 1, "{path}");
        }
        assert_eq!(patterns(".env.local"), ["/.env.local", "*.local"]);
        assert_eq!(patterns("back\\slash.txt")[0], "/back\\\\slash.txt");
        for path in ["", "a\nb", "a\rb", "bad\u{fffd}.txt"] {
            assert!(ignore_rules(path).is_empty());
        }
    }

    #[test]
    fn git_reads_every_rule_as_meant() {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            command.current_dir(repo.path()).args(args);
            command
        };
        assert!(git(&["init", "-q"]).status().unwrap().success());
        let ignored = |pattern: &str, path: &str| {
            std::fs::write(repo.path().join(".gitignore"), format!("{pattern}\n")).unwrap();
            let mut child = git(&["check-ignore", "--no-index", "-z", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            use std::io::Write;
            write!(child.stdin.take().unwrap(), "{path}\0").unwrap();
            child.wait().unwrap().success()
        };
        for path in [
            "star*.txt",
            "q?.txt",
            "[1].txt",
            "!keep.txt",
            "#note.txt",
            "end .t ",
            "back\\slash.txt",
            "ü/a b.txt",
        ] {
            for pattern in patterns(path) {
                assert!(ignored(&pattern, path), "{pattern} for {path}");
            }
        }
        let rules = patterns("out/a*.log");
        assert!(!ignored(&rules[0], "out/ab.log"));
        assert!(!ignored(&rules[0], "sub/out/a*.log"));
        assert!(!ignored(&rules[2], "sub/out/x"));
        assert!(!ignored(&patterns("debug.log")[0], "sub/debug.log"));
    }

    fn plan(files: &[(&str, DiscardKind)], left: usize) -> DiscardPlan {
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
            left: (0..left)
                .map(|n| LeftFile {
                    path: format!("s{n}"),
                    reason: "it has staged changes as well".into(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_discard_names_the_checkout_and_what_is_deleted() {
        let question = discard_question(&plan(
            &[
                ("a.txt", DiscardKind::Modified),
                ("-new", DiscardKind::New),
                ("sub dir/ü.txt", DiscardKind::New),
                ("gone", DiscardKind::Deleted),
            ],
            0,
        ));
        let text = &question.message;
        assert!(text
            .contains("In /work/other\n\n2 new files will be deleted:\n• -new\n• sub dir/ü.txt"));
        assert!(text.contains("2 changed files will lose their unstaged changes:\n• a.txt\n• gone (deleted, comes back)"));
        assert!(text.contains("Work view, \"Remotes, submodules and stash\", Stash, Apply."));
        assert!(text.contains("records what is staged in other files"));
        assert!(!text.contains("cannot be undone"));
        assert_eq!(question.confirm, "Discard 2 files, delete 2 new");
    }

    #[test]
    fn a_discard_names_every_file_and_counts_what_is_left() {
        let names: Vec<String> = (0..200).map(|n| format!("f{n}")).collect();
        let many: Vec<_> = names
            .iter()
            .map(|name| (&**name, DiscardKind::New))
            .collect();
        let question = discard_question(&plan(&many, 0));
        assert_eq!(question.title, "Delete new files");
        assert_eq!(question.confirm, "Delete 200 new files");
        assert!(names
            .iter()
            .all(|name| question.message.contains(&format!("• {name}\n"))));
        let question = discard_question(&plan(&[("a", DiscardKind::Modified)], 23));
        assert!(question
            .message
            .contains("23 files will be left as they are:\n• s0: it has staged changes as well"));
        assert!(question.message.contains("…and 3 more"));
        assert!(unsaved_discard_question("a", &[])
            .message
            .contains("cannot be undone"));
    }

    #[test]
    fn a_done_discard_says_where_it_went_and_what_remains() {
        let done = Discarded {
            discarded: 3,
            new_files: 1,
            stash_message: "Waylode discard: 3 files from /r".into(),
            remaining: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(
            discarded(&done),
            "Discarded 3 files, deleting 1 new file. To bring them back: Work view, \"Remotes, submodules and stash\", Stash, Apply on \"Waylode discard: 3 files from /r\"."
        );
        assert_eq!(discard_warning(&done), None);
        let unknown = Discarded {
            remaining: None,
            ..done.clone()
        };
        assert!(discard_warning(&unknown)
            .unwrap()
            .contains("Couldn't ask Git"));
        let left = Discarded {
            remaining: Some(vec!["a".into()]),
            ..done
        };
        assert!(discard_warning(&left).unwrap().ends_with("changed: a"));
    }
}
