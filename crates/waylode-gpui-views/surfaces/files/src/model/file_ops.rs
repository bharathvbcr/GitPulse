// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Words and checks of creating, moving, deleting and saving a file. Ported
//! from `fileOps.ts`, `fileWrite.ts`, `overwriteNote.ts`, `ignoreRules.ts` and
//! the context tray words of `agentFileActivity.ts` in `src/lib/files`.

use std::collections::HashSet;

use waylode_gpui_views::kit::format::plural;

use super::file_tree::{ancestors_of, name_of, parent_of};
use crate::wire::{FileBlob, LineEnding};

pub fn is_at_or_under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Where a path is after `from` moved to `to`.
pub fn remap(path: &str, from: &str, to: &str) -> String {
    if is_at_or_under(path, from) {
        format!("{to}{}", &path[from.len()..])
    } else {
        path.into()
    }
}

/// What deleting a file or folder would lose, for the question before it.
pub fn describe_delete(
    path: &str,
    is_dir: bool,
    files: &[String],
    untracked: &HashSet<String>,
) -> String {
    let listed: HashSet<&String> = files.iter().collect();
    let lost: Vec<_> = untracked
        .iter()
        .filter(|it| is_at_or_under(it, path))
        .collect();
    let unlisted = lost.iter().filter(|it| !listed.contains(**it)).count();
    let kept = files
        .iter()
        .filter(|it| is_at_or_under(it, path) && !untracked.contains(*it))
        .count();
    let files = |count| plural(count, "file", "files");
    let all = files(kept + lost.len());
    let mut lines = vec![match (is_dir, unlisted) {
        (true, 0) => format!("Delete the folder {path} and the {all} it shows here?"),
        (true, _) => format!("Delete the folder {path} and at least {all} in it?"),
        (false, _) => format!("Delete {path}?"),
    }];
    if kept > 0 {
        lines.push(format!(
            "Tracked ({}): removed with git rm and staged — restorable from HEAD until you commit. \
             Uncommitted changes to any of them make git refuse the whole delete.",
            files(kept)
        ));
    }
    if !lost.is_empty() {
        let hidden = match unlisted {
            0 => String::new(),
            n => format!(", {n} not shown in this list"),
        };
        lines.push(format!(
            "Untracked ({}{hidden}): removed with git clean. Git has no copy, so this cannot be undone.",
            files(lost.len())
        ));
    }
    if is_dir {
        lines.push("Ignored files inside it are left in place.".into());
    }
    lines.join("\n\n")
}

/// Every path and every folder above one.
pub fn with_ancestors(files: &[String]) -> HashSet<String> {
    let mut out = HashSet::new();
    for file in files {
        out.extend(ancestors_of(file).into_iter().map(str::to_string));
        out.insert(file.clone());
    }
    out
}

/// Why a name cannot be used for a new file in a folder (`""` for the root).
pub fn new_path_problem(name: &str, folder: &str, existing: &HashSet<String>) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Enter a name.".into());
    }
    if name.split('/').any(|it| it.trim().is_empty()) {
        return Some("A path cannot contain empty segments.".into());
    }
    if name.split('/').any(|it| matches!(it, "." | "..")) {
        return Some("A path cannot contain . or .. segments.".into());
    }
    let target = child_path(folder, name);
    existing
        .contains(&target)
        .then(|| format!("\"{target}\" already exists."))
}

pub fn child_path(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.trim().into()
    } else {
        format!("{folder}/{}", name.trim())
    }
}

/// What writing a draft over the file on disk changes besides its words.
pub fn overwrite_note(blob: &FileBlob) -> Option<&'static str> {
    if blob.invalid_utf8_bytes > 0 {
        return Some(
            "The file on disk is not valid UTF-8. Overwrite replaces it with your draft exactly as typed.",
        );
    }
    (blob.eol == Some(LineEnding::Mixed)).then_some(
        "The file on disk mixes line endings. Overwrite replaces it with your draft exactly as typed, with LF endings.",
    )
}

/// One line for a `.gitignore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreRule {
    pub label: String,
    pub pattern: String,
}

fn ignore_literal(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    let kept = out.trim_end_matches(' ').len();
    let spaces = out.len() - kept;
    out.truncate(kept);
    out + &"\\ ".repeat(spaces)
}

/// The rules that could ignore a file; none when its name has a character one
/// line of text cannot hold.
pub fn ignore_rules(path: &str) -> Vec<IgnoreRule> {
    if path.is_empty() || path.contains(|ch: char| ch.is_control() || ch == '\u{fffd}') {
        return Vec::new();
    }
    let rule = |label: String, pattern| IgnoreRule { label, pattern };
    let mut rules = vec![rule(
        "Ignore this file".into(),
        format!("/{}", ignore_literal(path)),
    )];
    let name = name_of(path);
    if let Some(dot) = name.rfind('.').filter(|&at| at > 0 && at + 1 < name.len()) {
        let ext = &name[dot..];
        rules.push(rule(
            format!("Ignore all {ext} files"),
            format!("*{}", ignore_literal(ext)),
        ));
    }
    let folder = parent_of(path);
    if !folder.is_empty() {
        rules.push(rule(
            format!("Ignore folder {folder}/"),
            format!("/{}/", ignore_literal(folder)),
        ));
    }
    rules
}

/// Files and folders as an agent's prompt names them.
pub fn agent_references<'a>(rows: impl IntoIterator<Item = (&'a str, bool)>) -> String {
    rows.into_iter()
        .map(|(path, is_dir)| {
            // A line break in a name would end the prompt it is put in.
            let shown: String = path
                .chars()
                .map(|ch| {
                    if ch.is_control() {
                        ch.escape_default().to_string()
                    } else {
                        ch.to_string()
                    }
                })
                .collect();
            format!("@{shown}{} ", if is_dir { "/" } else { "" })
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayOutcome {
    pub added: usize,
    pub already: usize,
    pub refused: Vec<String>,
}

pub fn describe_tray(outcome: &TrayOutcome) -> String {
    let files = |count| plural(count, "file", "files");
    let mut parts = Vec::new();
    if outcome.added > 0 {
        parts.push(format!(
            "Added {} to the context tray.",
            files(outcome.added)
        ));
    }
    if outcome.already > 0 {
        parts.push(format!("{} already there.", files(outcome.already)));
    }
    let refused = &outcome.refused;
    if !refused.is_empty() {
        let shown = refused[..refused.len().min(3)].join("; ");
        let more = match refused.len().saturating_sub(3) {
            0 => String::new(),
            n => format!("; and {n} more"),
        };
        parts.push(format!(
            "{} not added. {shown}{more}.",
            files(refused.len())
        ));
    }
    parts.join(" ")
}

pub fn line_count(text: &str) -> usize {
    text.lines().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(paths: &[&str]) -> HashSet<String> {
        paths.iter().map(|it| it.to_string()).collect()
    }

    fn files() -> Vec<String> {
        ["dir/a.ts", "dir/b.ts", "dir/new.ts", "other.ts"]
            .map(String::from)
            .into()
    }

    #[test]
    fn follows_a_move_and_not_a_sibling_with_the_same_start() {
        assert!(is_at_or_under("src", "src") && is_at_or_under("src/a.ts", "src"));
        assert!(!is_at_or_under("src-old/a.ts", "src"));
        assert_eq!(remap("a.ts", "a.ts", "b/a.ts"), "b/a.ts");
        assert_eq!(remap("src/x/y.ts", "src", "lib"), "lib/x/y.ts");
        assert_eq!(remap("srcx/y.ts", "src", "lib"), "srcx/y.ts");
    }

    #[test]
    fn says_what_a_delete_can_bring_back_and_what_it_cannot() {
        let message = describe_delete("dir", true, &files(), &set(&["dir/new.ts"]));
        for part in [
            "Delete the folder dir and the 3 files it shows here?",
            "Tracked (2 files): removed with git rm and staged",
            "Untracked (1 file): removed with git clean",
            "cannot be undone",
            "Ignored files inside it are left in place.",
        ] {
            assert!(message.contains(part), "{part}");
        }
        let reported = set(&[
            "dir/new.ts",
            "dir/deep/secret.env",
            "dir/notes.md",
            "dir-old/x.ts",
            "elsewhere.ts",
        ]);
        let message = describe_delete("dir", true, &files(), &reported);
        assert!(message.contains("at least 5 files in it?") && !message.contains("it shows here"));
        assert!(message.contains("Untracked (3 files, 2 not shown in this list)"));
        let gone = describe_delete("dir/gone.ts", false, &files(), &set(&["dir/gone.ts"]));
        assert!(gone.contains("Untracked (1 file, 1 not shown in this list)"));
        let lost = describe_delete("dir/new.ts", false, &files(), &set(&["dir/new.ts"]));
        assert!(lost.contains("cannot be undone") && !lost.contains("restorable"));
        let kept = describe_delete("other.ts", false, &files(), &set(&[]));
        assert!(kept.contains("restorable from HEAD") && !kept.contains("cannot be undone"));
    }

    #[test]
    fn checks_a_new_name_before_it_is_sent() {
        let existing = with_ancestors(&["a/b/c.ts".into(), "d.ts".into()]);
        assert_eq!(existing, set(&["a", "a/b", "a/b/c.ts", "d.ts"]));
        let problem = |name: &str, folder: &str| new_path_problem(name, folder, &existing);
        assert_eq!(problem("  ", "").unwrap(), "Enter a name.");
        assert_eq!(
            problem("a//b", "").unwrap(),
            "A path cannot contain empty segments."
        );
        assert_eq!(
            problem("../x", "").unwrap(),
            "A path cannot contain . or .. segments."
        );
        assert_eq!(
            problem("c.ts", "a/b").unwrap(),
            "\"a/b/c.ts\" already exists."
        );
        assert_eq!(problem(" a ", "").unwrap(), "\"a\" already exists.");
        assert_eq!(problem("new/c.ts", "a"), None);
    }

    #[test]
    fn says_what_an_overwrite_changes_besides_the_words() {
        let blob = |bad, eol| FileBlob {
            invalid_utf8_bytes: bad,
            eol,
            ..Default::default()
        };
        assert!(overwrite_note(&blob(2, None))
            .unwrap()
            .contains("not valid UTF-8"));
        assert!(overwrite_note(&blob(0, Some(LineEnding::Mixed)))
            .unwrap()
            .contains("LF endings"));
        assert_eq!(overwrite_note(&blob(0, Some(LineEnding::Lf))), None);
    }

    #[test]
    fn writes_ignore_rules_git_reads_as_the_name() {
        let patterns = |path: &str| -> Vec<String> {
            ignore_rules(path)
                .into_iter()
                .map(|it| it.pattern)
                .collect()
        };
        assert_eq!(
            patterns("dist/assets/app.min.js"),
            ["/dist/assets/app.min.js", "*.js", "/dist/assets/"]
        );
        assert_eq!(ignore_rules("d/a.js")[2].label, "Ignore folder d/");
        for bare in [".env", "Makefile", "odd."] {
            assert_eq!(patterns(bare).len(), 1, "{bare}");
        }
        assert_eq!(patterns(".env.local"), ["/.env.local", "*.local"]);
        assert_eq!(patterns("back\\slash.txt")[0], "/back\\\\slash.txt");
        assert_eq!(patterns("end .t ")[0], "/end .t\\ ");
        for unfit in ["", "a\nb", "a\rb", "bad\u{fffd}.txt"] {
            assert!(patterns(unfit).is_empty());
        }
    }

    #[test]
    fn names_rows_for_an_agent_and_sums_up_the_tray() {
        assert_eq!(
            agent_references([("src/a.ts", false), ("docs", true)]),
            "@src/a.ts @docs/ "
        );
        assert_eq!(agent_references([("a\nrm -rf", false)]), "@a\\nrm -rf ");
        let outcome = TrayOutcome {
            added: 1,
            already: 0,
            refused: vec![
                "i.png: File is binary".into(),
                "empty: the file is empty".into(),
            ],
        };
        assert_eq!(
            describe_tray(&outcome),
            "Added 1 file to the context tray. 2 files not added. i.png: File is binary; empty: the file is empty."
        );
        let full = TrayOutcome {
            refused: vec!["f: full".into(); 5],
            ..Default::default()
        };
        assert!(
            describe_tray(&full).contains("5 files not added.")
                && describe_tray(&full).contains("and 2 more.")
        );
        for (text, lines) in [("", 0), ("a", 1), ("a\n", 1), ("a\nb", 2), ("\n", 1)] {
            assert_eq!(line_count(text), lines);
        }
    }
}
